//! The mail at one record as timeline entries: what came in and went out about it, with its
//! attachments. Read from the stored mail; nothing is written.
use crate::{
    http::{App, Reply, db_error, invalid, json},
    mail_api::{INBOUND, MailRecord, scoped},
    mail_match,
    model::{Entity, rfc3339},
};
use axum::{
    extract::{Extension, Path, Query, State},
    http::StatusCode,
};
use erp4us_identity::Scope;
use erp4us_record_file::{Attachment, Entry, RecordRef, Severity, Source, Timeline};
use futures_util::TryStreamExt;
use mongodb::bson::doc;
use serde::Deserialize;
use std::time::Duration;
use uuid::Uuid;

/// Enough for a long-running order; older mail stays in the mailbox.
const MAX_MAIL: i64 = 100;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct TimelineQuery {
    /// The record's number, e.g. SO-00000012: also mail naming it before it was tied to it.
    number: Option<String>,
}

pub(crate) async fn timeline(
    State(app): State<App>,
    Extension(scope): Extension<Scope>,
    Path((kind, id)): Path<(String, String)>,
    Query(query): Query<TimelineQuery>,
) -> Reply {
    let entity = Entity {
        kind,
        id: Uuid::try_parse(&id).map_err(|_| invalid("id must be a UUID"))?,
    };
    entity.validate().map_err(invalid)?;
    let mut keys = vec![entity.key()];
    if let Some(number) = query.number.as_deref() {
        let number = number.trim().to_ascii_uppercase();
        // Anything but one of our numbers for this kind (e.g. an order from before numbering)
        // adds nothing.
        if let [(kind, found)] = mail_match::numbers(&number).as_slice()
            && *found == number
            && *kind == entity.kind
        {
            keys.push(mail_match::number_key(kind, found));
        }
    }
    let mut filter = scoped(scope.tenant, scope.organization);
    filter.insert("reference_keys", doc! { "$in": keys });
    filter.insert("work.state", doc! { "$ne": "deleted" });
    let mail: Vec<MailRecord> = app
        .mail
        .messages
        .find(filter)
        .sort(doc! { "created_at": -1, "_id": -1 })
        .limit(MAX_MAIL)
        .max_time(Duration::from_secs(5))
        .await
        .map_err(db_error)?
        .try_collect()
        .await
        .map_err(db_error)?;
    let record = RecordRef::new(&entity.kind, entity.id, query.number.as_deref());
    let mut timeline = Timeline::new(record.clone());
    timeline.entries = mail
        .iter()
        .filter_map(|mail| entry(mail, &record))
        .collect();
    Ok(json(StatusCode::OK, &timeline.finish()))
}

/// One mail as an entry of the record's timeline; the entry's own record is the mail.
fn entry(mail: &MailRecord, about: &RecordRef) -> Option<Entry> {
    let id = Uuid::try_parse(&mail.id).ok()?;
    let record = RecordRef::new("mail", id, None);
    let inbound = mail.direction == INBOUND;
    let (fact, at, key, text, severity) = if inbound {
        (
            "received",
            rfc3339(mail.created_at),
            "mail.received",
            format!("Mail from {}: {}", mail.from, mail.subject),
            Severity::Info,
        )
    } else if mail.state == "failed" {
        (
            "failed",
            rfc3339(mail.updated_at),
            "mail.failed",
            format!(
                "Mail to {} could not be sent: {}",
                mail.to.join(", "),
                mail.subject
            ),
            Severity::Problem,
        )
    } else {
        (
            "sent",
            rfc3339(mail.sent_at.unwrap_or(mail.created_at)),
            "mail.sent",
            format!("Mail to {}: {}", mail.to.join(", "), mail.subject),
            Severity::Info,
        )
    };
    let mut entry = Entry::new(&record, fact, &at, Source::Mail, key, text)
        .param("from", &mail.from)
        .param("to", mail.to.join(", "))
        .param("subject", &mail.subject)
        .refer(about.clone())
        .severity(severity);
    if !inbound {
        entry = entry.by(mail.actor_id.as_deref(), None);
    }
    for (index, attachment) in mail.attachments.iter().enumerate() {
        if attachment.status.as_deref() == Some("skipped") {
            continue;
        }
        entry = entry.attach(Attachment {
            name: attachment.file_name.clone(),
            media_type: attachment.media_type.clone(),
            href: Some(format!("/v1/documents/mail/{id}/attachments/{index}")),
            document_id: attachment
                .document_id
                .as_deref()
                .and_then(|id| Uuid::try_parse(id).ok()),
        });
    }
    Some(entry)
}

#[cfg(test)]
mod tests {
    use super::*;
    use mongodb::bson::{self, DateTime};

    fn mail(direction: &str, state: &str) -> MailRecord {
        bson::from_document(doc! {
            "_id": Uuid::from_u128(1).to_string(),
            "tenant_id": Uuid::from_u128(2).to_string(),
            "organization_id": Uuid::from_u128(3).to_string(),
            "direction": direction, "message_id": "m1@example.test", "state": state,
            "from": "buyer@example.test", "to": ["sales@example.test"],
            "addresses": ["buyer@example.test", "sales@example.test"],
            "subject": "Order 4711",
            "attachments": [
                {"file_name": "order.pdf", "media_type": "application/pdf", "size_bytes": 10_i64,
                 "status": "accepted"},
                {"file_name": "tool.exe", "media_type": "application/octet-stream",
                 "size_bytes": 10_i64, "status": "skipped"},
            ],
            "storage_key": "k", "size_bytes": 10_i64, "sha256": "x", "attempts": 0,
            "created_at": DateTime::from_millis(0), "updated_at": DateTime::from_millis(0),
        })
        .unwrap()
    }

    #[test]
    fn received_mail_is_a_mail_entry_with_its_kept_attachments() {
        let order = RecordRef::new("sales-order", Uuid::from_u128(9), Some("SO-00000012"));
        let entry = entry(&mail(INBOUND, "received"), &order).unwrap();
        assert_eq!(entry.source, Source::Mail);
        assert_eq!(entry.title.key, "mail.received");
        assert_eq!(entry.refs, vec![order.clone()]);
        assert_eq!(
            entry.attachments.len(),
            1,
            "skipped attachments are not offered"
        );
        assert_eq!(
            entry.attachments[0].href.as_deref(),
            Some("/v1/documents/mail/00000000-0000-0000-0000-000000000001/attachments/0")
        );
        let failed = super::entry(&mail("outbound", "failed"), &order).unwrap();
        assert_eq!(failed.severity, Severity::Problem);
    }
}
