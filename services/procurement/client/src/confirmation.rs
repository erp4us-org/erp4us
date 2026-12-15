use crate::{
    Method, Pieces, PurchaseLineKey, ReadError, Request, SupplierSnapshot, Unit, code, id, pin,
    receipt::line_path, sku, values::timestamp,
};
use serde::{Deserialize, Deserializer, Serialize};
use std::{
    fmt,
    num::{NonZeroU32, NonZeroU64},
};
use time::{Date, format_description::well_known::Iso8601};
use uuid::Uuid;

/// Collection limit for confirmation preview and command responses.
pub const CONFIRMATION_MAX_REPLY_BYTES: usize = 32 * 1024;
const MAX_BODY_BYTES: usize = 8192;
const MAX_TEXT_BYTES: usize = 4096;
const MAX_LINES: usize = 32;

/// A Gregorian calendar date with no time or timezone.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Deserialize)]
#[serde(try_from = "String")]
pub struct DeliveryDate(Date);

impl DeliveryDate {
    pub fn as_date(self) -> Date {
        self.0
    }
}

impl TryFrom<String> for DeliveryDate {
    type Error = ReadError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        value.parse()
    }
}

impl std::str::FromStr for DeliveryDate {
    type Err = ReadError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        let bytes = value.as_bytes();
        if bytes.len() != 10
            || bytes[4] != b'-'
            || bytes[7] != b'-'
            || !bytes[..4]
                .iter()
                .chain(&bytes[5..7])
                .chain(&bytes[8..])
                .all(u8::is_ascii_digit)
        {
            return Err(ReadError::InvalidInput);
        }
        Date::parse(value, &Iso8601::DATE)
            .ok()
            .filter(|date| date.year() > 0)
            .map(Self)
            .ok_or(ReadError::InvalidInput)
    }
}

impl fmt::Display for DeliveryDate {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            out,
            "{:04}-{:02}-{:02}",
            self.0.year(),
            u8::from(self.0.month()),
            self.0.day()
        )
    }
}

impl Serialize for DeliveryDate {
    fn serialize<S: serde::Serializer>(&self, output: S) -> Result<S::Ok, S::Error> {
        output.collect_str(self)
    }
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConfirmationPreview {
    pub review: ConfirmationReview,
    #[serde(deserialize_with = "Option::deserialize")]
    pub current_confirmation: Option<ConfirmationState>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConfirmationReview {
    #[serde(deserialize_with = "id")]
    pub plan_id: Uuid,
    pub extracted: ConfirmationFields,
    pub resolution: ConfirmationResolution,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConfirmationFields {
    pub supplier_code: Field<String>,
    #[serde(deserialize_with = "id_field")]
    pub purchase_order_id: Field<Uuid>,
    #[serde(deserialize_with = "id_field")]
    pub purchase_line_id: Field<Uuid>,
    pub proposed_pieces: Field<Pieces>,
    pub proposed_delivery_date: Field<DeliveryDate>,
    pub unrecognized_lines: Vec<u8>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields, bound(deserialize = "T: Deserialize<'de>"))]
pub struct Field<T> {
    pub status: FieldStatus,
    #[serde(deserialize_with = "Option::deserialize")]
    pub value: Option<T>,
    pub source_lines: Vec<u8>,
}

fn id_field<'de, D: Deserializer<'de>>(input: D) -> Result<Field<Uuid>, D::Error> {
    #[derive(Deserialize)]
    struct CanonicalId(#[serde(deserialize_with = "id")] Uuid);
    let field: Field<CanonicalId> = Field::deserialize(input)?;
    Ok(Field {
        status: field.status,
        value: field.value.map(|id| id.0),
        source_lines: field.source_lines,
    })
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum FieldStatus {
    Missing,
    Invalid,
    Ambiguous,
    Extracted,
}

impl<T> Field<T> {
    fn valid(&self) -> bool {
        let lines = self.source_lines.len();
        match self.status {
            FieldStatus::Missing => lines == 0 && self.value.is_none(),
            FieldStatus::Invalid => lines == 1 && self.value.is_none(),
            FieldStatus::Ambiguous => lines >= 2 && self.value.is_none(),
            FieldStatus::Extracted => lines == 1 && self.value.is_some(),
        }
    }
}

#[derive(Clone, Debug, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case", deny_unknown_fields)]
pub enum ConfirmationResolution {
    IncompleteReferences {},
    NoMatch {},
    Matched {
        line: ConfirmationLine,
        #[serde(deserialize_with = "Option::deserialize")]
        quantity_differs: Option<bool>,
    },
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConfirmationLine {
    #[serde(deserialize_with = "id")]
    pub purchase_order_id: Uuid,
    #[serde(deserialize_with = "id")]
    pub purchase_line_id: Uuid,
    pub supplier: SupplierSnapshot,
    pub sku: String,
    #[serde(deserialize_with = "Option::deserialize")]
    pub revision: Option<String>,
    pub unit: Unit,
    pub ordered_pieces: Pieces,
}

impl ConfirmationLine {
    pub fn key(&self) -> PurchaseLineKey {
        PurchaseLineKey {
            purchase_order_id: self.purchase_order_id,
            purchase_line_id: self.purchase_line_id,
        }
    }

    fn valid(&self) -> bool {
        self.supplier.valid() && sku(&self.sku) && self.revision.as_deref().is_none_or(pin)
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct ConfirmationState {
    pub revision: i32,
    #[serde(deserialize_with = "Option::deserialize")]
    pub requested_delivery: Option<RequestedDelivery>,
    #[serde(deserialize_with = "Option::deserialize")]
    pub confirmed_delivery_date: Option<DeliveryDate>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct RequestedDelivery {
    pub date: DeliveryDate,
    #[serde(deserialize_with = "id")]
    pub actor_id: Uuid,
    pub terms_revision: i32,
}

impl ConfirmationState {
    fn valid(&self) -> bool {
        self.revision >= 0
            && (self.revision > 0) == self.confirmed_delivery_date.is_some()
            && self
                .requested_delivery
                .as_ref()
                .is_none_or(|request| request.terms_revision > 0)
    }
}

impl ConfirmationPreview {
    pub(crate) fn request(plan_id: Uuid, order_id: Uuid, text: &str) -> Result<Request, ReadError> {
        if plan_id.is_nil() || order_id.is_nil() || !valid_text(text) {
            return Err(ReadError::InvalidInput);
        }
        #[derive(Serialize)]
        struct Paste<'a> {
            text: &'a str,
        }
        post(
            format!(
                "/v2/procurement/proposals/by-plan/{plan_id}/purchase-orders/confirmation-preview"
            ),
            &Paste { text },
        )
    }

    pub(crate) fn check(&self, plan_id: Uuid, order_id: Uuid, text: &str) -> Result<(), ReadError> {
        let fields = &self.review.extracted;
        if self.review.plan_id != plan_id || !fields.valid(text.lines().count()) {
            return Err(ReadError::InvalidResponse);
        }
        let references = (
            fields.supplier_code.value.as_deref(),
            fields.purchase_order_id.value,
            fields.purchase_line_id.value,
        );
        match (
            &self.review.resolution,
            &self.current_confirmation,
            references,
        ) {
            (ConfirmationResolution::NoMatch {}, None, (Some(_), Some(_), Some(_))) => Ok(()),
            (ConfirmationResolution::IncompleteReferences {}, None, refs)
                if !matches!(refs, (Some(_), Some(_), Some(_))) =>
            {
                Ok(())
            }
            (
                ConfirmationResolution::Matched {
                    line,
                    quantity_differs,
                },
                Some(state),
                (Some(supplier), Some(order), Some(key)),
            ) if (supplier, order, key)
                == (
                    line.supplier.code.as_str(),
                    line.purchase_order_id,
                    line.purchase_line_id,
                )
                && line.valid()
                && *quantity_differs
                    == fields
                        .proposed_pieces
                        .value
                        .map(|pieces| pieces != line.ordered_pieces)
                && state.valid() =>
            {
                if order != order_id {
                    return Err(ReadError::TargetMismatch);
                }
                Ok(())
            }
            _ => Err(ReadError::InvalidResponse),
        }
    }
}

impl ConfirmationFields {
    fn valid(&self, line_count: usize) -> bool {
        if !(self.supplier_code.valid()
            && self.purchase_order_id.valid()
            && self.purchase_line_id.valid()
            && self.proposed_pieces.valid()
            && self.proposed_delivery_date.valid()
            && self
                .supplier_code
                .value
                .as_deref()
                .is_none_or(|supplier| code(supplier, 32)))
        {
            return false;
        }
        let mut seen = [false; MAX_LINES];
        [
            &self.supplier_code.source_lines,
            &self.purchase_order_id.source_lines,
            &self.purchase_line_id.source_lines,
            &self.proposed_pieces.source_lines,
            &self.proposed_delivery_date.source_lines,
            &self.unrecognized_lines,
        ]
        .into_iter()
        .all(|lines| {
            lines.is_sorted()
                && lines.iter().all(|&line| {
                    let line = usize::from(line);
                    (1..=line_count).contains(&line)
                        && !std::mem::replace(&mut seen[line - 1], true)
                })
        })
    }
}

/// Provenance copied from the Documents evidence for the selected order.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct MailSource {
    #[serde(deserialize_with = "id")]
    pub document_id: Uuid,
    pub version: NonZeroU64,
    pub sha256: String,
    pub mime_part: NonZeroU32,
}

impl MailSource {
    fn valid(&self) -> bool {
        !self.document_id.is_nil()
            && self.version.get() <= i64::MAX as u64
            && self.sha256.len() == 64
            && self
                .sha256
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    }
}

/// Supply the values and excerpt the buyer explicitly confirmed. The owner
/// checks the excerpt's meaning, the issued line, and the expected revision.
#[derive(Clone, Serialize)]
pub struct ConfirmationCommand {
    pub command_id: Uuid,
    pub expected_revision: i32,
    pub supplier_id: Uuid,
    pub supplier_code: String,
    pub confirmed_pieces: Pieces,
    pub confirmed_delivery_date: DeliveryDate,
    /// For mail-backed confirmation use the exact Documents text, including
    /// its original line endings. Omit provenance when editing the excerpt.
    pub source_excerpt: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mail_source: Option<MailSource>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct ConfirmationReceipt {
    #[serde(deserialize_with = "id")]
    pub command_id: Uuid,
    pub revision: i32,
    #[serde(deserialize_with = "Option::deserialize")]
    pub previous_confirmed_delivery_date: Option<DeliveryDate>,
    pub confirmed_delivery_date: DeliveryDate,
    #[serde(deserialize_with = "timestamp")]
    pub recorded_at: String,
    #[serde(default, deserialize_with = "present_source")]
    pub mail_source: Option<MailSource>,
}

fn present_source<'de, D: Deserializer<'de>>(input: D) -> Result<Option<MailSource>, D::Error> {
    MailSource::deserialize(input).map(Some)
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ConfirmationOutcome {
    Created(ConfirmationReceipt),
    Replayed(ConfirmationReceipt),
}

impl ConfirmationCommand {
    pub(crate) fn request(
        &self,
        plan_id: Uuid,
        line: PurchaseLineKey,
    ) -> Result<Request, ReadError> {
        if self.command_id.is_nil()
            || self.supplier_id.is_nil()
            || self.expected_revision < 0
            || !code(&self.supplier_code, 32)
            || !valid_text(&self.source_excerpt)
            || self
                .mail_source
                .as_ref()
                .is_some_and(|source| !source.valid())
        {
            return Err(ReadError::InvalidInput);
        }
        post(
            format!("{}/supplier-confirmation", line_path(plan_id, line)?),
            self,
        )
    }

    pub(crate) fn outcome(
        &self,
        status: u16,
        receipt: ConfirmationReceipt,
    ) -> Result<ConfirmationOutcome, ReadError> {
        if receipt.command_id != self.command_id
            || Some(receipt.revision) != self.expected_revision.checked_add(1)
            || receipt.confirmed_delivery_date != self.confirmed_delivery_date
            || receipt.mail_source != self.mail_source
            || receipt.previous_confirmed_delivery_date.is_some() != (self.expected_revision > 0)
        {
            return Err(ReadError::InvalidResponse);
        }
        Ok(if status == 201 {
            ConfirmationOutcome::Created(receipt)
        } else {
            ConfirmationOutcome::Replayed(receipt)
        })
    }
}

fn post(path: String, payload: &impl Serialize) -> Result<Request, ReadError> {
    let request =
        Request::encode(Method::Post, path, Some(payload)).map_err(|_| ReadError::InvalidInput)?;
    if request
        .body
        .as_ref()
        .is_none_or(|body| body.to_string().len() > MAX_BODY_BYTES)
    {
        return Err(ReadError::InvalidInput);
    }
    Ok(request)
}

fn valid_text(text: &str) -> bool {
    text.len() <= MAX_TEXT_BYTES
        && !text.trim_ascii().is_empty()
        && text.lines().count() <= MAX_LINES
        && text
            .lines()
            .all(|line| !line.chars().any(|ch| ch != '\t' && ch.is_control()))
}
