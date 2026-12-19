use super::{
    Advance, CODE, Count, DEADLINE, Evidence, Notification, Parameters, PersonalState, UNAVAILABLE,
    canonical_id,
};
use axum::http::StatusCode;
use erp4us_identity::Scope;
use futures_util::TryStreamExt;
use mongodb::{
    Collection, Database, IndexModel,
    bson::{self, DateTime, Document, doc},
    error::{Error, ErrorKind, WriteFailure},
    options::{CollectionOptions, IndexOptions, ReadConcern, WriteConcern},
};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, future::IntoFuture, time::Duration};
use tokio::time::timeout;
use uuid::Uuid;

const STATE: &str = "workspace_shortage_personal_v1";
pub(super) const COUNT_LIMIT: usize = 1_000;
pub(super) const RETENTION: Duration = Duration::from_secs(30 * 24 * 60 * 60);

#[derive(Clone)]
pub(super) struct Store {
    events: Collection<Fact>,
    personal: Collection<Document>,
    quarantine: Collection<Document>,
}

// The v1 row is both the projected alert and its immutable deduplication marker.
#[derive(Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub(super) struct Fact {
    pub tenant_id: String,
    pub organization_id: String,
    pub message_id: String,
    pub correlation_id: String,
    pub causation_id: Option<String>,
    pub occurred_at: String,
    pub expires_at: DateTime,
    pub order_id: String,
    pub line_id: String,
    pub plan_id: String,
    pub uncovered_materials: u32,
    pub body_sha256: String,
}

#[derive(Deserialize)]
struct Alert {
    fact: Fact,
    state: i32,
}

pub(super) struct Position {
    expires_at: DateTime,
    message_id: String,
}

impl Position {
    pub fn parse(cursor: &str) -> Result<Self, StatusCode> {
        let invalid = StatusCode::BAD_REQUEST;
        if cursor.len() > 64 {
            return Err(invalid);
        }
        let (millis, id) = cursor.split_once(':').ok_or(invalid)?;
        let timestamp: i64 = millis.parse().map_err(|_| invalid)?;
        if timestamp <= 0 || timestamp.to_string() != millis {
            return Err(invalid);
        }
        Ok(Self {
            expires_at: DateTime::from_millis(timestamp),
            message_id: canonical_id(id)?.to_string(),
        })
    }

    /// Whether `key` comes after this position (newest first).
    pub fn before(&self, key: &Key) -> bool {
        (key.expires_at, key.id.as_str()) < (self.expires_at.timestamp_millis(), &*self.message_id)
    }

    fn after(&self) -> Document {
        doc! { "$or": [
            { "expiresAt": { "$lt": self.expires_at } },
            { "expiresAt": self.expires_at, "messageId": { "$lt": &self.message_id } },
        ] }
    }

    fn encode(fact: &Fact) -> String {
        format!("{}:{}", fact.expires_at.timestamp_millis(), fact.message_id)
    }
}

/// The inbox order of an entry: when it leaves the inbox, then its id (both descending).
#[derive(PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct Key {
    expires_at: i64,
    id: String,
}

impl Key {
    pub fn new(expires_at: DateTime, id: Uuid) -> Self {
        Self {
            expires_at: expires_at.timestamp_millis(),
            id: id.to_string(),
        }
    }

    pub fn encode(&self) -> String {
        format!("{}:{}", self.expires_at, self.id)
    }

    pub fn id(&self) -> &str {
        &self.id
    }

    fn expires(&self) -> DateTime {
        DateTime::from_millis(self.expires_at)
    }
}

impl Alert {
    fn into_item(self) -> Result<Notification, StatusCode> {
        let Fact {
            message_id,
            occurred_at,
            correlation_id,
            order_id,
            line_id,
            plan_id,
            uncovered_materials,
            ..
        } = self.fact;
        Ok(Notification {
            id: message_id,
            code: CODE,
            category: "business-alert",
            severity: "warning",
            occurred_at,
            correlation_id,
            parameters: Parameters {
                uncovered_materials,
            },
            evidence: Evidence {
                kind: "frozen-material-shortages",
                path: format!(
                    "/v1/inventory/reservations/{order_id}/{line_id}/material-plan/{plan_id}/shortages"
                ),
                order_id,
                line_id,
                plan_id,
            },
            state: self.state.try_into()?,
        })
    }
}

pub(super) async fn db<T>(
    work: impl IntoFuture<Output = mongodb::error::Result<T>>,
) -> mongodb::error::Result<T> {
    timeout(DEADLINE, work.into_future())
        .await
        .map_err(|_| Error::custom("Workspace inbox store timeout"))?
}

fn unavailable(_: Error) -> StatusCode {
    tracing::warn!(event = "workspace_shortage_store_unavailable");
    UNAVAILABLE
}

fn duplicate(error: &Error) -> bool {
    matches!(
        error.kind.as_ref(),
        ErrorKind::Write(WriteFailure::WriteError(error)) if error.code == 11000
    )
}

fn scope_filter(scope: Scope) -> Document {
    doc! { "tenantId": scope.tenant.to_string(), "organizationId": scope.organization.to_string() }
}

fn active(scope: Scope) -> Document {
    let mut filter = scope_filter(scope);
    filter.insert("expiresAt", doc! { "$gt": DateTime::now() });
    filter
}

// Field order is significant for equality on composite Mongo _ids. Use this same
// shape in the personal update and the actor-restricted aggregate join.
fn personal_key(scope: Scope, message_id: &str, expires_at: impl Into<bson::Bson>) -> Document {
    let mut key = scope_filter(scope);
    key.insert("actorId", scope.actor.to_string());
    key.insert("messageId", message_id);
    key.insert("expiresAt", expires_at);
    key
}

impl Store {
    pub fn new(database: &Database) -> Self {
        let options = CollectionOptions::builder()
            .read_concern(ReadConcern::majority())
            .write_concern(WriteConcern::majority())
            .build();
        Self {
            events: database.collection_with_options("workspace_shortage_v1", options.clone()),
            personal: database.collection_with_options(STATE, options.clone()),
            quarantine: database
                .collection_with_options("workspace_shortage_quarantine_v1", options),
        }
    }

    pub async fn initialize(&self) -> mongodb::error::Result<()> {
        let ttl = IndexModel::builder()
            .keys(doc! { "expiresAt": 1 })
            .options(IndexOptions::builder().expire_after(Duration::ZERO).build())
            .build();
        let unique = |keys| {
            IndexModel::builder()
                .keys(keys)
                .options(IndexOptions::builder().unique(true).build())
                .build()
        };
        db(self.events.create_indexes([
            ttl.clone(),
            unique(doc! { "tenantId": 1, "organizationId": 1, "planId": 1 }),
            unique(doc! { "tenantId": 1, "organizationId": 1, "messageId": 1 }),
            IndexModel::builder()
                .keys(doc! { "tenantId": 1, "organizationId": 1, "expiresAt": -1, "messageId": -1 })
                .build(),
        ]))
        .await?;
        db(self.personal.create_index(ttl.clone())).await?;
        db(self.quarantine.create_index(ttl)).await?;
        Ok(())
    }

    /// Only the personal state, when the shortage projection is off.
    pub async fn initialize_personal(&self) -> mongodb::error::Result<()> {
        let ttl = IndexModel::builder()
            .keys(doc! { "expiresAt": 1 })
            .options(IndexOptions::builder().expire_after(Duration::ZERO).build())
            .build();
        db(self.personal.create_index(ttl)).await?;
        Ok(())
    }

    /// The caller's state of derived entries that is not unread, by id.
    pub async fn states(
        &self,
        scope: Scope,
        keys: impl Iterator<Item = &Key>,
    ) -> Result<BTreeMap<String, PersonalState>, StatusCode> {
        let ids: Vec<Document> = keys
            .map(|key| personal_key(scope, &key.id, key.expires()))
            .collect();
        if ids.is_empty() {
            return Ok(BTreeMap::new());
        }
        let rows: Vec<Document> = db(async {
            self.personal
                .find(doc! { "_id": { "$in": ids } })
                .max_time(DEADLINE)
                .await?
                .try_collect()
                .await
        })
        .await
        .map_err(unavailable)?;
        rows.into_iter()
            .map(|row| {
                let id = row
                    .get_document("_id")
                    .and_then(|key| key.get_str("messageId"))
                    .map_err(|_| UNAVAILABLE)?
                    .to_owned();
                let state =
                    PersonalState::try_from(row.get_i32("state").map_err(|_| UNAVAILABLE)?)?;
                Ok((id, state))
            })
            .filter(|row| !matches!(row, Ok((_, PersonalState::Unread))))
            .collect()
    }

    /// True for a new alert or the same immutable bytes; false for conflicting identity.
    pub async fn persist(&self, scope: Scope, fact: &Fact) -> mongodb::error::Result<bool> {
        match db(self.events.insert_one(fact)).await {
            Ok(_) => Ok(true),
            Err(error) if duplicate(&error) => {
                let mut filter = scope_filter(scope);
                filter.insert(
                    "$or",
                    bson::bson!([
                        { "planId": &fact.plan_id }, { "messageId": &fact.message_id },
                    ]),
                );
                // A concurrent insert might not yet be majority visible. Retry
                // rather than ACK or quarantine before its outcome is known.
                db(self.events.find_one(filter))
                    .await?
                    .map(|existing| existing == *fact)
                    .ok_or(error)
            }
            Err(error) => Err(error),
        }
    }

    pub async fn quarantine(
        &self,
        scope: Scope,
        sequence: u64,
        reason: &'static str,
    ) -> mongodb::error::Result<()> {
        let mut key = scope_filter(scope);
        key.insert("streamSequence", sequence.to_string());
        db(self.quarantine.update_one(
            doc! { "_id": key },
            doc! { "$setOnInsert": {
                "reason": reason, "expiresAt": DateTime::now().saturating_add_duration(RETENTION),
            } },
        ).upsert(true)).await?;
        Ok(())
    }

    fn query(scope: Scope, filter: Document, limit: u32) -> Vec<Document> {
        vec![
            doc! { "$match": filter },
            doc! { "$sort": { "expiresAt": -1, "messageId": -1 } },
            doc! { "$limit": limit },
            doc! { "$set": { "personalKey": personal_key(scope, "$messageId", "$expiresAt") } },
            doc! { "$lookup": {
                "from": STATE, "localField": "personalKey", "foreignField": "_id", "as": "personal",
            } },
            doc! { "$set": { "state": { "$ifNull": [{ "$first": "$personal.state" }, 0] } } },
            doc! { "$unset": ["personalKey", "personal"] },
        ]
    }

    async fn rows(&self, pipeline: Vec<Document>) -> Result<Vec<Document>, StatusCode> {
        db(async {
            self.events
                .aggregate(pipeline)
                .max_time(DEADLINE)
                .await?
                .try_collect()
                .await
        })
        .await
        .map_err(unavailable)
    }

    pub async fn page(
        &self,
        scope: Scope,
        limit: u32,
        position: Option<Position>,
    ) -> Result<(Vec<Notification>, Option<String>), StatusCode> {
        let mut alerts = self.alerts(scope, limit + 1, position.as_ref()).await?;
        let more = alerts.len() > limit as usize;
        alerts.truncate(limit as usize);
        let next = alerts
            .last()
            .filter(|_| more)
            .map(|row| Position::encode(&row.fact));
        let items = alerts
            .into_iter()
            .map(Alert::into_item)
            .collect::<Result<_, _>>()?;
        Ok((items, next))
    }

    /// Up to `limit + 1` shortages after `position`, with their order.
    pub async fn keyed_page(
        &self,
        scope: Scope,
        limit: u32,
        position: Option<&Position>,
    ) -> Result<Vec<(Key, Notification)>, StatusCode> {
        self.alerts(scope, limit + 1, position)
            .await?
            .into_iter()
            .map(|alert| {
                let key = Key {
                    expires_at: alert.fact.expires_at.timestamp_millis(),
                    id: alert.fact.message_id.clone(),
                };
                Ok((key, alert.into_item()?))
            })
            .collect()
    }

    async fn alerts(
        &self,
        scope: Scope,
        limit: u32,
        position: Option<&Position>,
    ) -> Result<Vec<Alert>, StatusCode> {
        let mut filter = active(scope);
        if let Some(position) = position {
            filter.extend(position.after());
        }
        let mut pipeline = Self::query(scope, filter, limit);
        pipeline.push(doc! { "$project": { "_id": 0, "fact": "$$ROOT", "state": 1 } });
        self.rows(pipeline)
            .await?
            .into_iter()
            .map(bson::from_document)
            .collect::<Result<_, _>>()
            .map_err(|_| UNAVAILABLE)
    }

    pub async fn count(&self, scope: Scope) -> Result<Count, StatusCode> {
        let mut pipeline = Self::query(scope, active(scope), COUNT_LIMIT as u32 + 1);
        pipeline.push(doc! { "$project": { "_id": 0, "state": 1 } });
        let rows = self.rows(pipeline).await?;
        let mut unread = 0;
        for row in rows.iter().take(COUNT_LIMIT) {
            if PersonalState::try_from(row.get_i32("state").map_err(|_| UNAVAILABLE)?)?
                == PersonalState::Unread
            {
                unread += 1;
            }
        }
        Ok(Count {
            total: rows.len().min(COUNT_LIMIT),
            unread,
            truncated: rows.len() > COUNT_LIMIT,
        })
    }

    pub async fn advance(&self, scope: Scope, id: Uuid, state: Advance) -> Result<(), StatusCode> {
        let mut filter = active(scope);
        filter.insert("messageId", id.to_string());
        let fact = db(self.events.find_one(filter))
            .await
            .map_err(unavailable)?
            .ok_or(StatusCode::NOT_FOUND)?;
        self.mark(scope, &fact.message_id, fact.expires_at, state)
            .await
    }

    /// Advances the caller's state of one entry; it is forgotten when the entry expires.
    pub async fn mark(
        &self,
        scope: Scope,
        message_id: &str,
        expires_at: DateTime,
        state: Advance,
    ) -> Result<(), StatusCode> {
        let key = doc! { "_id": personal_key(scope, message_id, expires_at) };
        let change = doc! {
            "$max": { "state": state as i32 },
            "$setOnInsert": { "expiresAt": expires_at },
        };
        match db(self
            .personal
            .update_one(key.clone(), change.clone())
            .upsert(true))
        .await
        {
            Err(error) if duplicate(&error) => {
                db(self.personal.update_one(key, change))
                    .await
                    .map_err(unavailable)?;
            }
            result => {
                result.map_err(unavailable)?;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_cursor_continues_after_its_entry_newest_first() {
        let id = |n| Uuid::from_u128(n);
        let at = DateTime::from_millis(1_000);
        let cursor = Position::parse(&Key::new(at, id(5)).encode()).unwrap();
        assert!(cursor.before(&Key::new(at, id(4))));
        assert!(cursor.before(&Key::new(DateTime::from_millis(999), id(9))));
        assert!(!cursor.before(&Key::new(at, id(5))));
        assert!(!cursor.before(&Key::new(DateTime::from_millis(1_001), id(1))));
    }
}
