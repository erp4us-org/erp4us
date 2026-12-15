use crate::{
    Pieces, ShipmentTerms, Unit, check_id,
    order::{timestamp, validate_product},
};
use serde::{Deserialize, Deserializer, Serialize, de::Error as _};
use std::num::NonZeroU32;
use uuid::Uuid;

/// Submit exactly the reviewed revision and full whole-EA line quantity.
/// For deliberate replay retain the original order and line IDs, this body,
/// scope and verified actor.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct RequestDispatch {
    #[serde(deserialize_with = "dispatch_id")]
    pub command_id: Uuid,
    pub expected_revision: NonZeroU32,
    pub pieces: Pieces,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum DispatchRequestOutcome {
    /// Sales saved the request and its pending Inventory command (`202`).
    Accepted(DispatchSnapshot),
    /// An exact replay returned the dispatch's current state (`200`).
    Replayed(Dispatch),
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Dispatch {
    pub snapshot: DispatchSnapshot,
    pub state: DispatchState,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DispatchSnapshot {
    pub dispatch_id: Uuid,
    pub order_id: Uuid,
    pub line_id: Uuid,
    pub order_revision: NonZeroU32,
    pub terms: ShipmentTerms,
    pub sku: String,
    pub product_revision: String,
    pub unit: Unit,
    pub pieces: Pieces,
    pub requested_at: String,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum DispatchState {
    /// No matching stock posting has been accepted by Sales.
    Pending,
    /// Sales reports `shipped`: Inventory posted the stock issue. This is
    /// not evidence of delivery, carrier handoff or customer acceptance.
    Shipped { posting_id: Uuid, posted_at: String },
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum DispatchConflict {
    OrderChanged,
    DispatchIneligible,
    ShipCompleteRequired,
    DispatchConflict,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ConflictBody {
    pub code: DispatchConflict,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum State {
    Pending,
    Shipped,
}

/// The proposed v1 schema closes both variants. Check all fields together so
/// a pending reply cannot carry posting evidence, even as explicit nulls.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct DispatchBody {
    #[serde(deserialize_with = "dispatch_id")]
    dispatch_id: Uuid,
    #[serde(deserialize_with = "dispatch_id")]
    order_id: Uuid,
    #[serde(deserialize_with = "dispatch_id")]
    line_id: Uuid,
    order_revision: NonZeroU32,
    terms: ShipmentTerms,
    sku: String,
    product_revision: String,
    unit: Unit,
    pieces: Pieces,
    #[serde(deserialize_with = "timestamp")]
    requested_at: String,
    state: State,
    #[serde(default, deserialize_with = "present_id")]
    posting_id: Option<Uuid>,
    #[serde(default, deserialize_with = "present_timestamp")]
    posted_at: Option<String>,
}

impl DispatchBody {
    pub(crate) fn for_line(self, order_id: Uuid, line_id: Uuid) -> Option<Dispatch> {
        if self.order_id != order_id
            || self.line_id != line_id
            || self.terms != ShipmentTerms::ShipComplete
            || self.unit != Unit::Each
            || validate_product(&self.sku, &self.product_revision).is_err()
        {
            return None;
        }
        let state = match (self.state, self.posting_id, self.posted_at) {
            (State::Pending, None, None) => DispatchState::Pending,
            (State::Shipped, Some(posting_id), Some(posted_at)) => DispatchState::Shipped {
                posting_id,
                posted_at,
            },
            _ => return None,
        };
        Some(Dispatch {
            snapshot: DispatchSnapshot {
                dispatch_id: self.dispatch_id,
                order_id,
                line_id,
                order_revision: self.order_revision,
                terms: self.terms,
                sku: self.sku,
                product_revision: self.product_revision,
                unit: self.unit,
                pieces: self.pieces,
                requested_at: self.requested_at,
            },
            state,
        })
    }
}

fn dispatch_id<'de, D: Deserializer<'de>>(d: D) -> Result<Uuid, D::Error> {
    let raw = String::deserialize(d)?;
    let id = Uuid::try_parse(&raw).map_err(D::Error::custom)?;
    if check_id(id).is_ok() && id.to_string() == raw {
        return Ok(id);
    }
    Err(D::Error::custom("invalid Sales dispatch identifier"))
}

fn present_id<'de, D: Deserializer<'de>>(d: D) -> Result<Option<Uuid>, D::Error> {
    dispatch_id(d).map(Some)
}

fn present_timestamp<'de, D: Deserializer<'de>>(d: D) -> Result<Option<String>, D::Error> {
    let value = timestamp(d)?;
    Ok(Some(value))
}
