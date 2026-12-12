use super::{Reject, stock, store};
use crate::{netting::Item, stock_admission};
use erp4us_identity::Scope;
use futures_util::FutureExt;
use mongodb::{
    ClientSession, Collection, Database, IndexModel,
    bson::{DateTime, Document, doc},
    error::{Error, Result},
    options::{Hint, IndexOptions},
};
use uuid::Uuid;

pub(super) const KIND: &str = "location-transfer";
pub(super) const REVERSAL: &str = "location-transfer-reversal";
const REVERSAL_INDEX: &str = "stock_transfer_reversal_v1";

pub(super) fn reversal_index() -> IndexModel {
    IndexModel::builder()
        .keys(doc! {
            "_id.tenantId": 1, "_id.organizationId": 1, "_id.warehouseId": 1, "intent.reverses": 1,
        })
        .options(
            IndexOptions::builder()
                .name(REVERSAL_INDEX.to_owned())
                .unique(true)
                .partial_filter_expression(doc! {"_id.kind": REVERSAL})
                .build(),
        )
        .build()
}

pub(super) struct Transfer {
    pub source: Uuid,
    pub destination: Uuid,
    pub item: Item,
    pub quantity: i32,
    pub business_reference: String,
}

pub(super) enum Action {
    Transfer(Transfer),
    Reverse { original: Uuid, reason: String },
}

pub(super) struct Command {
    pub movement_id: Uuid,
    pub expected_revision: i32,
    pub action: Action,
}

pub(super) async fn post(
    db: &Database,
    scope: Scope,
    warehouse: Uuid,
    command: Command,
) -> Result<(stock::Posted, bool)> {
    let movement_id = command.movement_id;
    let created = stock_admission::transaction(
        db,
        (db, scope, warehouse, command),
        |session, (db, scope, warehouse, command)| {
            post_once(db, session, *scope, *warehouse, command).boxed()
        },
    )
    .await?;
    Ok((stock::Posted { movement_id }, created))
}

fn movement_key(key: &Document, kind: &str, id: Uuid) -> Document {
    let mut scoped = key.clone();
    scoped.extend(doc! {"kind": kind, "movementId": id.to_string()});
    scoped
}

// All three operations take the same warehouse write fence before checking
// other kinds. This keeps a command UUID bound to one operation on replay.
pub(super) async fn reject_reused_id(
    ledger: &Collection<Document>,
    session: &mut ClientSession,
    key: &Document,
    kind: &str,
    id: Uuid,
) -> Result<()> {
    let other_kinds: Vec<_> = [stock::KIND, KIND, REVERSAL]
        .into_iter()
        .filter(|other| *other != kind)
        .map(|other| movement_key(key, other, id))
        .collect();
    if ledger
        .find_one(doc! {"_id": {"$in": other_kinds}})
        .session(session)
        .await?
        .is_some()
    {
        return Err(Error::custom(Reject::Conflict));
    }
    Ok(())
}

async fn original_intent(
    ledger: &Collection<Document>,
    session: &mut ClientSession,
    key: &Document,
    original: Uuid,
) -> Result<Document> {
    let row = ledger
        .find_one(doc! {"_id": movement_key(key, KIND, original)})
        .session(session)
        .await?
        .ok_or_else(|| Error::custom(Reject::Missing))?;
    if row.get_i32("schemaVersion") != Ok(stock::SCHEMA) {
        return Err(Error::custom("Unsupported stock transfer"));
    }
    row.get_document("intent").cloned().map_err(Error::custom)
}

async fn post_once(
    db: &Database,
    session: &mut ClientSession,
    scope: Scope,
    warehouse: Uuid,
    command: &Command,
) -> Result<bool> {
    let key = store::key(scope, warehouse);
    let layout = store::load_for_update(db, &key, session).await?;
    let ledger = store::ledger(db);
    let (kind, mut intent) = match &command.action {
        Action::Transfer(transfer) => {
            let stock = stock::stock_key(scope, warehouse, &transfer.item);
            (
                KIND,
                doc! {
                    "source": stock.located_balance_id(transfer.source),
                    "destination": stock.located_balance_id(transfer.destination),
                    "quantity": transfer.quantity,
                    "businessReference": &transfer.business_reference,
                },
            )
        }
        Action::Reverse { original, reason } => (
            REVERSAL,
            doc! {
                "reverses": original.to_string(),
                "reason": reason,
            },
        ),
    };
    intent.extend(doc! {
        "warehouseRevision": command.expected_revision, "actor": scope.actor.to_string(),
    });
    let id = movement_key(&key, kind, command.movement_id);
    if let Some(row) = ledger
        .find_one(doc! {"_id": &id})
        .session(&mut *session)
        .await?
    {
        if row.get_i32("schemaVersion") == Ok(stock::SCHEMA)
            && row.get_document("intent").is_ok_and(|saved| {
                intent
                    .iter()
                    .all(|(field, value)| saved.get(field) == Some(value))
            })
        {
            return Ok(false);
        }
        return Err(Error::custom(Reject::Conflict));
    }
    reject_reused_id(&ledger, session, &key, kind, command.movement_id).await?;
    if let Action::Reverse { original, .. } = command.action {
        let mut selector = store::scoped_warehouse(&key);
        selector.extend(doc! {"_id.kind": REVERSAL, "intent.reverses": original.to_string()});
        if ledger
            .find_one(selector)
            .hint(Hint::Name(REVERSAL_INDEX.into()))
            .session(&mut *session)
            .await?
            .is_some()
        {
            return Err(Error::custom(Reject::Conflict));
        }
        let original = original_intent(&ledger, session, &key, original).await?;
        intent.extend(doc! {
            "source": original.get_document("destination").map_err(Error::custom)?,
            "destination": original.get_document("source").map_err(Error::custom)?,
            "quantity": original.get_i32("quantity").map_err(Error::custom)?,
            "businessReference": original.get_str("businessReference").map_err(Error::custom)?,
        });
    }
    let source = intent.get_document("source").map_err(Error::custom)?;
    let destination = intent.get_document("destination").map_err(Error::custom)?;
    if !layout.warehouse.active || layout.warehouse.revision != command.expected_revision {
        return Err(Error::custom(Reject::Conflict));
    }
    for endpoint in [source, destination] {
        let location = endpoint.get_str("locationId").map_err(Error::custom)?;
        let location = Uuid::parse_str(location).map_err(Error::custom)?;
        if !layout.location(location).map_err(Error::custom)?.active {
            return Err(Error::custom(Reject::Conflict));
        }
    }
    // Both endpoints are located stock. The layout fence serializes all
    // writes to these buckets, including putaway and deactivation.
    let quantity = intent.get_i32("quantity").map_err(Error::custom)?;
    if quantity <= 0 {
        return Err(Error::custom("Invalid transfer quantity"));
    }
    stock::shift(db, session, source, true, -quantity).await?;
    stock::shift(db, session, destination, true, quantity).await?;
    ledger.insert_one(doc! {
        "_id": id, "intent": intent, "schemaVersion": stock::SCHEMA, "createdAt": DateTime::now(),
    }).session(session).await?;
    Ok(true)
}
