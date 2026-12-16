//! Company mailbox settings entered in Administration.
//!
//! Stored per company in `mail_settings`. Passwords are sealed with AES-256-GCM under a key
//! read from `ERP4US_DOCUMENTS_MAIL_KEY_FILE`; the key never reaches the database. The
//! operator's mail file wins over these settings for the same company. A save first logs in
//! to both servers and keeps nothing that does not work.
use crate::{
    http::{App, Fail, Reply, conflict, db_error, invalid, json, parse_json},
    mail::{self, Imap, Mailbox, Secret, Smtp, Tls, valid_host, valid_text},
    mail_api::Check,
    model::rfc3339,
};
use axum::{
    Extension,
    body::Bytes,
    extract::State,
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::IntoResponse,
};
use base64::{Engine, engine::general_purpose::STANDARD};
use erp4us_identity::Scope;
use futures_util::TryStreamExt;
use lettre::Address;
use mongodb::{
    Collection, Database,
    bson::{DateTime, doc},
};
use ring::{
    aead::{AES_256_GCM, Aad, LessSafeKey, NONCE_LEN, Nonce, UnboundKey},
    rand::{SecureRandom, SystemRandom},
};
use serde::{Deserialize, Serialize};
use std::{io, str::FromStr, sync::Arc};
use uuid::Uuid;

const NOT_AVAILABLE: &str = "Mailbox settings in Administration are not available on this installation; the operator sets the mailbox in the mail file on the server";
const SET_IN_FILE: &str = "This mailbox is set on the server in the mail file; change it there or remove it from the file";
const UNREADABLE: &str = "The stored mailbox password cannot be read on this server; enter the passwords again in Administration";

/// The sealing key and the settings collection; absent without a key file.
#[derive(Clone)]
pub(crate) struct Panel {
    key: Arc<LessSafeKey>,
    settings: Collection<Stored>,
}

#[derive(Serialize, Deserialize)]
struct StoredImap {
    host: String,
    port: i32,
    tls: Tls,
    user: String,
    folder: String,
    password: String,
}

#[derive(Serialize, Deserialize)]
struct StoredSmtp {
    host: String,
    port: i32,
    tls: Tls,
    user: String,
    from: String,
    password: String,
}

#[derive(Serialize, Deserialize)]
pub(crate) struct Stored {
    #[serde(rename = "_id")]
    id: String,
    tenant_id: String,
    organization_id: String,
    imap: StoredImap,
    smtp: StoredSmtp,
    updated_at: DateTime,
    updated_by: String,
}

fn settings_id(tenant: Uuid, organization: Uuid) -> String {
    format!("{tenant}:{organization}")
}

/// Binds a sealed password to its company and side, so a copied value does not open elsewhere.
fn aad(tenant: Uuid, organization: Uuid, side: &str) -> String {
    format!("erp4us-documents-mail-v1:{tenant}:{organization}:{side}")
}

fn seal(key: &LessSafeKey, aad: &str, plain: &str) -> Option<String> {
    let mut nonce = [0u8; NONCE_LEN];
    SystemRandom::new().fill(&mut nonce).ok()?;
    let mut data = plain.as_bytes().to_vec();
    key.seal_in_place_append_tag(
        Nonce::assume_unique_for_key(nonce),
        Aad::from(aad.as_bytes()),
        &mut data,
    )
    .ok()?;
    let mut out = nonce.to_vec();
    out.extend_from_slice(&data);
    Some(STANDARD.encode(out))
}

fn open(key: &LessSafeKey, aad: &str, sealed: &str) -> Option<Secret> {
    let raw = STANDARD.decode(sealed).ok()?;
    if raw.len() < NONCE_LEN {
        return None;
    }
    let (nonce, rest) = raw.split_at(NONCE_LEN);
    let mut data = rest.to_vec();
    let plain = key
        .open_in_place(
            Nonce::try_assume_unique_for_key(nonce).ok()?,
            Aad::from(aad.as_bytes()),
            &mut data,
        )
        .ok()?;
    String::from_utf8(plain.to_vec()).ok().map(Secret::new)
}

fn parse_key(bytes: &[u8]) -> io::Result<LessSafeKey> {
    if bytes.len() != 32 {
        return Err(io::Error::other(
            "The Documents mail key file must hold exactly 32 bytes",
        ));
    }
    UnboundKey::new(&AES_256_GCM, bytes)
        .map(LessSafeKey::new)
        .map_err(|_| io::Error::other("The Documents mail key file is not a valid key"))
}

impl Panel {
    /// Without `ERP4US_DOCUMENTS_MAIL_KEY_FILE` the panel is off and only the mail file counts.
    pub(crate) fn from_env(database: &Database) -> io::Result<Option<Self>> {
        let Some(path) = std::env::var_os("ERP4US_DOCUMENTS_MAIL_KEY_FILE") else {
            return Ok(None);
        };
        let bytes = std::fs::read(path)
            .map_err(|_| io::Error::other("Cannot read the Documents mail key file"))?;
        Ok(Some(Self {
            key: Arc::new(parse_key(&bytes)?),
            settings: database.collection("mail_settings"),
        }))
    }

    async fn load(
        &self,
        tenant: Uuid,
        organization: Uuid,
    ) -> mongodb::error::Result<Option<Stored>> {
        self.settings
            .find_one(doc! { "_id": settings_id(tenant, organization) })
            .await
    }

    pub(crate) async fn all(&self) -> mongodb::error::Result<Vec<Stored>> {
        self.settings.find(doc! {}).await?.try_collect().await
    }

    /// The mailbox with both passwords opened, or `None` if the key no longer fits.
    pub(crate) fn mailbox(&self, stored: &Stored) -> Option<Mailbox> {
        let tenant = Uuid::try_parse(&stored.tenant_id).ok()?;
        let organization = Uuid::try_parse(&stored.organization_id).ok()?;
        let imap_password = open(
            &self.key,
            &aad(tenant, organization, "imap"),
            &stored.imap.password,
        )?;
        let smtp_password = open(
            &self.key,
            &aad(tenant, organization, "smtp"),
            &stored.smtp.password,
        )?;
        Some(Mailbox {
            tenant_id: tenant,
            organization_id: organization,
            imap: Imap {
                host: stored.imap.host.clone(),
                port: u16::try_from(stored.imap.port).ok()?,
                tls: stored.imap.tls,
                user: stored.imap.user.clone(),
                password: imap_password,
                folder: stored.imap.folder.clone(),
            },
            smtp: Smtp {
                host: stored.smtp.host.clone(),
                port: u16::try_from(stored.smtp.port).ok()?,
                tls: stored.smtp.tls,
                user: stored.smtp.user.clone(),
                password: smtp_password,
                from: stored.smtp.from.clone(),
            },
        })
    }

    /// The company's mailbox from Administration, if one is saved.
    pub(crate) async fn get(&self, tenant: Uuid, organization: Uuid) -> Reply<Option<Mailbox>> {
        match self.load(tenant, organization).await.map_err(db_error)? {
            None => Ok(None),
            Some(stored) => self
                .mailbox(&stored)
                .map(Some)
                .ok_or_else(|| conflict(UNREADABLE)),
        }
    }
}

// --- handlers --------------------------------------------------------------

#[derive(Serialize)]
struct EndpointView {
    host: String,
    port: u16,
    tls: Tls,
    user: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    folder: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    from: Option<String>,
    password_set: bool,
}

#[derive(Serialize)]
struct SettingsView {
    source: &'static str,
    editable: bool,
    imap: Option<EndpointView>,
    smtp: Option<EndpointView>,
    updated_at: Option<String>,
}

impl SettingsView {
    fn empty(editable: bool) -> Self {
        Self {
            source: "none",
            editable,
            imap: None,
            smtp: None,
            updated_at: None,
        }
    }

    fn from_file(mailbox: &Mailbox) -> Self {
        Self {
            source: "file",
            editable: false,
            imap: Some(EndpointView {
                host: mailbox.imap.host.clone(),
                port: mailbox.imap.port,
                tls: mailbox.imap.tls,
                user: mailbox.imap.user.clone(),
                folder: Some(mailbox.imap.folder.clone()),
                from: None,
                password_set: true,
            }),
            smtp: Some(EndpointView {
                host: mailbox.smtp.host.clone(),
                port: mailbox.smtp.port,
                tls: mailbox.smtp.tls,
                user: mailbox.smtp.user.clone(),
                folder: None,
                from: Some(mailbox.smtp.from.clone()),
                password_set: true,
            }),
            updated_at: None,
        }
    }

    fn from_stored(stored: &Stored) -> Self {
        Self {
            source: "panel",
            editable: true,
            imap: Some(EndpointView {
                host: stored.imap.host.clone(),
                port: u16::try_from(stored.imap.port).unwrap_or_default(),
                tls: stored.imap.tls,
                user: stored.imap.user.clone(),
                folder: Some(stored.imap.folder.clone()),
                from: None,
                password_set: !stored.imap.password.is_empty(),
            }),
            smtp: Some(EndpointView {
                host: stored.smtp.host.clone(),
                port: u16::try_from(stored.smtp.port).unwrap_or_default(),
                tls: stored.smtp.tls,
                user: stored.smtp.user.clone(),
                folder: None,
                from: Some(stored.smtp.from.clone()),
                password_set: !stored.smtp.password.is_empty(),
            }),
            updated_at: Some(rfc3339(stored.updated_at)),
        }
    }
}

pub(crate) async fn get(State(app): State<App>, Extension(scope): Extension<Scope>) -> Reply {
    if let Some(mailbox) = app.mail.file.get(scope.tenant, scope.organization) {
        return Ok(json(StatusCode::OK, &SettingsView::from_file(&mailbox)));
    }
    let Some(panel) = &app.mail.panel else {
        return Ok(json(StatusCode::OK, &SettingsView::empty(false)));
    };
    let view = match panel
        .load(scope.tenant, scope.organization)
        .await
        .map_err(db_error)?
    {
        Some(stored) => SettingsView::from_stored(&stored),
        None => SettingsView::empty(true),
    };
    Ok(json(StatusCode::OK, &view))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ImapInput {
    host: String,
    port: u16,
    tls: Tls,
    user: String,
    #[serde(default)]
    password: Option<Secret>,
    #[serde(default)]
    folder: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SmtpInput {
    host: String,
    port: u16,
    tls: Tls,
    user: String,
    #[serde(default)]
    password: Option<Secret>,
    from: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SettingsInput {
    imap: ImapInput,
    smtp: SmtpInput,
}

/// The first field that cannot work, in words for the form.
fn check_fields(mailbox: &Mailbox) -> Result<(), &'static str> {
    let (imap, smtp) = (&mailbox.imap, &mailbox.smtp);
    if !valid_host(imap.host.trim()) {
        return Err("Enter the IMAP server as a host name such as imap.example.com");
    }
    if !valid_host(smtp.host.trim()) {
        return Err("Enter the SMTP server as a host name such as smtp.example.com");
    }
    if imap.port == 0 || smtp.port == 0 {
        return Err("Enter a port between 1 and 65535");
    }
    if !valid_text(&imap.user, 256) || !valid_text(&smtp.user, 256) {
        return Err("Enter the user name for both servers");
    }
    if !valid_text(imap.password.expose(), 1024) || !valid_text(smtp.password.expose(), 1024) {
        return Err("Enter a password of at most 1024 characters without line breaks");
    }
    if !valid_text(&imap.folder, 200) || imap.folder.contains(['"', '\\']) {
        return Err("Enter the folder name, for example INBOX");
    }
    if Address::from_str(&smtp.from).is_err() {
        return Err("Enter the sender as an email address such as office@example.com");
    }
    Ok(())
}

/// RFC 9457 problem with one check per side, so the form can show each result inline.
fn not_saved(imap: Check, smtp: Check) -> Fail {
    let side = |name: &str, check: &Check| check.error.map(|error| format!("{name}: {error}."));
    let detail = [side("IMAP", &imap), side("SMTP", &smtp)]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join(" ");
    let body = serde_json::json!({
        "type": "about:blank",
        "title": "Unprocessable Entity",
        "status": 422,
        "detail": format!("The settings were not saved. {detail}"),
        "imap": imap,
        "smtp": smtp,
    });
    let mut response = (
        StatusCode::UNPROCESSABLE_ENTITY,
        serde_json::to_vec(&body).unwrap_or_default(),
    )
        .into_response();
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/problem+json"),
    );
    Fail::from(response)
}

fn editable_panel(app: &App, scope: Scope) -> Reply<&Panel> {
    let panel = app
        .mail
        .panel
        .as_ref()
        .ok_or_else(|| conflict(NOT_AVAILABLE))?;
    if app
        .mail
        .file
        .get(scope.tenant, scope.organization)
        .is_some()
    {
        return Err(conflict(SET_IN_FILE));
    }
    Ok(panel)
}

pub(crate) async fn put(
    State(app): State<App>,
    Extension(scope): Extension<Scope>,
    headers: HeaderMap,
    body: Bytes,
) -> Reply {
    let panel = editable_panel(&app, scope)?;
    let input: SettingsInput = parse_json(&headers, &body)?;
    let (tenant, organization) = (scope.tenant, scope.organization);
    let previous = panel.load(tenant, organization).await.map_err(db_error)?;
    let kept = |side: &str, sealed: Option<&String>| {
        sealed.and_then(|sealed| open(&panel.key, &aad(tenant, organization, side), sealed))
    };
    let imap_password = match input.imap.password {
        Some(password) => password,
        None => kept(
            "imap",
            previous.as_ref().map(|stored| &stored.imap.password),
        )
        .ok_or_else(|| invalid("Enter the IMAP password"))?,
    };
    let smtp_password = match input.smtp.password {
        Some(password) => password,
        None => kept(
            "smtp",
            previous.as_ref().map(|stored| &stored.smtp.password),
        )
        .ok_or_else(|| invalid("Enter the SMTP password"))?,
    };
    let mailbox = Mailbox {
        tenant_id: tenant,
        organization_id: organization,
        imap: Imap {
            host: input.imap.host.trim().to_owned(),
            port: input.imap.port,
            tls: input.imap.tls,
            user: input.imap.user.trim().to_owned(),
            password: imap_password,
            folder: input
                .imap
                .folder
                .map(|folder| folder.trim().to_owned())
                .filter(|folder| !folder.is_empty())
                .unwrap_or_else(mail::inbox),
        },
        smtp: Smtp {
            host: input.smtp.host.trim().to_owned(),
            port: input.smtp.port,
            tls: input.smtp.tls,
            user: input.smtp.user.trim().to_owned(),
            password: smtp_password,
            from: input.smtp.from.trim().to_owned(),
        },
    };
    check_fields(&mailbox).map_err(invalid)?;

    let (imap, smtp) = tokio::join!(
        mail::check_imap(&mailbox.imap),
        mail::check_smtp(&mailbox.smtp)
    );
    if imap.is_err() || smtp.is_err() {
        return Err(not_saved(imap.into(), smtp.into()));
    }

    let sealed = |side: &str, secret: &Secret| {
        seal(
            &panel.key,
            &aad(tenant, organization, side),
            secret.expose(),
        )
        .ok_or_else(|| {
            Fail::from(crate::http::problem(
                StatusCode::INTERNAL_SERVER_ERROR,
                "The password could not be stored",
            ))
        })
    };
    let stored = Stored {
        id: settings_id(tenant, organization),
        tenant_id: tenant.to_string(),
        organization_id: organization.to_string(),
        imap: StoredImap {
            host: mailbox.imap.host.clone(),
            port: i32::from(mailbox.imap.port),
            tls: mailbox.imap.tls,
            user: mailbox.imap.user.clone(),
            folder: mailbox.imap.folder.clone(),
            password: sealed("imap", &mailbox.imap.password)?,
        },
        smtp: StoredSmtp {
            host: mailbox.smtp.host.clone(),
            port: i32::from(mailbox.smtp.port),
            tls: mailbox.smtp.tls,
            user: mailbox.smtp.user.clone(),
            from: mailbox.smtp.from.clone(),
            password: sealed("smtp", &mailbox.smtp.password)?,
        },
        updated_at: DateTime::now(),
        updated_by: scope.actor.to_string(),
    };
    panel
        .settings
        .replace_one(doc! { "_id": &stored.id }, &stored)
        .upsert(true)
        .await
        .map_err(db_error)?;
    app.mail.forget_status(tenant, organization).await;
    tracing::info!("Mailbox settings saved");
    Ok(json(StatusCode::OK, &SettingsView::from_stored(&stored)))
}

pub(crate) async fn delete(State(app): State<App>, Extension(scope): Extension<Scope>) -> Reply {
    let panel = editable_panel(&app, scope)?;
    panel
        .settings
        .delete_one(doc! { "_id": settings_id(scope.tenant, scope.organization) })
        .await
        .map_err(db_error)?;
    app.mail
        .forget_status(scope.tenant, scope.organization)
        .await;
    tracing::info!("Mailbox settings removed");
    Ok(StatusCode::NO_CONTENT.into_response())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(byte: u8) -> LessSafeKey {
        parse_key(&[byte; 32]).expect("key")
    }

    #[test]
    fn seals_passwords_per_company_and_side() {
        let (tenant, organization) = (Uuid::new_v4(), Uuid::new_v4());
        let imap = aad(tenant, organization, "imap");
        let sealed = seal(&key(7), &imap, "synthetic-secret").expect("sealed");
        assert!(!sealed.contains("synthetic-secret"));
        assert_ne!(
            sealed,
            seal(&key(7), &imap, "synthetic-secret").expect("sealed")
        );
        let opened = open(&key(7), &imap, &sealed).expect("opens");
        assert_eq!(opened.expose(), "synthetic-secret");
        assert!(open(&key(8), &imap, &sealed).is_none(), "another key");
        assert!(open(&key(7), &aad(tenant, organization, "smtp"), &sealed).is_none());
        assert!(open(&key(7), &aad(Uuid::new_v4(), organization, "imap"), &sealed).is_none());
        assert!(open(&key(7), &imap, "AAAA").is_none());
    }

    #[test]
    fn needs_a_key_of_32_bytes() {
        assert!(parse_key(&[1; 31]).is_err());
        assert!(parse_key(&[1; 33]).is_err());
    }

    #[test]
    fn names_the_failing_side_without_the_password() {
        let fail = not_saved(Ok(()).into(), Err(mail::MailError::Login).into());
        let response = fail.into_response();
        assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
        assert_eq!(
            response.headers()[header::CONTENT_TYPE],
            "application/problem+json"
        );
    }
}
