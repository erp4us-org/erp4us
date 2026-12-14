use super::{
    Allocation, Binding, Command, Intent, LineState, Organization, OriginalBuyRow, PlanRow,
    PlanRowKey, PurchaseLine, ReceiptEffect, Reject, SalesLine, Saved, Selection, StockKey,
    check_replay,
};
use crate::values::count_unit;
use crate::{
    line_key,
    netting::{Item, MAX_PIECES, positive},
    preview::{Warehouse, scoped},
    receipt::{Bin, add, subtract},
    warehouse::purchase_receipt::BinStock,
};
use mongodb::bson::{self, Bson, Document, doc};
use uuid::Uuid;

pub(super) const SCHEMA: i32 = 1;

pub(super) fn sales_key(sales: SalesLine) -> Document {
    line_key(
        &scoped(sales.scope.tenant, sales.scope.organization),
        sales.order,
        sales.line,
    )
}

pub(super) fn stock_key(stock: &StockKey) -> Document {
    Warehouse {
        tenant: stock.scope.tenant,
        organization: stock.scope.organization,
        id: stock.warehouse,
    }
    .stock_key(&stock.item.sku, stock.item.revision.as_deref())
}

fn plan_key(scope: Organization, plan: Uuid) -> Document {
    let mut key = scoped(scope.tenant, scope.organization);
    key.insert("planId", plan.to_string());
    key
}

pub(super) fn row_key(row: &PlanRowKey) -> Document {
    let mut key = plan_key(row.sales.scope, row.plan);
    key.extend(doc! {"sku": &row.stock.item.sku, "revision": &row.stock.item.revision});
    key
}

pub(super) fn purchase_key(scope: Organization, plan: Uuid, purchase: PurchaseLine) -> Document {
    let mut key = plan_key(scope, plan);
    key.extend(doc! {
        "purchaseOrderId": purchase.order.to_string(), "purchaseLineId": purchase.line.to_string(),
    });
    key
}

pub(super) fn receipt_key(command: Command) -> Document {
    let (scope, id) = command.replay_key();
    receipt_ref(scope, id)
}

pub(super) fn receipt_ref(scope: Organization, id: Uuid) -> Document {
    let mut key = scoped(scope.tenant, scope.organization);
    key.insert("receiptId", id.to_string());
    key
}

pub(super) fn selection_key(selection: Selection) -> Document {
    let mut key = sales_key(selection.sales);
    key.extend(doc! {
        "actorId": selection.actor.to_string(),
        "purchaseOrderId": selection.purchase.order.to_string(),
        "purchaseLineId": selection.purchase.line.to_string(),
    });
    key
}

pub(super) fn head(selection: Selection, receipt_id: Uuid) -> Document {
    doc! {"_id": selection_key(selection), "schemaVersion": SCHEMA, "receiptId": receipt_id.to_string()}
}

pub(super) fn read_head(selection: Selection, document: &Document) -> Result<Uuid, Reject> {
    version(document)?;
    if document.get_document("_id") != Ok(&selection_key(selection)) {
        return Err(Reject::InvalidState);
    }
    id(document, "receiptId")
}

fn intent_binding(intent: &Intent, state: &str) -> Document {
    let mut destination = stock_key(&intent.destination);
    if let Some(bin) = intent.command.bin {
        destination.insert("locationId", bin.location_id.to_string());
    }
    doc! {
        "selectionKey": selection_key(intent.command.selection()),
        "acknowledgedReceiptId": intent.acknowledged.map(|id| id.to_string()),
        "planId": intent.plan.to_string(),
        "destination": destination,
        "state": state,
    }
}

pub(super) fn prepared(intent: &Intent) -> Document {
    let mut document = doc! {
        "_id": receipt_key(intent.command), "schemaVersion": SCHEMA,
        "actorId": intent.command.actor.to_string(), "pieces": intent.command.pieces,
    };
    document.extend(intent_binding(intent, "prepared"));
    document
}

pub(super) fn mark_confirmed(intent: &Intent, document: &mut Document) {
    document.extend(intent_binding(intent, "confirmed"));
}

pub(super) fn read_intent(
    scope: Organization,
    actor: Uuid,
    receipt_id: Uuid,
    document: &Document,
) -> Result<Intent, Reject> {
    version(document)?;
    if document.get_document("_id") != Ok(&receipt_ref(scope, receipt_id))
        || id(document, "actorId")? != actor
    {
        return Err(Reject::InvalidState);
    }
    let key = field(document.get_document("selectionKey"))?;
    let stock = field(document.get_document("destination"))?;
    let warehouse_id = id(stock, "warehouseId")?;
    let bin = stock
        .contains_key("locationId")
        .then(|| {
            id(stock, "locationId").map(|location_id| Bin {
                warehouse_id,
                location_id,
            })
        })
        .transpose()?;
    let command = Command {
        sales: SalesLine {
            scope,
            order: id(key, "orderId")?,
            line: id(key, "lineId")?,
        },
        purchase: PurchaseLine {
            order: id(key, "purchaseOrderId")?,
            line: id(key, "purchaseLineId")?,
        },
        receipt_id,
        actor,
        pieces: field(document.get_i32("pieces"))?,
        bin,
    };
    if !((1..=MAX_PIECES).contains(&command.pieces) && *key == selection_key(command.selection())) {
        return Err(Reject::InvalidState);
    }
    let acknowledged = match document.get("acknowledgedReceiptId") {
        Some(Bson::Null) => None,
        Some(_) => Some(id(document, "acknowledgedReceiptId")?),
        None => return Err(Reject::InvalidState),
    };
    if acknowledged == Some(receipt_id) {
        return Err(Reject::InvalidState);
    }
    let plan = id(document, "planId")?;
    let destination = StockKey {
        scope,
        warehouse: warehouse_id,
        item: parse_item(stock, "catalogSku", "productRevision")?,
    };
    let mut pool = stock.clone();
    pool.remove("locationId");
    if pool != stock_key(&destination) {
        return Err(Reject::InvalidState);
    }
    let confirmed = match field(document.get_str("state"))? {
        "prepared"
            if [
                "lineAtPosting",
                "heldPieces",
                "postedAt",
                "effectiveAcceptedAt",
                "outbox",
                "binStock",
            ]
            .iter()
            .all(|key| !document.contains_key(key)) =>
        {
            None
        }
        "confirmed" => {
            let saved = read_saved(command, document).map_err(|_| Reject::InvalidState)?;
            let row = &saved.effect.line.binding.row.key;
            if row.plan != plan || row.stock != destination {
                return Err(Reject::InvalidState);
            }
            Some(Box::new(saved))
        }
        _ => return Err(Reject::InvalidState),
    };
    Ok(Intent {
        command,
        acknowledged,
        plan,
        destination,
        confirmed,
    })
}

fn field<T>(value: Result<T, impl std::fmt::Debug>) -> Result<T, Reject> {
    value.map_err(|_| Reject::InvalidState)
}

pub(super) fn id(record: &Document, name: &str) -> Result<Uuid, Reject> {
    let text = field(record.get_str(name))?;
    Uuid::try_parse(text)
        .ok()
        .filter(|id| !id.is_nil() && id.to_string() == text)
        .ok_or(Reject::InvalidState)
}

fn parse_item(record: &Document, sku_field: &str, revision_field: &str) -> Result<Item, Reject> {
    let item = Item {
        sku: field(record.get_str(sku_field))?.into(),
        revision: match record.get(revision_field) {
            Some(Bson::Null) => None,
            Some(Bson::String(revision)) => Some(revision.clone()),
            _ => return Err(Reject::InvalidState),
        },
    };
    item.valid().then_some(item).ok_or(Reject::InvalidState)
}

fn item(record: &Document) -> Result<Item, Reject> {
    parse_item(record, "sku", "revision")
}

fn pieces(record: &Document, name: &str) -> Result<i32, Reject> {
    match field(record.get_str(name))? {
        "0" => Ok(0),
        quantity => positive(quantity).ok_or(Reject::InvalidState),
    }
}

fn version(document: &Document) -> Result<(), Reject> {
    (document.get_i32("schemaVersion") == Ok(SCHEMA))
        .then_some(())
        .ok_or(Reject::InvalidState)
}

pub(super) fn plan_header(
    record: &Document,
    sales: SalesLine,
) -> Result<(&Document, Uuid, Uuid), Reject> {
    use crate::material_plan::{PathError, require_legacy};

    require_legacy(record).map_err(|error| match error {
        PathError::OtherMajor => Reject::NotFound,
        PathError::Invalid => Reject::InvalidState,
    })?;
    version(record)?;
    let key = sales_key(sales);
    let plan = field(record.get_document("plan"))?;
    let plan_id = id(plan, "id")?;
    let warehouse = id(plan, "warehouse_id")?;
    if record.get_document("_id") != Ok(&key)
        || id(plan, "order_id")? != sales.order
        || id(plan, "line_id")? != sales.line
        || plan.get_str("unit") != Ok(count_unit())
    {
        return Err(Reject::InvalidState);
    }
    Ok((plan, plan_id, warehouse))
}

/// Inspect the stored netting snapshot, never availability, for the original buy row.
/// A live reservation still linked to this exact snapshot is the preview's waiting guard.
pub(super) fn original(
    record: &Document,
    sales: SalesLine,
    issued_plan: Uuid,
    issued_item: &Item,
) -> Result<(PlanRow, Document), Reject> {
    let (plan, plan_id, warehouse) = plan_header(record, sales)?;
    if plan_id != issued_plan {
        return Err(Reject::InvalidSource);
    }
    let mut matched = None;
    for row in field(plan.get_array("materials"))? {
        let row = row.as_document().ok_or(Reject::InvalidState)?;
        if item(row)? == *issued_item {
            let quantities = OriginalBuyRow {
                requested: pieces(row, "requested")?,
                held: pieces(row, "reserved")?,
                buy: pieces(row, "uncovered")?,
            };
            if matched.replace(quantities).is_some() {
                return Err(Reject::InvalidState);
            }
        }
    }
    let guard = waiting_guard(plan, sales, plan_id, warehouse)?;
    Ok((
        PlanRow {
            key: PlanRowKey {
                sales,
                plan: plan_id,
                stock: StockKey {
                    scope: sales.scope,
                    warehouse,
                    item: issued_item.clone(),
                },
            },
            original: matched.ok_or(Reject::PlanIneligible)?,
        },
        guard,
    ))
}

pub(super) fn waiting_guard(
    plan: &Document,
    sales: SalesLine,
    plan_id: Uuid,
    warehouse: Uuid,
) -> Result<Document, Reject> {
    let source_stock = StockKey {
        scope: sales.scope,
        warehouse,
        item: Item {
            sku: field(plan.get_str("sku"))?.into(),
            revision: Some(field(plan.get_str("product_revision"))?.into()),
        },
    };
    let outstanding = pieces(plan, "pieces")?;
    if !source_stock.item.valid() || outstanding == 0 {
        return Err(Reject::InvalidState);
    }
    Ok(doc! {
        "_id": sales_key(sales), "schemaVersion": SCHEMA, "materialPlanId": plan_id.to_string(),
        "sourceEventId": id(plan, "source_event_id")?.to_string(), "stock": stock_key(&source_stock),
        "outstanding": outstanding, "cancellation": {"$exists": false},
    })
}

pub(super) fn is_waiting(row: &Document, guard: &Document) -> bool {
    // Mongo equality can also match an element of an array. Require the
    // exact typed scalars and stock document, not just a matching filter.
    !row.contains_key("cancellation")
        && [
            "_id",
            "schemaVersion",
            "materialPlanId",
            "sourceEventId",
            "stock",
            "outstanding",
        ]
        .into_iter()
        .all(|key| {
            guard
                .get(key)
                .is_some_and(|expected| row.get(key) == Some(expected))
        })
}

pub(super) fn line_record(effect: &ReceiptEffect) -> Result<Document, Reject> {
    let binding = &effect.line.binding;
    let row = &binding.row;
    let key = &row.key;
    Ok(doc! {
        "_id": row_key(key),
        "schemaVersion": SCHEMA,
        "purchaseKey": purchase_key(key.sales.scope, key.plan, binding.purchase),
        "reservationKey": sales_key(key.sales),
        "stockKey": stock_key(&key.stock),
        "original": {
            "requested": row.original.requested, "held": row.original.held, "buy": row.original.buy,
        },
        "allocation": field(bson::to_document(&Allocation::from_effect(effect)))?,
    })
}

pub(super) fn read_line(document: &Document) -> Result<(LineState, Allocation), Reject> {
    version(document)?;
    let key = field(document.get_document("_id"))?;
    let scope = Organization {
        tenant: id(key, "tenantId")?,
        organization: id(key, "organizationId")?,
    };
    let plan = id(key, "planId")?;
    let reservation = field(document.get_document("reservationKey"))?;
    let sales = SalesLine {
        scope,
        order: id(reservation, "orderId")?,
        line: id(reservation, "lineId")?,
    };
    let stock = field(document.get_document("stockKey"))?;
    let row_key_value = PlanRowKey {
        sales,
        plan,
        stock: StockKey {
            scope,
            warehouse: id(stock, "warehouseId")?,
            item: item(key)?,
        },
    };
    let purchase_selector = field(document.get_document("purchaseKey"))?;
    let purchase = PurchaseLine {
        order: id(purchase_selector, "purchaseOrderId")?,
        line: id(purchase_selector, "purchaseLineId")?,
    };
    if row_key(&row_key_value) != *key
        || sales_key(sales) != *reservation
        || stock_key(&row_key_value.stock) != *stock
        || purchase_key(scope, plan, purchase) != *purchase_selector
    {
        return Err(Reject::InvalidState);
    }
    let snapshot = field(document.get_document("original"))?;
    let original = OriginalBuyRow {
        requested: field(snapshot.get_i32("requested"))?,
        held: field(snapshot.get_i32("held"))?,
        buy: field(snapshot.get_i32("buy"))?,
    };
    let allocation: Allocation = field(bson::from_document(
        field(document.get_document("allocation"))?.clone(),
    ))?;
    if add(original.held, original.buy) != Some(original.requested)
        || !(1..=original.buy).contains(&allocation.allocated)
        || !(1..=allocation.allocated).contains(&allocation.sequence)
        || !(0..=allocation.allocated).contains(&allocation.located)
        || subtract(original.buy, allocation.allocated) != Some(allocation.open)
        || add(original.held, allocation.allocated) != Some(allocation.held)
        || subtract(original.requested, allocation.held) != Some(allocation.shortage)
    {
        return Err(Reject::InvalidState);
    }
    Ok((
        LineState {
            binding: Binding {
                row: PlanRow {
                    key: row_key_value,
                    original,
                },
                purchase,
            },
            allocated: allocation.allocated,
            sequence: allocation.sequence,
            located: allocation.located,
        },
        allocation,
    ))
}

pub(super) fn receipt_record(
    saved: &Saved,
    line: &Document,
    envelope: String,
) -> Result<Document, Reject> {
    let command = saved.effect.command;
    let mut record = doc! {
        "_id": receipt_key(command), "schemaVersion": SCHEMA,
        "actorId": command.actor.to_string(), "pieces": command.pieces,
        "heldPieces": saved.effect.hold_increase(), "postedAt": saved.posted_at,
        "lineAtPosting": line, "outbox": {
            "messageId": saved.message_id.to_string(), "pending": true, "envelope": envelope,
        },
    };
    if let Some(accepted) = saved.effective_accepted_at {
        record.insert("effectiveAcceptedAt", accepted);
    }
    if let Some(bin_stock) = &saved.bin_stock {
        record.insert("binStock", field(bson::to_document(bin_stock))?);
    }
    Ok(record)
}

pub(super) fn read_saved(command: Command, document: &Document) -> Result<Saved, Reject> {
    version(document)?;
    if document.get_document("_id") != Ok(&receipt_key(command)) {
        return Err(Reject::InvalidState);
    }
    let actor = id(document, "actorId")?;
    if actor != command.actor {
        return Err(Reject::ActorMismatch);
    }
    let (line, allocation) = read_line(field(document.get_document("lineAtPosting"))?)?;
    let pieces = field(document.get_i32("pieces"))?;
    let message_id = id(field(document.get_document("outbox"))?, "messageId")?;
    if line.binding.row.key.sales.scope != command.sales.scope
        || !(1..=allocation.allocated).contains(&pieces)
        || document.get_i32("heldPieces") != Ok(pieces)
        || message_id == command.receipt_id
    {
        return Err(Reject::InvalidState);
    }
    let bin_stock = match (command.bin, document.get("binStock")) {
        (None, None) if pieces <= allocation.allocated - allocation.located => None,
        (Some(_), Some(Bson::Document(bin_stock))) if pieces <= allocation.located => {
            let stock: BinStock = field(bson::from_document(bin_stock.clone()))?;
            if !stock.matches(pieces) {
                return Err(Reject::InvalidState);
            }
            Some(stock)
        }
        _ => return Err(Reject::InvalidState),
    };
    let effect = ReceiptEffect {
        command: Command {
            sales: line.binding.row.key.sales,
            purchase: line.binding.purchase,
            receipt_id: command.receipt_id,
            actor,
            pieces,
            bin: command.bin,
        },
        line,
        line_open: allocation.open,
        plan_held: allocation.held,
        plan_remaining_shortage: allocation.shortage,
    };
    check_replay(command, Some(&effect))?;
    let posted_at = *field(document.get_datetime("postedAt"))?;
    let effective_accepted_at = match document.get("effectiveAcceptedAt") {
        None => None,
        Some(Bson::DateTime(accepted)) if *accepted <= posted_at => Some(*accepted),
        Some(_) => return Err(Reject::InvalidState),
    };
    Ok(Saved {
        effect,
        posted_at,
        effective_accepted_at,
        bin_stock,
        message_id,
    })
}

pub(super) fn movement(saved: &Saved) -> Document {
    let command = saved.effect.command;
    let row = &saved.effect.line.binding.row.key;
    let mut movement = doc! {
        "_id": {
            "stock": stock_key(&row.stock), "kind": "purchase-receipt",
            "receiptId": command.receipt_id.to_string(),
        },
        "quantity": saved.effect.physical_increase(), "actor": command.actor.to_string(),
        "createdAt": saved.posted_at, "planId": row.plan.to_string(), "schemaVersion": SCHEMA,
    };
    if let Some(bin) = command.bin {
        movement.extend(doc! {
            "locationId": bin.location_id.to_string(),
            "purchaseOrderId": command.purchase.order.to_string(),
            "purchaseLineId": command.purchase.line.to_string(),
        });
    }
    movement
}
