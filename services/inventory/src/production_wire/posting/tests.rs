use super::*;
use crate::production_wire::Input;
use mongodb::bson::doc;
use serde_json::Value;

fn item(sku: &str, revision: Option<&str>) -> Item {
    Item {
        sku: sku.into(),
        revision: revision.map(Into::into),
    }
}

pub(crate) fn fixture() -> (Envelope<CompletionRecorded>, Document) {
    let mut example: Value = serde_json::from_str(include_str!(
        "../../../../../contracts/examples/nats/manufacturing-production-run-completion-recorded-v1.json"
    )).unwrap();
    let event: Envelope<CompletionRecorded> =
        serde_json::from_value(example["envelope"].take()).unwrap();
    let payload = &event.payload;
    // Reduced plan: the real frame recipe and a two-sibling parent, without the
    // other top-level bought materials (covered by the scenario oracle).
    let plan = doc! {
        "_id": {
            "tenantId": event.tenant_id.unwrap().to_string(),
            "organizationId": event.organization_id.unwrap().to_string(),
            "orderId": payload.order_id.to_string(), "lineId": payload.line_id.to_string()
        },
        "schemaVersion": 1,
        "plan": {
            "id": payload.plan_id.to_string(), "order_id": payload.order_id.to_string(),
            "line_id": payload.line_id.to_string(),
            "warehouse_id": "49e7372b-0b8d-4363-b610-99ce38348825",
            "source_event_id": Uuid::from_u128(1).to_string(),
            "sku": "NM-1000", "product_revision": "A", "pieces": "10", "unit": "EA",
            "created_at": "2026-11-28T08:00:00Z",
            "production": [
                {"sku": "NM-1000", "revision": "A", "requested": "10", "reserved": "0", "uncovered": "10"},
                {"sku": "NM-1100", "revision": "A", "requested": "10", "reserved": "0", "uncovered": "10"},
                {"sku": "NM-1200", "revision": "A", "requested": "10", "reserved": "0", "uncovered": "10"}
            ],
            "materials": [
                {"sku": "NM-ENDPLATE", "revision": null, "requested": "20", "reserved": "8", "uncovered": "12"},
                {"sku": "NM-PROFILE", "revision": null, "requested": "20", "reserved": "20", "uncovered": "0"},
                {"sku": "NM-SCREW", "revision": null, "requested": "120", "reserved": "120", "uncovered": "0"},
                {"sku": "NM-MOTOR", "revision": null, "requested": "10", "reserved": "4", "uncovered": "6"}
            ],
        },
        "structure": [
            {"item": {"sku": "NM-1100", "revision": "A"}, "per_parent": 1, "children": [
                {"item": {"sku": "NM-ENDPLATE", "revision": null}, "per_parent": 2, "children": []},
                {"item": {"sku": "NM-PROFILE", "revision": null}, "per_parent": 2, "children": []},
                {"item": {"sku": "NM-SCREW", "revision": null}, "per_parent": 12, "children": []},
            ]},
            {"item": {"sku": "NM-1200", "revision": "A"}, "per_parent": 1, "children": [
                {"item": {"sku": "NM-MOTOR", "revision": null}, "per_parent": 1, "children": []},
            ]},
        ]
    };
    (event, plan)
}

pub(super) fn stock(on_hand: i32, available: i32, held: i32) -> Stock {
    Stock {
        on_hand,
        available,
        held,
    }
}

#[test]
fn binds_only_the_exact_plan_line_scope_and_measured_recipe() {
    let (mut event, plan) = fixture();
    let frame = bind(&event, &plan).unwrap();
    assert_eq!(
        frame.warehouse.to_string(),
        "49e7372b-0b8d-4363-b610-99ce38348825"
    );
    assert_eq!(
        frame.destination,
        Destination::ParentRun {
            item: item("NM-1000", Some("A")),
            required: 10
        }
    );
    let expected_plan = event.payload.plan_id;
    event.payload.plan_id = Uuid::new_v4();
    assert_eq!(bind(&event, &plan).unwrap_err(), Reject::InvalidPlan);
    event.payload.plan_id = expected_plan;
    let scope = event.organization_id;
    event.organization_id = Some(Uuid::new_v4());
    assert_eq!(bind(&event, &plan).unwrap_err(), Reject::InvalidPlan);
    event.organization_id = scope;
    event.source_service = "erp4us.inventory".into();
    assert_eq!(bind(&event, &plan).unwrap_err(), Reject::InvalidPlan);
    event.source_service = "erp4us.manufacturing".into();
    event.payload.inputs[0].pieces = "19".into();
    assert_eq!(bind(&event, &plan).unwrap_err(), Reject::DifferentActuals);
    event.payload.inputs[0].pieces = "20".into();
    event.payload.inputs[1].sku = event.payload.inputs[0].sku.clone();
    assert_eq!(bind(&event, &plan).unwrap_err(), Reject::DifferentActuals);
}

#[test]
fn child_inputs_are_consumed_and_all_outputs_stay_held_until_final_allocation() {
    let unlocated = BTreeMap::new();
    let (event, plan) = fixture();
    let frame = bind(&event, &plan).unwrap();
    let plate = item("NM-ENDPLATE", None);
    let mut before_frame = BTreeMap::from([
        (frame.output.clone(), stock(0, 0, 0)),
        (plate.clone(), stock(26, 2, 14)), // Physical and available do not replace held.
        (item("NM-PROFILE", None), stock(20, 0, 20)),
        (item("NM-SCREW", None), stock(120, 0, 120)),
    ]);
    assert_eq!(
        frame.effect(&before_frame, &unlocated).unwrap_err(),
        Reject::MissingHold
    );
    before_frame.insert(plate.clone(), stock(21, 2, 20));
    assert_eq!(
        frame.effect(&before_frame, &unlocated).unwrap_err(),
        Reject::InvalidStock
    );
    before_frame.insert(plate.clone(), stock(26, 2, 20));
    let after_frame = frame.effect(&before_frame, &unlocated).unwrap().balances;
    assert_eq!(after_frame[&plate], stock(6, 2, 0)); // Preserves free 2 and the other holds of 4.
    assert_eq!(after_frame[&frame.output], stock(10, 0, 10));
    before_frame.insert(plate.clone(), stock(6, 2, 0));
    let located = BTreeMap::from([(plate.clone(), 20)]);
    let after_located = frame.effect(&before_frame, &located).unwrap().balances;
    assert_eq!(after_located, after_frame);
    assert_eq!(
        frame.effect(&after_frame, &unlocated).unwrap_err(),
        Reject::MissingHold
    );

    let (mut drive_event, _) = fixture();
    drive_event.payload.sku = "NM-1200".into();
    drive_event.payload.inputs = vec![Input {
        sku: "NM-MOTOR".into(),
        revision: None,
        pieces: "10".into(),
    }];
    let drive = bind(&drive_event, &plan).unwrap();
    let after_drive = drive
        .effect(
            &BTreeMap::from([
                (drive.output.clone(), stock(0, 0, 0)),
                (item("NM-MOTOR", None), stock(10, 0, 10)),
            ]),
            &unlocated,
        )
        .unwrap()
        .balances;
    assert_eq!(after_drive[&drive.output], stock(10, 0, 10));

    let (mut root_event, _) = fixture();
    root_event.payload.sku = "NM-1000".into();
    root_event.payload.inputs = [&frame, &drive]
        .into_iter()
        .map(|child| Input {
            sku: child.output.sku.clone(),
            revision: child.output.revision.clone(),
            pieces: "10".into(),
        })
        .collect();
    let final_run = bind(&root_event, &plan).unwrap();
    assert_eq!(final_run.destination, Destination::SalesLine);
    let mut before_final = BTreeMap::from([
        (final_run.output.clone(), stock(0, 0, 0)),
        (frame.output.clone(), after_frame[&frame.output]),
        (drive.output.clone(), stock(10, 0, 0)), // Not bound to this parent.
    ]);
    assert_eq!(
        final_run.effect(&before_final, &unlocated).unwrap_err(),
        Reject::MissingHold
    );
    before_final.insert(drive.output.clone(), after_drive[&drive.output]);
    let posting = final_run.effect(&before_final, &unlocated).unwrap();
    let body = fact::encode(
        &posting,
        fact::Stamp {
            message: Uuid::new_v4(),
            posting: Uuid::new_v4(),
            at: mongodb::bson::DateTime::now(),
        },
    )
    .unwrap();
    let result: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(
        result["payload"]["allocation"],
        serde_json::json!({"kind": "sales-line"})
    );
    let after_final = posting.balances;
    assert_eq!(after_final[&frame.output], stock(0, 0, 0));
    assert_eq!(after_final[&drive.output], stock(0, 0, 0));
    assert_eq!(after_final[&final_run.output], stock(10, 0, 10));
    before_final.remove(&final_run.output);
    assert_eq!(
        final_run.effect(&before_final, &unlocated).unwrap_err(),
        Reject::UnknownStock
    );
}
