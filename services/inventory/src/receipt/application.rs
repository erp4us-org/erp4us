//! Connect authorized preview receiving to its owner and persistence.
//! Compiled for tests or the explicit synthetic proof build only.

use super::{
    Bin, Command, Preparation, PurchaseLine, Reject, Selection, StockKey,
    mongo::{self, ActorKind, Checkpoint, Confirmation, Intent, Post, Prepare, Store, Timing},
    source::{Receiver, Selected},
};
use axum::http::{HeaderMap, StatusCode};
use erp4us_identity::Auth;
use mongodb::bson::DateTime;
use uuid::Uuid;

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Failure {
    Request(Reject),
    Storage(mongo::Failure),
    Owner(StatusCode),
}

impl From<mongo::Failure> for Failure {
    fn from(error: mongo::Failure) -> Self {
        Self::Storage(error)
    }
}

#[derive(Clone, Copy)]
pub(super) struct Line {
    pub order: Uuid,
    pub line: Uuid,
    pub purchase: PurchaseLine,
}

#[derive(Clone, Copy)]
pub(super) enum Owner {
    #[cfg(any(
        feature = "preview-receiving-proof",
        feature = "preview-execution-proof"
    ))]
    Preview { automation: bool },
    #[cfg(test)]
    Loopback(std::net::SocketAddr),
}

impl Owner {
    async fn fetch(
        self,
        receiver: &Receiver,
        plan: Uuid,
        purchase: PurchaseLine,
    ) -> Result<Selected, StatusCode> {
        match self {
            #[cfg(any(
                feature = "preview-receiving-proof",
                feature = "preview-execution-proof"
            ))]
            Self::Preview { automation } => {
                let selected = receiver.fetch("procurement:8094", plan, purchase).await?;
                let issued = selected.as_issued();
                if automation
                    && (issued.item.sku != crate::preview::AUTOMATION_COMPONENT
                        || issued.item.revision.is_some())
                {
                    return Err(StatusCode::NOT_FOUND);
                }
                Ok(selected)
            }
            #[cfg(test)]
            Self::Loopback(peer) => receiver.fetch(&peer.to_string(), plan, purchase).await,
        }
    }
}

pub(super) struct Receiving<'a> {
    store: &'a Store,
    receiver: Receiver,
}

pub(super) async fn checkpoint(
    store: &Store,
    auth: &Auth,
    headers: &HeaderMap,
    line: Line,
    peer: Owner,
) -> Result<Checkpoint, Failure> {
    let (selection, source) = read_source(store, auth, headers, line, peer).await?;
    Ok(store
        .receipt_checkpoint(selection, &source.as_issued())
        .await?)
}

pub(super) async fn timing(
    store: &Store,
    auth: &Auth,
    headers: &HeaderMap,
    line: Line,
    peer: Owner,
) -> Result<Timing, Failure> {
    let (selection, source) = read_source(store, auth, headers, line, peer).await?;
    Ok(store.receipt_timing(selection, &source.as_issued()).await?)
}

async fn read_source(
    store: &Store,
    auth: &Auth,
    headers: &HeaderMap,
    line: Line,
    peer: Owner,
) -> Result<(Selection, Selected), Failure> {
    let receiver = Receiver::verify_read(auth, headers).map_err(Failure::Owner)?;
    let selection = Selection::new(receiver.scope(), line.order, line.line, line.purchase)
        .map_err(Failure::Request)?;
    let (plan, _) = store.plan_destination(selection.sales).await?;
    let source = peer
        .fetch(&receiver, plan, selection.purchase)
        .await
        .map_err(Failure::Owner)?;
    Ok((selection, source))
}

impl<'a> Receiving<'a> {
    pub(super) fn authorize(
        store: &'a Store,
        auth: &Auth,
        headers: &HeaderMap,
    ) -> Result<Self, StatusCode> {
        Ok(Self {
            store,
            receiver: Receiver::verify(auth, headers)?,
        })
    }

    pub(super) fn scope(&self) -> erp4us_identity::Scope {
        self.receiver.scope()
    }

    fn selection(&self, line: Line) -> Result<Selection, Failure> {
        Selection::new(self.receiver.scope(), line.order, line.line, line.purchase)
            .map_err(Failure::Request)
    }

    pub(super) async fn reopen(&self, line: Line) -> Result<Option<Intent>, Failure> {
        self.store
            .reopen(self.selection(line)?)
            .await
            .map_err(Failure::from)
    }

    pub(super) async fn prepare(
        &self,
        line: Line,
        acknowledged: Option<Uuid>,
        pieces: &str,
        bin: Option<Bin>,
        peer: Owner,
    ) -> Result<Prepare, Failure> {
        let selection = self.selection(line)?;
        let mut request =
            Preparation::new(selection, acknowledged, pieces).map_err(Failure::Request)?;
        request.bin = bin;
        if let Some(current) = self.store.prepare_replay(request).await? {
            return Ok(Prepare::Replay(current));
        }
        let (source, destination) = self.source(selection, peer).await?;
        self.store
            .prepare(request, &source.as_issued(), &destination)
            .await
            .map_err(Failure::from)
    }

    pub(super) async fn confirm(
        &self,
        line: Line,
        receipt: Uuid,
        pieces: &str,
        effective_accepted_at: Option<DateTime>,
        bin: Option<Bin>,
        peer: Owner,
    ) -> Result<Post, Failure> {
        let mut command = Command::new(
            self.receiver.scope(),
            line.order,
            line.line,
            line.purchase,
            receipt,
            pieces,
        )
        .map_err(Failure::Request)?;
        command.bin = bin;
        let confirmation = Confirmation {
            command,
            effective_accepted_at,
        };
        if let Some(result) = self.store.replay(confirmation).await? {
            return Ok(Post::Replay(result));
        }
        let (source, destination) = self.source(command.selection(), peer).await?;
        self.store
            .post(
                confirmation,
                &source.as_issued(),
                &destination,
                ActorKind::User,
            )
            .await
            .map_err(Failure::from)
    }

    async fn source(
        &self,
        selection: Selection,
        peer: Owner,
    ) -> Result<(Selected, StockKey), Failure> {
        let (plan, warehouse) = self.store.plan_destination(selection.sales).await?;
        let source = peer
            .fetch(&self.receiver, plan, selection.purchase)
            .await
            .map_err(Failure::Owner)?;
        let destination = StockKey {
            scope: selection.sales.scope,
            warehouse,
            item: source.as_issued().item.clone(),
        };
        Ok((source, destination))
    }
}
