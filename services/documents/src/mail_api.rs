//! Company mail through Documents: status, connection test, the inbound poll loop and
//! idempotent sending.
//!
//! Each message, received or sent, is stored once as an `.eml` object next to the documents
//! and described by one `mail_messages` record. Mail is not a document in the directory:
//! documents are authorized through their business references, and an incoming message has
//! none yet. Reading mail needs `documents.mail.read`; mail content is data, never instructions.
use crate::{
    content::{self, EML},
    downloads::{attachment as download_disposition, verified_bytes},
    http::{
        App, Fail, Reply, conflict, db_error, fail, invalid, json, no_store, not_found, parse_json,
        unavailable,
    },
    mail::{self, Inbox, MailError, Mailbox, Mailboxes, Part},
    mail_intake,
    mail_settings::Panel,
    model::{Entity, rfc3339},
    owners::Printable,
    storage::StorageError,
    store::is_duplicate,
    uploads::{owner_result, readable},
};
use axum::{
    Extension,
    body::Bytes,
    extract::{Path, Query, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::IntoResponse,
};
use erp4us_identity::Scope;
use futures_util::TryStreamExt;
use lettre::Address;
use mail_parser::{AddressList, MessageParser};
use mongodb::{
    Collection, Database, IndexModel,
    bson::{DateTime, Document, doc},
    options::IndexOptions,
};
use serde::{Deserialize, Serialize};
use std::{str::FromStr, sync::Arc, time::Duration};
use uuid::Uuid;

pub(crate) const INBOUND: &str = "inbound";
pub(crate) const OUTBOUND: &str = "outbound";
const RECEIVED: &str = "received";
/// Received but not taken: too large. Only its header fields are kept.
const SKIPPED: &str = "skipped";
const ACCEPTED: &str = "accepted";
const SENDING: &str = "sending";
const SENT: &str = "sent";
const FAILED: &str = "failed";
/// Messages taken per poll; the rest follow on the next poll.
const POLL_BATCH: usize = 25;
/// A send still marked `sending` after this was interrupted; a person decides about a retry.
const STALE_SEND: Duration = Duration::from_secs(300);
const MAX_RECIPIENTS: usize = 10;
const MAX_ATTACHMENTS: usize = 5;
const MAX_TEXT_CHARS: usize = 20_000;
const MAX_SHOWN_TEXT: usize = 16 * 1024;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct Attachment {
    file_name: String,
    media_type: String,
    size_bytes: i64,
    #[serde(default)]
    document_id: Option<String>,
    #[serde(default)]
    version: Option<i64>,
    /// Received mail only: `accepted` (stored, see `kind`) or `skipped` (see `reason`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    status: Option<String>,
    /// The type found in the content: pdf, e_invoice, png, jpeg, text or csv.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    kind: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    reason: Option<String>,
    /// Checksum of the stored bytes of an accepted attachment.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    sha256: Option<String>,
}

impl Attachment {
    fn sent(file_name: String, media_type: String, size_bytes: i64) -> Self {
        Self {
            file_name,
            media_type,
            size_bytes,
            document_id: None,
            version: None,
            status: None,
            kind: None,
            reason: None,
            sha256: None,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct MailRecord {
    #[serde(rename = "_id")]
    id: String,
    tenant_id: String,
    organization_id: String,
    direction: String,
    message_id: String,
    state: String,
    from: String,
    to: Vec<String>,
    /// Lowercase sender and recipients, for the per-partner list.
    addresses: Vec<String>,
    subject: String,
    attachments: Vec<Attachment>,
    about: Option<Entity>,
    about_key: Option<String>,
    command_id: Option<String>,
    declaration: Option<String>,
    actor_id: Option<String>,
    storage_key: String,
    size_bytes: i64,
    sha256: String,
    attempts: i32,
    error: Option<String>,
    /// Why a received mail was skipped.
    #[serde(default)]
    reason: Option<String>,
    created_at: DateTime,
    updated_at: DateTime,
    sent_at: Option<DateTime>,
}

#[derive(Serialize)]
struct MailView {
    id: String,
    direction: String,
    state: String,
    message_id: String,
    from: String,
    to: Vec<String>,
    subject: String,
    attachments: Vec<Attachment>,
    about: Option<Entity>,
    command_id: Option<String>,
    size_bytes: i64,
    attempts: i32,
    error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<String>,
    created_at: String,
    sent_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    text: Option<String>,
}

impl From<&MailRecord> for MailView {
    fn from(record: &MailRecord) -> Self {
        Self {
            id: record.id.clone(),
            direction: record.direction.clone(),
            state: record.state.clone(),
            message_id: record.message_id.clone(),
            from: record.from.clone(),
            to: record.to.clone(),
            subject: record.subject.clone(),
            attachments: record.attachments.clone(),
            about: record.about.clone(),
            command_id: record.command_id.clone(),
            size_bytes: record.size_bytes,
            attempts: record.attempts,
            error: record.error.clone(),
            reason: record.reason.clone(),
            created_at: rfc3339(record.created_at),
            sent_at: record.sent_at.map(rfc3339),
            text: None,
        }
    }
}

#[derive(Clone)]
pub(crate) struct Mail {
    /// The operator's mail file; it wins over Administration for the same company.
    pub(crate) file: Arc<Mailboxes>,
    /// Settings from Administration; `None` without a key file.
    pub(crate) panel: Option<Panel>,
    messages: Collection<MailRecord>,
    status: Collection<Document>,
}

fn index(keys: Document, unique: bool, name: &str, partial: Option<Document>) -> IndexModel {
    IndexModel::builder()
        .keys(keys)
        .options(
            IndexOptions::builder()
                .unique(unique)
                .name(name.to_owned())
                .partial_filter_expression(partial)
                .build(),
        )
        .build()
}

impl Mail {
    pub(crate) async fn open(
        database: &Database,
        file: Mailboxes,
        panel: Option<Panel>,
    ) -> mongodb::error::Result<Self> {
        let messages: Collection<MailRecord> = database.collection("mail_messages");
        let scope = |extra: Document| {
            let mut keys = doc! { "tenant_id": 1, "organization_id": 1 };
            keys.extend(extra);
            keys
        };
        messages
            .create_indexes([
                index(
                    scope(doc! { "direction": 1, "message_id": 1 }),
                    true,
                    "mail_message_v1",
                    None,
                ),
                index(
                    scope(doc! { "command_id": 1 }),
                    true,
                    "mail_command_v1",
                    Some(doc! { "command_id": { "$type": "string" } }),
                ),
                index(
                    scope(doc! { "direction": 1, "created_at": -1 }),
                    false,
                    "mail_recent_v1",
                    None,
                ),
                index(
                    scope(doc! { "addresses": 1, "created_at": -1 }),
                    false,
                    "mail_address_v1",
                    None,
                ),
                index(
                    scope(doc! { "about_key": 1, "created_at": -1 }),
                    false,
                    "mail_about_v1",
                    None,
                ),
            ])
            .await?;
        Ok(Self {
            file: Arc::new(file),
            panel,
            messages,
            status: database.collection("mailbox_status"),
        })
    }

    /// The company's mailbox: the mail file first, then Administration. Read on every use,
    /// so saved settings apply without a restart.
    async fn configured(&self, tenant: Uuid, organization: Uuid) -> Reply<Option<Arc<Mailbox>>> {
        if let Some(mailbox) = self.file.get(tenant, organization) {
            return Ok(Some(mailbox));
        }
        match &self.panel {
            None => Ok(None),
            Some(panel) => Ok(panel.get(tenant, organization).await?.map(Arc::new)),
        }
    }

    async fn mailbox(&self, scope: Scope) -> Reply<Arc<Mailbox>> {
        self.configured(scope.tenant, scope.organization)
            .await?
            .ok_or_else(|| conflict("No mailbox is configured for this company"))
    }

    /// Every mailbox to poll now.
    async fn all(&self) -> Vec<Arc<Mailbox>> {
        let mut all = self.file.all();
        let Some(panel) = &self.panel else {
            return all;
        };
        match panel.all().await {
            Ok(stored) => {
                for stored in &stored {
                    match panel.mailbox(stored) {
                        Some(mailbox)
                            if self
                                .file
                                .get(mailbox.tenant_id, mailbox.organization_id)
                                .is_none() =>
                        {
                            all.push(Arc::new(mailbox));
                        }
                        Some(_) => {}
                        None => tracing::warn!("A stored mailbox password cannot be read"),
                    }
                }
            }
            Err(_) => tracing::warn!("Mailbox settings could not be read"),
        }
        all
    }

    /// A changed or removed mailbox starts without the old poll result.
    pub(crate) async fn forget_status(&self, tenant: Uuid, organization: Uuid) {
        if self
            .status
            .delete_one(doc! { "_id": status_id(tenant, organization) })
            .await
            .is_err()
        {
            tracing::warn!("Mailbox status could not be reset");
        }
    }
}

fn scoped(tenant: Uuid, organization: Uuid) -> Document {
    doc! { "tenant_id": tenant.to_string(), "organization_id": organization.to_string() }
}

fn status_id(tenant: Uuid, organization: Uuid) -> String {
    format!("{tenant}:{organization}")
}

// --- status and connection test ------------------------------------------

#[derive(Serialize)]
struct Endpoint {
    host: String,
    port: u16,
    tls: mail::Tls,
    user: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    folder: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    from: Option<String>,
}

#[derive(Serialize)]
struct MailboxView {
    configured: bool,
    imap: Option<Endpoint>,
    smtp: Option<Endpoint>,
    last_poll_at: Option<String>,
    last_success_at: Option<String>,
    last_error: Option<String>,
}

pub(crate) async fn status(State(app): State<App>, Extension(scope): Extension<Scope>) -> Reply {
    let Some(mailbox) = app
        .mail
        .configured(scope.tenant, scope.organization)
        .await?
    else {
        return Ok(json(
            StatusCode::OK,
            &MailboxView {
                configured: false,
                imap: None,
                smtp: None,
                last_poll_at: None,
                last_success_at: None,
                last_error: None,
            },
        ));
    };
    let state = app
        .mail
        .status
        .find_one(doc! { "_id": status_id(scope.tenant, scope.organization) })
        .await
        .map_err(db_error)?
        .unwrap_or_default();
    let time = |name: &str| state.get_datetime(name).ok().map(|value| rfc3339(*value));
    Ok(json(
        StatusCode::OK,
        &MailboxView {
            configured: true,
            imap: Some(Endpoint {
                host: mailbox.imap.host.clone(),
                port: mailbox.imap.port,
                tls: mailbox.imap.tls,
                user: mailbox.imap.user.clone(),
                folder: Some(mailbox.imap.folder.clone()),
                from: None,
            }),
            smtp: Some(Endpoint {
                host: mailbox.smtp.host.clone(),
                port: mailbox.smtp.port,
                tls: mailbox.smtp.tls,
                user: mailbox.smtp.user.clone(),
                folder: None,
                from: Some(mailbox.smtp.from.clone()),
            }),
            last_poll_at: time("last_poll_at"),
            last_success_at: time("last_success_at"),
            last_error: state.get_str("last_error").ok().map(str::to_owned),
        },
    ))
}

#[derive(Serialize)]
pub(crate) struct Check {
    ok: bool,
    pub(crate) error: Option<&'static str>,
}

impl From<Result<(), MailError>> for Check {
    fn from(result: Result<(), MailError>) -> Self {
        Self {
            ok: result.is_ok(),
            error: result.err().map(MailError::text),
        }
    }
}

#[derive(Serialize)]
struct TestView {
    imap: Check,
    smtp: Check,
}

pub(crate) async fn test(State(app): State<App>, Extension(scope): Extension<Scope>) -> Reply {
    let mailbox = app.mail.mailbox(scope).await?;
    let (imap, smtp) = tokio::join!(
        mail::check_imap(&mailbox.imap),
        mail::check_smtp(&mailbox.smtp)
    );
    Ok(json(
        StatusCode::OK,
        &TestView {
            imap: imap.into(),
            smtp: smtp.into(),
        },
    ))
}

// --- inbound ---------------------------------------------------------------

/// Polls every configured inbox, re-read on each tick. Several Documents instances may poll at once: the unique
/// Message-ID index stores each message once, and `\Seen` is set only after it is stored.
pub(crate) async fn poll_forever(app: App, every: Duration) {
    if app.mail.file.all().is_empty() && app.mail.panel.is_none() {
        return;
    }
    let mut ticker = tokio::time::interval(every);
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        ticker.tick().await;
        for mailbox in app.mail.all().await {
            let outcome = poll(&app, &mailbox).await;
            let now = DateTime::now();
            let mut set = doc! { "last_poll_at": now };
            match outcome {
                Ok(()) => {
                    set.insert("last_success_at", now);
                    set.insert("last_error", mongodb::bson::Bson::Null);
                }
                Err(error) => {
                    tracing::warn!(reason = error, "Mailbox poll failed");
                    set.insert("last_error", error);
                }
            }
            let id = status_id(mailbox.tenant_id, mailbox.organization_id);
            if app
                .mail
                .status
                .update_one(doc! { "_id": id }, doc! { "$set": set })
                .upsert(true)
                .await
                .is_err()
            {
                tracing::warn!("Mailbox status could not be written");
            }
        }
    }
}

async fn poll(app: &App, mailbox: &Mailbox) -> Result<(), &'static str> {
    let mut inbox = Inbox::open(&mailbox.imap).await.map_err(MailError::text)?;
    let result = take_unseen(app, mailbox, &mut inbox).await;
    inbox.close().await;
    result
}

async fn take_unseen(app: &App, mailbox: &Mailbox, inbox: &mut Inbox) -> Result<(), &'static str> {
    for uid in inbox
        .unseen()
        .await
        .map_err(MailError::text)?
        .into_iter()
        .take(POLL_BATCH)
    {
        let size = inbox.size(uid).await.map_err(MailError::text)?;
        if size.is_none_or(|size| size as usize > app.config.max_bytes) {
            // Not taken, but listed with its reason; it stays in the mailbox for a person.
            let Some(header) = inbox.header(uid).await.map_err(MailError::text)? else {
                continue;
            };
            store_skipped(app, mailbox, &header, size.unwrap_or_default()).await?;
            inbox.mark_seen(uid).await.map_err(MailError::text)?;
            continue;
        }
        let Some(bytes) = inbox.message(uid).await.map_err(MailError::text)? else {
            continue;
        };
        store_inbound(app, mailbox, bytes).await?;
        inbox.mark_seen(uid).await.map_err(MailError::text)?;
    }
    Ok(())
}

struct Headers {
    message_id: String,
    from: String,
    to: Vec<String>,
    subject: String,
}

fn addresses(value: Option<AddressList<'_>>) -> Vec<String> {
    value
        .into_iter()
        .flat_map(|list| list.mailboxes())
        .filter_map(|mailbox| mailbox.address())
        .filter(|addr| addr.len() <= 254)
        .map(str::to_lowercase)
        .take(50)
        .collect()
}

fn clip(value: &str, max: usize) -> String {
    value
        .chars()
        .filter(|ch| !ch.is_control())
        .take(max)
        .collect()
}

fn parser() -> MessageParser {
    MessageParser::new().max_depth(6).max_parts(64)
}

fn read_headers(bytes: &[u8]) -> Headers {
    let sha = content::sha256_hex(bytes);
    let Some(message) = parser().parse_headers(bytes) else {
        return Headers {
            message_id: format!("sha256:{sha}"),
            from: String::new(),
            to: Vec::new(),
            subject: String::new(),
        };
    };
    let message_id = message
        .message_id()
        .filter(|id| (1..=250).contains(&id.len()) && !id.chars().any(char::is_control))
        .map_or_else(|| format!("sha256:{sha}"), str::to_owned);
    Headers {
        message_id,
        from: addresses(message.from())
            .into_iter()
            .next()
            .unwrap_or_default(),
        to: addresses(message.to()),
        subject: clip(message.subject().unwrap_or_default(), 300),
    }
}

/// The header fields and every attachment with the intake filter's verdict.
fn read_message(bytes: &[u8]) -> (Headers, Vec<mail_intake::Item>) {
    let items = parser()
        .parse(bytes)
        .map(|message| mail_intake::items(&message))
        .unwrap_or_default();
    (read_headers(bytes), items)
}

fn object_key(tenant: &str, organization: &str, sha256: &str) -> String {
    format!("{tenant}/{organization}/mail/{sha256}")
}

/// Bytes are keyed by their checksum: a retry writes the same object, and a second message
/// claiming an existing Message-ID cannot overwrite the first.
async fn put_object(
    app: &App,
    tenant: Uuid,
    organization: Uuid,
    media_type: &str,
    bytes: &[u8],
) -> Result<String, ()> {
    let key = object_key(
        &tenant.to_string(),
        &organization.to_string(),
        &content::sha256_hex(bytes),
    );
    match app.storage.put_new(&key, media_type, bytes.to_vec()).await {
        Ok(()) | Err(StorageError::Exists) => Ok(key),
        Err(_) => Err(()),
    }
}

const STORAGE_DOWN: &str =
    "Document storage is unavailable; the message stays unread and is retried";

async fn known(
    app: &App,
    tenant: Uuid,
    organization: Uuid,
    message_id: &str,
) -> Result<bool, &'static str> {
    let mut filter = scoped(tenant, organization);
    filter.insert("direction", INBOUND);
    filter.insert("message_id", message_id);
    app.mail
        .messages
        .find_one(filter)
        .await
        .map(|found| found.is_some())
        .map_err(|_| STORAGE_DOWN)
}

struct Received {
    headers: Headers,
    state: &'static str,
    attachments: Vec<Attachment>,
    storage_key: String,
    size_bytes: usize,
    sha256: String,
    reason: Option<String>,
}

async fn insert_inbound(app: &App, mailbox: &Mailbox, mail: Received) -> Result<(), &'static str> {
    let now = DateTime::now();
    let headers = mail.headers;
    let mut all = headers.to.clone();
    all.push(headers.from.clone());
    all.retain(|address| !address.is_empty());
    all.sort();
    all.dedup();
    let record = MailRecord {
        id: Uuid::new_v4().to_string(),
        tenant_id: mailbox.tenant_id.to_string(),
        organization_id: mailbox.organization_id.to_string(),
        direction: INBOUND.into(),
        message_id: headers.message_id,
        state: mail.state.into(),
        from: headers.from,
        to: headers.to,
        addresses: all,
        subject: headers.subject,
        attachments: mail.attachments,
        about: None,
        about_key: None,
        command_id: None,
        declaration: None,
        actor_id: None,
        storage_key: mail.storage_key,
        size_bytes: mail.size_bytes as i64,
        sha256: mail.sha256,
        attempts: 0,
        error: None,
        reason: mail.reason,
        created_at: now,
        updated_at: now,
        sent_at: None,
    };
    match app.mail.messages.insert_one(&record).await {
        Ok(_) => Ok(()),
        Err(error) if is_duplicate(&error) => Ok(()),
        Err(_) => Err(STORAGE_DOWN),
    }
}

/// A mail over the size limit: listed with its header fields and the reason, nothing stored.
async fn store_skipped(
    app: &App,
    mailbox: &Mailbox,
    header: &[u8],
    size: u32,
) -> Result<(), &'static str> {
    let headers = read_headers(header);
    if known(
        app,
        mailbox.tenant_id,
        mailbox.organization_id,
        &headers.message_id,
    )
    .await?
    {
        return Ok(());
    }
    let limit = app.config.max_bytes.div_ceil(1024 * 1024);
    insert_inbound(
        app,
        mailbox,
        Received {
            headers,
            state: SKIPPED,
            attachments: Vec::new(),
            storage_key: String::new(),
            size_bytes: size as usize,
            sha256: String::new(),
            reason: Some(format!(
                "The mail is larger than the {limit} MB limit and was not taken; it stays in the mailbox"
            )),
        },
    )
    .await
}

async fn store_inbound(app: &App, mailbox: &Mailbox, bytes: Vec<u8>) -> Result<(), &'static str> {
    let (tenant, organization) = (mailbox.tenant_id, mailbox.organization_id);
    let (headers, items) = {
        let bytes = bytes.clone();
        tokio::task::spawn_blocking(move || read_message(&bytes))
            .await
            .map_err(|_| STORAGE_DOWN)?
    };
    if known(app, tenant, organization, &headers.message_id).await? {
        return Ok(());
    }
    let mut attachments = Vec::with_capacity(items.len());
    for item in items {
        attachments.push(match item.verdict {
            Ok((kind, data)) => {
                put_object(app, tenant, organization, kind.media_type(), &data)
                    .await
                    .map_err(|_| STORAGE_DOWN)?;
                Attachment {
                    status: Some(ACCEPTED.into()),
                    kind: Some(kind.name().into()),
                    sha256: Some(content::sha256_hex(&data)),
                    ..Attachment::sent(item.file_name, kind.media_type().into(), data.len() as i64)
                }
            }
            Err(reason) => Attachment {
                status: Some(SKIPPED.into()),
                reason: Some(reason.into()),
                ..Attachment::sent(item.file_name, item.declared_type, item.size_bytes as i64)
            },
        });
    }
    let storage_key = put_object(app, tenant, organization, EML, &bytes)
        .await
        .map_err(|_| STORAGE_DOWN)?;
    insert_inbound(
        app,
        mailbox,
        Received {
            headers,
            state: RECEIVED,
            attachments,
            storage_key,
            size_bytes: bytes.len(),
            sha256: content::sha256_hex(&bytes),
            reason: None,
        },
    )
    .await
}

// --- reading -----------------------------------------------------------------

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ListQuery {
    direction: Option<String>,
    address: Option<String>,
    about: Option<String>,
    before: Option<String>,
    limit: Option<i64>,
}

#[derive(Serialize)]
struct Page {
    items: Vec<MailView>,
}

pub(crate) async fn list(
    State(app): State<App>,
    Extension(scope): Extension<Scope>,
    Query(query): Query<ListQuery>,
) -> Reply {
    let mut filter = scoped(scope.tenant, scope.organization);
    match query.direction.as_deref() {
        None => {}
        Some(direction @ (INBOUND | OUTBOUND)) => {
            filter.insert("direction", direction);
        }
        Some(_) => return Err(invalid("direction must be inbound or outbound")),
    }
    if let Some(address) = query.address.as_deref() {
        if Address::from_str(address).is_err() {
            return Err(invalid("address must be a mail address"));
        }
        filter.insert("addresses", address.to_lowercase());
    }
    if let Some(about) = query.about.as_deref() {
        let (kind, id) = about
            .split_once(':')
            .ok_or_else(|| invalid("about must be kind:id"))?;
        let entity = Entity {
            kind: kind.to_owned(),
            id: Uuid::try_parse(id).map_err(|_| invalid("about must be kind:id"))?,
        };
        entity.validate().map_err(invalid)?;
        filter.insert("about_key", entity.key());
    }
    if let Some(before) = query.before.as_deref() {
        let before = DateTime::parse_rfc3339_str(before)
            .map_err(|_| invalid("before must be an RFC 3339 time"))?;
        filter.insert("created_at", doc! { "$lt": before });
    }
    let limit = query.limit.unwrap_or(50);
    if !(1..=100).contains(&limit) {
        return Err(invalid("limit must be between 1 and 100"));
    }
    let items: Vec<MailRecord> = app
        .mail
        .messages
        .find(filter)
        .sort(doc! { "created_at": -1, "_id": -1 })
        .limit(limit)
        .max_time(Duration::from_secs(5))
        .await
        .map_err(db_error)?
        .try_collect()
        .await
        .map_err(db_error)?;
    Ok(json(
        StatusCode::OK,
        &Page {
            items: items.iter().map(MailView::from).collect(),
        },
    ))
}

async fn record(app: &App, scope: Scope, id: &str) -> Reply<MailRecord> {
    let id = Uuid::try_parse(id).map_err(|_| not_found())?.to_string();
    let mut filter = scoped(scope.tenant, scope.organization);
    filter.insert("_id", id);
    app.mail
        .messages
        .find_one(filter)
        .await
        .map_err(db_error)?
        .ok_or_else(not_found)
}

async fn stored_bytes(app: &App, record: &MailRecord) -> Reply<Vec<u8>> {
    let unavailable = || {
        fail(
            StatusCode::SERVICE_UNAVAILABLE,
            "Document storage is unavailable",
        )
    };
    let bytes = app
        .storage
        .get(&record.storage_key)
        .await
        .map_err(|_| unavailable())?;
    if content::sha256_hex(&bytes) != record.sha256 {
        tracing::error!("A stored mail failed its integrity check");
        return Err(unavailable());
    }
    Ok(bytes)
}

/// One message with its plain text; an HTML body is reduced to text without scripts, styles,
/// images or links being loaded. The text is the sender's data, shown as is.
pub(crate) async fn get(
    State(app): State<App>,
    Extension(scope): Extension<Scope>,
    Path(id): Path<String>,
) -> Reply {
    let record = record(&app, scope, &id).await?;
    if record.state == SKIPPED {
        return Ok(json(StatusCode::OK, &MailView::from(&record)));
    }
    let bytes = stored_bytes(&app, &record).await?;
    let text = tokio::task::spawn_blocking(move || {
        parser()
            .parse(&bytes)
            .and_then(|message| message.body_text(0).map(|text| text.into_owned()))
            .map(|text| {
                let mut end = text.len().min(MAX_SHOWN_TEXT);
                while !text.is_char_boundary(end) {
                    end -= 1;
                }
                text[..end].to_owned()
            })
    })
    .await
    .map_err(|_| fail(StatusCode::SERVICE_UNAVAILABLE, "Mail reading is busy"))?;
    let mut view = MailView::from(&record);
    view.text = Some(text.unwrap_or_default());
    Ok(json(StatusCode::OK, &view))
}

/// The bytes of one accepted attachment of a received mail, by its position in `attachments`.
/// Always a download: never rendered inline, never sniffed by the browser.
pub(crate) async fn attachment_file(
    State(app): State<App>,
    Extension(scope): Extension<Scope>,
    Path((id, index)): Path<(String, usize)>,
) -> Reply {
    let record = record(&app, scope, &id).await?;
    let item = record
        .attachments
        .get(index)
        .filter(|item| record.direction == INBOUND && item.status.as_deref() == Some(ACCEPTED))
        .ok_or_else(not_found)?;
    let sha256 = item.sha256.as_deref().ok_or_else(not_found)?;
    let key = object_key(&record.tenant_id, &record.organization_id, sha256);
    let unavailable = || {
        fail(
            StatusCode::SERVICE_UNAVAILABLE,
            "Document storage is unavailable",
        )
    };
    let bytes = app.storage.get(&key).await.map_err(|_| unavailable())?;
    if content::sha256_hex(&bytes) != sha256 {
        tracing::error!("A stored mail attachment failed its integrity check");
        return Err(unavailable());
    }
    let mut response = (StatusCode::OK, axum::body::Body::from(bytes)).into_response();
    let map = response.headers_mut();
    if let Ok(value) = HeaderValue::from_str(&item.media_type) {
        map.insert(header::CONTENT_TYPE, value);
    }
    map.insert(
        header::CONTENT_DISPOSITION,
        download_disposition(&item.file_name),
    );
    map.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    map.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static("default-src 'none'; sandbox"),
    );
    if let Ok(value) = HeaderValue::from_str(sha256) {
        map.insert("X-Document-Sha256", value);
    }
    Ok(no_store(response))
}

// --- outbound ----------------------------------------------------------------

/// A stored document version, or the printable PDF of a record its owner renders.
#[derive(Deserialize, Serialize)]
#[serde(untagged, deny_unknown_fields)]
enum AttachmentRef {
    Version { document_id: Uuid, version: i64 },
    Printable { kind: String, id: Uuid },
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SendRequest {
    #[serde(skip_serializing)]
    command_id: String,
    to: Vec<String>,
    subject: String,
    text: String,
    #[serde(default)]
    attachments: Vec<AttachmentRef>,
    #[serde(default)]
    about: Option<Entity>,
}

fn valid_command_id(value: &str) -> bool {
    (1..=64).contains(&value.len())
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

fn validate(request: &SendRequest) -> Reply<Vec<Address>> {
    if !valid_command_id(&request.command_id) {
        return Err(invalid("command_id must be 1-64 letters, digits, - or _"));
    }
    if request.to.is_empty() || request.to.len() > MAX_RECIPIENTS {
        return Err(invalid("Send to 1-10 recipients"));
    }
    let to = request
        .to
        .iter()
        .map(|address| Address::from_str(address.trim()))
        .collect::<Result<Vec<_>, _>>()
        .map_err(|_| invalid("Every recipient must be a mail address"))?;
    let subject = request.subject.trim();
    if subject.is_empty() || subject.chars().count() > 200 || subject.chars().any(char::is_control)
    {
        return Err(invalid("subject must be 1-200 characters on one line"));
    }
    if request.text.trim().is_empty() || request.text.chars().count() > MAX_TEXT_CHARS {
        return Err(invalid("text must be 1-20000 characters"));
    }
    if request.attachments.len() > MAX_ATTACHMENTS {
        return Err(invalid("Attach at most 5 documents"));
    }
    if let Some(about) = &request.about {
        about.validate().map_err(invalid)?;
    }
    Ok(to)
}

fn rfc2822(now: DateTime) -> String {
    let seconds = now.timestamp_millis().div_euclid(1000);
    let (days, rest) = (seconds.div_euclid(86_400), seconds.rem_euclid(86_400));
    // Civil date from days since 1970-01-01 (H. Hinnant's algorithm).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    const WEEKDAYS: [&str; 7] = ["Thu", "Fri", "Sat", "Sun", "Mon", "Tue", "Wed"];
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    format!(
        "{}, {day:02} {} {year} {:02}:{:02}:{:02} +0000",
        WEEKDAYS[days.rem_euclid(7) as usize],
        MONTHS[(month - 1) as usize],
        rest / 3600,
        rest % 3600 / 60,
        rest % 60
    )
}

pub(crate) async fn send(
    State(app): State<App>,
    Extension(scope): Extension<Scope>,
    headers: HeaderMap,
    body: Bytes,
) -> Reply {
    let request: SendRequest = parse_json(&headers, &body)?;
    let to = validate(&request)?;
    let mailbox = app.mail.mailbox(scope).await?;
    let declaration = content::sha256_hex(
        serde_json::to_string(&request)
            .unwrap_or_default()
            .as_bytes(),
    );
    if let Some(existing) = by_command(&app, scope, &request.command_id).await? {
        return resume(&app, &mailbox, existing, &declaration, to).await;
    }

    let mut parts = Vec::new();
    for reference in &request.attachments {
        parts.push(attachment(&app, &headers, scope, reference).await?);
    }
    if parts.iter().map(|(_, bytes)| bytes.len()).sum::<usize>() > app.config.max_bytes {
        return Err(fail(
            StatusCode::PAYLOAD_TOO_LARGE,
            "The attachments exceed the configured size limit",
        ));
    }
    let from = mailbox.smtp.from.clone();
    let domain = from
        .rsplit_once('@')
        .map_or("localhost", |(_, domain)| domain);
    let message_id = format!("<{}@{domain}>", Uuid::new_v4());
    let now = DateTime::now();
    let recipients: Vec<String> = to.iter().map(ToString::to_string).collect();
    let attachments: Vec<Part<'_>> = parts
        .iter()
        .map(|(attachment, bytes)| Part {
            file_name: &attachment.file_name,
            media_type: &attachment.media_type,
            bytes,
        })
        .collect();
    let bytes = mail::compose(&mail::Outgoing {
        from: &from,
        to: &recipients,
        subject: request.subject.trim(),
        text: &request.text,
        message_id: &message_id,
        date: &rfc2822(now),
        attachments: &attachments,
    });
    let storage_key = put_object(&app, scope.tenant, scope.organization, EML, &bytes)
        .await
        .map_err(|_| {
            fail(
                StatusCode::SERVICE_UNAVAILABLE,
                "Document storage is unavailable; retry the same request",
            )
        })?;
    let mut addresses: Vec<String> = recipients.iter().map(|a| a.to_lowercase()).collect();
    addresses.push(from.to_lowercase());
    addresses.sort();
    addresses.dedup();
    let record = MailRecord {
        id: Uuid::new_v4().to_string(),
        tenant_id: scope.tenant.to_string(),
        organization_id: scope.organization.to_string(),
        direction: OUTBOUND.into(),
        message_id: message_id.trim_matches(['<', '>']).to_owned(),
        state: SENDING.into(),
        from,
        to: recipients,
        addresses,
        subject: request.subject.trim().to_owned(),
        attachments: parts
            .into_iter()
            .map(|(attachment, _)| attachment)
            .collect(),
        about_key: request.about.as_ref().map(Entity::key),
        about: request.about,
        command_id: Some(request.command_id.clone()),
        declaration: Some(declaration.clone()),
        actor_id: Some(scope.actor.to_string()),
        storage_key,
        size_bytes: bytes.len() as i64,
        sha256: content::sha256_hex(&bytes),
        attempts: 1,
        error: None,
        reason: None,
        created_at: now,
        updated_at: now,
        sent_at: None,
    };
    match app.mail.messages.insert_one(&record).await {
        Ok(_) => {}
        Err(error) if is_duplicate(&error) => {
            let existing = by_command(&app, scope, &request.command_id)
                .await?
                .ok_or_else(|| conflict("The mail is being sent; retry the request later"))?;
            return resume(&app, &mailbox, existing, &declaration, to).await;
        }
        Err(error) => return Err(db_error(error)),
    }
    let record = deliver(&app, &mailbox, record, to, &bytes).await?;
    Ok(json(StatusCode::CREATED, &MailView::from(&record)))
}

async fn attachment(
    app: &App,
    headers: &HeaderMap,
    scope: Scope,
    reference: &AttachmentRef,
) -> Reply<(Attachment, Vec<u8>)> {
    match reference {
        AttachmentRef::Version {
            document_id,
            version,
        } => {
            let document_id = document_id.to_string();
            let document = app
                .store
                .document(scope, &document_id)
                .await
                .map_err(db_error)?
                .ok_or_else(not_found)?;
            readable(app, headers, scope, &document).await?;
            let version = app
                .store
                .version(scope, &document_id, *version)
                .await
                .map_err(db_error)?
                .ok_or_else(not_found)?;
            let bytes = verified_bytes(app, &version).await?;
            Ok((
                Attachment {
                    document_id: Some(version.document_id),
                    version: Some(version.version),
                    ..Attachment::sent(version.file_name, version.media_type, version.size_bytes)
                },
                bytes,
            ))
        }
        AttachmentRef::Printable { kind, id } => {
            let entity = Entity {
                kind: kind.clone(),
                id: *id,
            };
            entity.validate().map_err(invalid)?;
            if !app.owners.knows(kind) {
                return Err(invalid("No owner is configured for this record kind"));
            }
            match app
                .owners
                .printable(headers, scope, &entity, app.config.max_bytes)
                .await
            {
                Printable::Pdf { file_name, bytes } => Ok((
                    Attachment::sent(file_name, content::PDF.into(), bytes.len() as i64),
                    bytes,
                )),
                Printable::Refused(verdict) => {
                    owner_result(verdict)?;
                    Err(unavailable())
                }
            }
        }
    }
}

async fn by_command(app: &App, scope: Scope, command_id: &str) -> Reply<Option<MailRecord>> {
    let mut filter = scoped(scope.tenant, scope.organization);
    filter.insert("command_id", command_id);
    app.mail.messages.find_one(filter).await.map_err(db_error)
}

/// The same command again: a sent mail is returned as it is; only a failed one is sent again.
async fn resume(
    app: &App,
    mailbox: &Mailbox,
    existing: MailRecord,
    declaration: &str,
    to: Vec<Address>,
) -> Reply {
    if existing.declaration.as_deref() != Some(declaration) {
        return Err(conflict("The command_id was used with a different mail"));
    }
    let mut filter = doc! { "_id": &existing.id, "attempts": existing.attempts };
    match existing.state.as_str() {
        SENT => return Ok(json(StatusCode::OK, &MailView::from(&existing))),
        SENDING => {
            let age = DateTime::now().timestamp_millis() - existing.updated_at.timestamp_millis();
            if age < STALE_SEND.as_millis() as i64 {
                return Err(conflict("The mail is being sent; retry the request later"));
            }
            // We cannot know whether the server took it; a person decides about a retry.
            filter.insert("state", SENDING);
            let failed = app
                .mail
                .messages
                .find_one_and_update(
                    filter,
                    doc! { "$set": {
                        "state": FAILED,
                        "error": "The send was interrupted; the mail may have been delivered. Retry to send it again.",
                        "updated_at": DateTime::now(),
                    } },
                )
                .return_document(mongodb::options::ReturnDocument::After)
                .await
                .map_err(db_error)?
                .ok_or_else(|| conflict("The mail is being sent; retry the request later"))?;
            return Ok(json(StatusCode::OK, &MailView::from(&failed)));
        }
        _ => {}
    }
    filter.insert("state", FAILED);
    let claimed = app
        .mail
        .messages
        .find_one_and_update(
            filter,
            doc! {
                "$set": { "state": SENDING, "error": mongodb::bson::Bson::Null, "updated_at": DateTime::now() },
                "$inc": { "attempts": 1 },
            },
        )
        .return_document(mongodb::options::ReturnDocument::After)
        .await
        .map_err(db_error)?
        .ok_or_else(|| conflict("The mail is being sent; retry the request later"))?;
    let bytes = stored_bytes(app, &claimed).await?;
    let record = deliver(app, mailbox, claimed, to, &bytes).await?;
    Ok(json(StatusCode::OK, &MailView::from(&record)))
}

async fn deliver(
    app: &App,
    mailbox: &Mailbox,
    record: MailRecord,
    to: Vec<Address>,
    bytes: &[u8],
) -> Reply<MailRecord> {
    let outcome = match mailbox.sender() {
        Some(from) => mail::send(&mailbox.smtp, from, to, bytes).await,
        None => Err(MailError::Refused),
    };
    let now = DateTime::now();
    let update = match outcome {
        Ok(()) => doc! { "$set": { "state": SENT, "sent_at": now, "updated_at": now } },
        Err(error) => {
            tracing::warn!(reason = error.text(), "Sending a mail failed");
            doc! { "$set": { "state": FAILED, "error": error.text(), "updated_at": now } }
        }
    };
    app.mail
        .messages
        .find_one_and_update(
            doc! { "_id": &record.id, "state": SENDING, "attempts": record.attempts },
            update,
        )
        .return_document(mongodb::options::ReturnDocument::After)
        .await
        .map_err(db_error)?
        .ok_or_else(|| -> Fail { conflict("The mail changed while it was sent") })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_the_date_header() {
        let date = DateTime::parse_rfc3339_str("2026-12-15T09:05:07Z").expect("time");
        assert_eq!(rfc2822(date), "Tue, 15 Dec 2026 09:05:07 +0000");
        let leap = DateTime::parse_rfc3339_str("2024-02-29T23:59:59Z").expect("time");
        assert_eq!(rfc2822(leap), "Thu, 29 Feb 2024 23:59:59 +0000");
    }

    #[test]
    fn reads_headers_and_falls_back_to_a_checksum_id() {
        let mail = b"From: Lieferant <Info@Supplier.example>\r\nTo: buyer@example.test\r\n\
            Subject: Auftragsbest\xc3\xa4tigung 4711\r\nMessage-ID: <c-4711@supplier.example>\r\n\r\nDanke.\r\n";
        let headers = read_headers(mail);
        assert_eq!(headers.message_id, "c-4711@supplier.example");
        assert_eq!(headers.from, "info@supplier.example");
        assert_eq!(headers.to, ["buyer@example.test"]);
        assert_eq!(headers.subject, "Auftragsbestätigung 4711");
        let bare = read_headers(b"Subject: x\r\n\r\nno id\r\n");
        assert!(bare.message_id.starts_with("sha256:"));
    }
}
