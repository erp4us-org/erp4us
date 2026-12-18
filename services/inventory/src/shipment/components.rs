//! A shipper identifies installed parts explicitly. A planned BOM or a second
//! line on a delivery note does not establish that one part is inside another.
use super::{Command, SERIAL_NUMBERS, instances::Instance, shipment_key, shipments};
use crate::{order_receipt::releases, values::counted};
use axum::http::{HeaderMap, StatusCode};
use erp4us_assistant_tools::{Column, ColumnType, Param, ParamType, Spec, Table, canonical};
use erp4us_identity::Scope;
use erp4us_values::Quantity;
use mongodb::{
    Database,
    bson::{Document, doc},
    error::Error,
};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::{BTreeMap, BTreeSet};

pub(super) const MAX: usize = 50;
const INVALID: StatusCode = StatusCode::UNPROCESSABLE_ENTITY;
const UNAVAILABLE: StatusCode = StatusCode::SERVICE_UNAVAILABLE;

#[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Component {
    pub(super) article_id: String,
    pub(super) version_id: String,
    pub(super) quantity: Quantity,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) instance_id: Option<String>,
    /// A bought part's own number, for parts without a delivery record here.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) serial_number: Option<String>,
    /// Parts inside a serial-numbered part; one level only.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(super) components: Vec<Component>,
}

impl Component {
    /// The same piece or batch for removal: children do not identify a part.
    pub(super) fn same(&self, other: &Self) -> bool {
        self.article_id == other.article_id
            && self.version_id == other.version_id
            && self.instance_id == other.instance_id
            && self.serial_number == other.serial_number
            && self.quantity.unit == other.quantity.unit
    }

    /// One piece with its own identity: a delivered unit or a numbered bought part.
    pub(super) fn numbered(&self) -> bool {
        self.instance_id.is_some() || self.serial_number.is_some()
    }
}

/// The parts and the parts inside them, flat, after checking the nesting rules.
pub(super) fn flatten<'a>(parts: &[&'a Component]) -> Result<Vec<&'a Component>, StatusCode> {
    let mut flat = Vec::new();
    for part in parts {
        if !part.components.is_empty()
            && (part.serial_number.is_none()
                || part
                    .components
                    .iter()
                    .any(|child| !child.components.is_empty()))
        {
            return Err(INVALID);
        }
        flat.push(*part);
        flat.extend(part.components.iter());
    }
    if flat.len() > MAX {
        return Err(INVALID);
    }
    Ok(flat)
}

pub(super) fn filter(scope: Scope, id: &str) -> Document {
    doc! {"_id.tenantId":scope.tenant.to_string(), "_id.organizationId":scope.organization.to_string(), "instanceId":id}
}

pub(super) async fn verify(
    db: &Database,
    headers: &HeaderMap,
    scope: Scope,
    parts: &[&Component],
) -> Result<(), StatusCode> {
    let parts = flatten(parts)?;
    let mut wanted = BTreeMap::<_, BTreeSet<_>>::new();
    let mut children = BTreeSet::new();
    let mut numbers = BTreeSet::new();
    for part in parts {
        let article = canonical(&part.article_id).ok_or(INVALID)?;
        let version = canonical(&part.version_id).ok_or(INVALID)?;
        if !part.quantity.value.is_positive() {
            return Err(INVALID);
        }
        if let Some(number) = &part.serial_number
            && (part.instance_id.is_some()
                || super::serial_number(number).as_ref() != Some(number)
                || !numbers.insert((&part.article_id, number))
                || counted(&part.quantity, 1) != Some(1))
        {
            return Err(INVALID);
        }
        if let Some(id) = &part.instance_id {
            if canonical(id).is_none()
                || !children.insert(id)
                || counted(&part.quantity, 1) != Some(1)
            {
                return Err(INVALID);
            }
            let child = db
                .collection::<Instance>(SERIAL_NUMBERS)
                .find_one(filter(scope, id))
                .await
                .map_err(|_| UNAVAILABLE)?
                .ok_or(StatusCode::CONFLICT)?;
            if !child
                .article_version
                .is_some_and(|v| v.article_id == article && v.version_id == version)
            {
                return Err(StatusCode::CONFLICT);
            }
        } else {
            wanted.entry(article).or_default().insert(version);
        }
    }
    releases::resolve(
        headers,
        erp4us_owner_http::Scope {
            tenant_id: scope.tenant,
            organization_id: scope.organization,
        },
        wanted,
    )
    .await?;
    Ok(())
}

pub(super) async fn verify_shipment(
    db: &Database,
    headers: &HeaderMap,
    command: &Command,
) -> Result<(), StatusCode> {
    let key = shipment_key(command).map_err(|_| UNAVAILABLE)?;
    // The transaction checks the actor and exact request on replay. A later
    // catalogue change must not make an already recorded shipment unrepeatable.
    if shipments(db)
        .find_one(doc! {"_id":key})
        .await
        .map_err(|_| UNAVAILABLE)?
        .is_some()
    {
        return Ok(());
    }
    let parts: Vec<_> = command
        .lines
        .iter()
        .flat_map(|l| l.components.iter().flatten())
        .collect();
    verify(db, headers, command.scope, &parts).await
}

pub(crate) const TOOL: &str = "instance_components";

pub(crate) fn spec() -> Spec {
    Spec {
        name: TOOL.into(),
        description: "Known parts of an instance from delivered_instances. At delivery by default; current=true includes service changes. Parts inside a numbered part name it in within_serial_number. No rows means no recorded parts.".into(),
        permission: "inventory.instance.read".into(),
        kind: "component".into(),
        parameters: vec![Param::new("instance_id", ParamType::Id, "Delivered unit").required(),
            Param::new("current", ParamType::Boolean, "Include subsequent changes")],
        columns: vec![
            Column::new("article_id", "Article", ColumnType::Id),
            Column::new("version_id", "Version", ColumnType::Id),
            Column::new("quantity", "Quantity", ColumnType::Quantity),
            Column::new("instance_id", "Installed unit", ColumnType::Id),
            Column::new("serial_number", "Serial number", ColumnType::Text),
            Column::new("within_serial_number", "Inside", ColumnType::Text),
        ],
    }
}

pub(crate) async fn read(
    db: &Database,
    scope: Scope,
    spec: &Spec,
    args: Map<String, Value>,
) -> Result<Table, Error> {
    let id = args
        .get("instance_id")
        .and_then(Value::as_str)
        .ok_or_else(|| Error::custom("Missing instance"))?;
    let instance = db
        .collection::<Instance>(SERIAL_NUMBERS)
        .find_one(filter(scope, id))
        .await?;
    let mut rows = vec![];
    if let Some(instance) = instance {
        let parts = if args.get("current").and_then(Value::as_bool) == Some(true) {
            super::changes::current(db, scope, id, instance.components)
                .await?
                .1
        } else {
            instance.components
        };
        for mut component in parts {
            let children = std::mem::take(&mut component.components);
            let within = component.serial_number.clone();
            rows.push(row(component, None)?);
            for child in children {
                rows.push(row(child, within.clone())?);
            }
        }
    }
    let total = rows.len() as u64;
    Ok(Table::new(spec, args, rows, total))
}

fn row(component: Component, within: Option<String>) -> Result<Map<String, Value>, Error> {
    let Value::Object(mut row) = serde_json::to_value(component).map_err(Error::custom)? else {
        return Err(Error::custom("Invalid component"));
    };
    if let Some(serial) = within {
        row.insert("within_serial_number".into(), serial.into());
    }
    Ok(row)
}
