//! Client for issued purchase evidence and explicit supplier confirmation.

mod client;
mod confirmation;
mod directory;
mod issued;
mod receipt;
mod values;

pub use client::{AsyncClient, Client, Error, OwnerError, PURCHASE_READ_MAX_BYTES, ReadError};
pub use confirmation::{
    CONFIRMATION_MAX_REPLY_BYTES, ConfirmationCommand, ConfirmationFields, ConfirmationLine,
    ConfirmationOutcome, ConfirmationPreview, ConfirmationReceipt, ConfirmationResolution,
    ConfirmationReview, ConfirmationState, DeliveryDate, Field, FieldStatus, MailSource,
    RequestedDelivery,
};
pub use directory::{DirectoryBrowse, DirectoryEntry, DirectoryOptions, DirectoryPage};
pub use erp4us_owner_http::{
    AsyncScopedTransport, Method, Request, Response, Scope, ScopedTransport,
};
pub use issued::{IssuedPurchaseBatch, IssuedPurchaseLine, IssuedPurchaseOrder, SupplierSnapshot};
pub use receipt::{
    Delivery, ExpectedPurchaseSupply, ExpectedSupplyLine, PurchaseReceiptSource,
    PurchaseReceiptSourceLine, PurchaseReceiptStatus, RECEIPT_SOURCE_MAX_BYTES, ReceiptEvidence,
    ReceiptObservation, ReceiptProgress,
};
pub use values::{
    Currency, EurAmount, IssuedState, Pieces, PurchaseLineKey, PurchaseOrderNumber, Unit,
};

use serde::{Deserialize, Deserializer, de};
use uuid::Uuid;

fn id<'de, D: Deserializer<'de>>(input: D) -> Result<Uuid, D::Error> {
    let text = String::deserialize(input)?;
    Uuid::try_parse(&text)
        .ok()
        .filter(|id| {
            !id.is_nil()
                && id.hyphenated().encode_lower(&mut Uuid::encode_buffer()) == text.as_str()
        })
        .ok_or_else(|| de::Error::custom("expected a nonzero canonical UUID"))
}

fn code(value: &str, max: usize) -> bool {
    (1..=max).contains(&value.len())
        && value
            .bytes()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'-')
}

fn sku(value: &str) -> bool {
    code(value, 64)
}

fn pin(value: &str) -> bool {
    (1..=32).contains(&value.len())
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
}
