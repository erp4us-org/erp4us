use crate::{
    Pieces, PurchaseLineKey, ReadError, Request, Response, Unit, id, pin, sku,
    values::{parse_pieces, timestamp, valid_timestamp},
};
use erp4us_owner_http::{ResponseMetadata, ResponseWithMetadata};
use serde::{Deserialize, Deserializer, de};
use std::num::NonZeroU32;
use uuid::Uuid;

pub const RECEIPT_SOURCE_MAX_BYTES: usize = 16 * 1024;

/// Non-commercial immutable issuance facts. The body does not carry scope.
/// Only a response from the trusted owner with the same verified caller and
/// scope is usable. This source is never proof a receipt is authorized.
#[derive(Clone, Debug)]
pub struct PurchaseReceiptSource {
    plan_id: Uuid,
    lines: Vec<PurchaseReceiptSourceLine>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PurchaseReceiptSourceLine {
    #[serde(deserialize_with = "id")]
    pub purchase_order_id: Uuid,
    #[serde(deserialize_with = "id")]
    pub purchase_line_id: Uuid,
    pub sku: String,
    #[serde(deserialize_with = "Option::deserialize")]
    pub revision: Option<String>,
    pub unit: Unit,
    pub ordered_pieces: Pieces,
}

impl PurchaseReceiptSourceLine {
    pub fn key(&self) -> PurchaseLineKey {
        PurchaseLineKey {
            purchase_order_id: self.purchase_order_id,
            purchase_line_id: self.purchase_line_id,
        }
    }
}

impl PurchaseReceiptSource {
    /// Requires `procurement.purchase-order.receipt-source.read` and the
    /// owner's separation-of-duties check. Adapters cap the body at 16 KiB.
    pub fn request(plan_id: Uuid) -> Result<Request, ReadError> {
        Ok(Request {
            method: crate::Method::Get,
            path: format!("{}/receipt-source", purchase_path(plan_id)?),
            query: None,
            body: None,
        })
    }

    /// Validate the complete source after a single authenticated exchange.
    /// Body-only legacy entry point; the caller checks the HTTP headers.
    pub fn decode(plan_id: Uuid, response: &Response) -> Result<Self, ReadError> {
        Self::decode_reply(plan_id, response, None)
    }

    /// Check the successful response's exact JSON media type and no-store
    /// metadata. Missing, wrong, combined and repeated values fail closed.
    pub fn decode_with_metadata(
        plan_id: Uuid,
        reply: &ResponseWithMetadata,
    ) -> Result<Self, ReadError> {
        Self::decode_reply(plan_id, &reply.response, Some(&reply.metadata))
    }

    fn decode_reply(
        plan_id: Uuid,
        response: &Response,
        metadata: Option<&ResponseMetadata>,
    ) -> Result<Self, ReadError> {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct WireSource {
            #[serde(deserialize_with = "id")]
            plan_id: Uuid,
            lines: Vec<PurchaseReceiptSourceLine>,
        }
        if plan_id.is_nil() {
            return Err(ReadError::InvalidInput);
        }
        if response.status == 200
            && let Some(metadata) = metadata
        {
            metadata
                .require_json()
                .and_then(|()| metadata.require_no_store())
                .map_err(ReadError::ResponseMetadata)?;
        }
        let source: WireSource = crate::client::decode(response, RECEIPT_SOURCE_MAX_BYTES)?;
        if source.plan_id != plan_id
            || !(1..=32).contains(&source.lines.len())
            || source
                .lines
                .windows(2)
                .any(|lines| lines[0].key() >= lines[1].key())
            || source.lines.iter().any(|line| {
                !sku(&line.sku)
                    || line
                        .revision
                        .as_deref()
                        .is_some_and(|revision| !pin(revision))
            })
        {
            return Err(ReadError::InvalidResponse);
        }
        Ok(Self {
            plan_id,
            lines: source.lines,
        })
    }

    pub fn plan_id(&self) -> Uuid {
        self.plan_id
    }

    pub fn lines(&self) -> &[PurchaseReceiptSourceLine] {
        &self.lines
    }

    /// Match both UUIDs; never identify a purchase line by SKU or PO number.
    pub fn line(&self, key: PurchaseLineKey) -> Option<&PurchaseReceiptSourceLine> {
        self.lines.iter().find(|line| line.key() == key)
    }
}

pub(crate) fn purchase_path(plan_id: Uuid) -> Result<String, ReadError> {
    if plan_id.is_nil() {
        return Err(ReadError::InvalidInput);
    }
    Ok(format!(
        "/v1/procurement/proposals/by-plan/{plan_id}/purchase-orders"
    ))
}

pub(crate) fn line_path(plan_id: Uuid, key: PurchaseLineKey) -> Result<String, ReadError> {
    if key.purchase_order_id.is_nil() || key.purchase_line_id.is_nil() {
        return Err(ReadError::InvalidInput);
    }
    Ok(format!(
        "{}/{}/lines/{}",
        purchase_path(plan_id)?,
        key.purchase_order_id,
        key.purchase_line_id
    ))
}

/// One line's eventually consistent observation in the commercial directory.
#[derive(Clone, Debug, Deserialize)]
pub struct ReceiptObservation {
    #[serde(deserialize_with = "id")]
    pub purchase_line_id: Uuid,
    #[serde(flatten)]
    pub evidence: ReceiptEvidence,
}

#[derive(Clone, Debug)]
pub enum ReceiptEvidence {
    Unknown,
    Observed(ReceiptProgress),
}

#[derive(Clone, Debug)]
pub struct ReceiptProgress {
    pub received_pieces: Pieces,
    pub through_receipt_sequence: NonZeroU32,
    /// Time when Procurement advanced the prefix; it is not a freshness proof.
    pub projected_at: String,
}

impl ReceiptEvidence {
    pub(crate) fn valid_for(&self, ordered: Pieces) -> bool {
        match self {
            Self::Unknown => true,
            Self::Observed(progress) => progress.received_pieces.get() <= ordered.get(),
        }
    }
}

impl<'de> Deserialize<'de> for ReceiptEvidence {
    fn deserialize<D: Deserializer<'de>>(input: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(rename_all = "snake_case")]
        enum State {
            Unknown,
            Observed,
        }
        #[derive(Deserialize)]
        struct Wire {
            state: State,
            #[serde(deserialize_with = "Option::deserialize")]
            received_pieces: Option<Pieces>,
            #[serde(deserialize_with = "Option::deserialize")]
            through_receipt_sequence: Option<NonZeroU32>,
            #[serde(deserialize_with = "Option::deserialize")]
            projected_at: Option<String>,
        }
        let wire = Wire::deserialize(input)?;
        match (
            wire.state,
            wire.received_pieces,
            wire.through_receipt_sequence,
            wire.projected_at,
        ) {
            (State::Unknown, None, None, None) => Ok(Self::Unknown),
            (
                State::Observed,
                Some(received_pieces),
                Some(through_receipt_sequence),
                Some(projected_at),
            ) if through_receipt_sequence.get() <= 1_000_000 && valid_timestamp(&projected_at) => {
                Ok(Self::Observed(ReceiptProgress {
                    received_pieces,
                    through_receipt_sequence,
                    projected_at,
                }))
            }
            _ => Err(de::Error::custom("inconsistent receipt evidence")),
        }
    }
}

/// The separate Preview receipt-status read for one visible issued line.
#[derive(Clone, Debug, Deserialize)]
pub struct PurchaseReceiptStatus {
    #[serde(flatten)]
    pub key: PurchaseLineKey,
    pub unit: Unit,
    pub ordered_pieces: Pieces,
    #[serde(flatten)]
    pub evidence: ReceiptEvidence,
    /// As of the observed sequence only. Unknown is never zero.
    #[serde(deserialize_with = "open_pieces")]
    pub open_pieces: Option<u32>,
}

fn open_pieces<'de, D: Deserializer<'de>>(input: D) -> Result<Option<u32>, D::Error> {
    Option::<String>::deserialize(input)?
        .map(|text| parse_pieces(&text).ok_or_else(|| de::Error::custom("invalid open pieces")))
        .transpose()
}

impl PurchaseReceiptStatus {
    pub(crate) fn valid(&self, key: PurchaseLineKey) -> bool {
        self.key == key
            && match &self.evidence {
                ReceiptEvidence::Unknown => self.open_pieces.is_none(),
                ReceiptEvidence::Observed(progress) => self
                    .ordered_pieces
                    .get()
                    .checked_sub(progress.received_pieces.get())
                    .is_some_and(|open| self.open_pieces == Some(open)),
            }
    }
}

#[derive(Clone, Debug, Deserialize)]
pub struct ExpectedPurchaseSupply {
    #[serde(deserialize_with = "id")]
    pub plan_id: Uuid,
    #[serde(deserialize_with = "id")]
    pub batch_id: Uuid,
    pub sku: String,
    #[serde(deserialize_with = "timestamp")]
    pub issued_at: String,
    #[serde(deserialize_with = "timestamp")]
    pub observed_at: String,
    pub lines: Vec<ExpectedSupplyLine>,
    #[serde(rename = "balance_status")]
    _balance_status: Unavailable,
    #[serde(rename = "outstanding_pieces")]
    _outstanding_pieces: (),
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Unavailable {
    Unavailable,
}

impl ExpectedPurchaseSupply {
    pub(crate) fn valid(&self, plan_id: Uuid, sku: &str) -> bool {
        self.plan_id == plan_id
            && self.sku == sku
            && self.lines.len() <= 32
            && self
                .lines
                .windows(2)
                .all(|lines| lines[0].key < lines[1].key)
            && self
                .lines
                .iter()
                .all(|line| line.sku == sku && line.revision.as_deref().is_none_or(pin))
    }
}

#[derive(Clone, Debug, Deserialize)]
pub struct ExpectedSupplyLine {
    #[serde(flatten)]
    pub key: PurchaseLineKey,
    pub sku: String,
    #[serde(deserialize_with = "Option::deserialize")]
    pub revision: Option<String>,
    pub unit: Unit,
    pub ordered_pieces: Pieces,
    pub delivery: Delivery,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "snake_case", tag = "status", deny_unknown_fields)]
pub enum Delivery {
    Unknown,
    Confirmed {
        #[serde(deserialize_with = "business_date")]
        confirmed_delivery_date: String,
        confirmation_revision: NonZeroU32,
        #[serde(deserialize_with = "timestamp")]
        recorded_at: String,
    },
}

fn business_date<'de, D: Deserializer<'de>>(input: D) -> Result<String, D::Error> {
    let date = String::deserialize(input)?;
    if date.len() != 10 || !valid_timestamp(&format!("{date}T00:00:00Z")) {
        return Err(de::Error::custom("expected a YYYY-MM-DD date"));
    }
    Ok(date)
}
