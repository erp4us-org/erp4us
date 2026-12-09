use super::{super::handoff as exact_handoff, *};

#[tokio::test]
#[ignore = "requires a disposable MongoDB replica set and a fixture exchange file"]
async fn exports_saved_exact_handoff_and_buy_evidence() {
    let fixture: Value = serde_json::from_str(include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../contracts/proposals/examples/exact-planned-purchasing.json"
    )))
    .unwrap();
    let sample = &fixture["netted"]["envelope"];
    let uuid = |value: &Value| value.as_str().unwrap().parse::<Uuid>().unwrap();
    let scope = Scope {
        tenant: uuid(&sample["tenantId"]),
        organization: uuid(&sample["organizationId"]),
        actor: uuid(&sample["actor"]["id"]),
    };
    let payload = &sample["payload"];
    let target = Line {
        order: uuid(&payload["orderId"]),
        line: uuid(&payload["lineId"]),
    };
    let source = uuid(&sample["causationId"]);
    // Keep correlation distinct so a regenerated/root correlation fails.
    let correlation = uuid(&sample["messageId"]);
    let uri = std::env::var("INVENTORY_RECEIPT_TEST_MONGO_URI").unwrap();
    let connect = || async {
        Client::with_uri_str(&uri)
            .await
            .unwrap()
            .default_database()
            .unwrap()
    };
    let state = |db, permissions| Inventory {
        db,
        auth: fixture_auth(scope, None, permissions),
        stock_warehouse: None,
    };
    let db = connect().await;
    initialize(&db).await.unwrap();
    let owner = state(db.clone(), PERMISSIONS);
    let headers = fixture_headers(scope);
    let warehouse = Warehouse {
        tenant: scope.tenant,
        organization: scope.organization,
        id: Uuid::new_v4(),
    };
    preview::reservations(&db)
        .insert_one(doc! {
            "_id": key(scope, target.order, target.line).unwrap(),
            "stock": warehouse.stock_key("NM-1000", Some("A")),
            "sourceEventId": source.to_string(), "requested": 10, "reserved": 0, "outstanding": 10,
        })
        .await
        .unwrap();
    let mut inbox_key = preview::scoped(scope.tenant, scope.organization);
    inbox_key.insert("messageId", source.to_string());
    db.collection::<Document>("sales_inbox")
        .insert_one(doc! {"_id": inbox_key, "correlationId": correlation.to_string()})
        .await
        .unwrap();
    let leaves: Vec<_> = payload["demandRows"]
        .as_array()
        .unwrap()
        .iter()
        .cloned()
        .map(|mut row| {
            row["grossStock"] = row["netShortageStock"].clone();
            row["coveredStock"] = json!({"value": "0", "unit": row["stockIncrement"]["unit"]});
            row
        })
        .collect();
    let evidence = serde_json::from_value(json!({
        "sourceEventId": source,
        "basis": {"kind": "material", "warehouseId": warehouse.id, "pieces": 10, "bom": payload["bom"]},
        "leaves": leaves,
    }))
    .unwrap();
    let (plan, _) = admit(&owner, &headers, target, evidence).await.unwrap();
    assert_eq!(
        exact_handoff::prepare(&owner, &headers, target).await.err(),
        Some(CONFLICT)
    );
    let mut saved_buys = Vec::new();
    let documents = &fixture["documents"];
    let second_supplier = &fixture["mixed_sourcing"]["allocations"][2]["supplier_id"];
    for (line, supplier) in [
        (&documents[0]["lines"][0], &documents[0]["supplier_id"]),
        (&documents[0]["lines"][1], &documents[0]["supplier_id"]),
        (&documents[1]["lines"][0], second_supplier),
    ] {
        let conversion = &line["conversion"];
        let mut sourcing = json!({
            "kind": "buy", "supplierId": supplier, "purchase": line["ordered_purchase"],
            "purchaseIncrement": conversion["purchase_increment"],
        });
        if conversion["kind"] == "fixed-pack" {
            sourcing["pack"] = json!({
                "ruleId": conversion["rule_id"], "ruleRevision": conversion["rule_revision"],
                "stockPerPack": conversion["to"],
            });
        }
        let intent = intent(
            uuid(&line["demand_id"]),
            line["ordered_stock"].clone(),
            sourcing,
        );
        let command = uuid(&line["allocation_id"]);
        let allocation = allocate(&owner, &headers, target, plan, command, intent.clone())
            .await
            .unwrap();
        saved_buys.push((command, intent, allocation));
    }
    let denied = state(db, &[READ]);
    assert_eq!(
        exact_handoff::prepare(&denied, &headers, target)
            .await
            .err(),
        Some(StatusCode::FORBIDDEN)
    );
    let (first, retry) = tokio::join!(
        exact_handoff::prepare(&owner, &headers, target),
        exact_handoff::prepare(&owner, &headers, target),
    );
    let first = first.unwrap();
    assert_eq!(retry.unwrap().event_id, first.event_id);
    drop(owner);

    let restarted = state(connect().await, PERMISSIONS);
    let pending = exact_handoff::prepare(&restarted, &headers, target)
        .await
        .unwrap();
    assert!(pending.pending);
    assert_eq!(pending.event_id, first.event_id);
    assert_eq!(pending.envelope, first.envelope);
    let event: Value = serde_json::from_str(&pending.envelope).unwrap();
    assert_eq!(event["payload"]["demandRows"], payload["demandRows"]);
    assert_eq!(event["causationId"], json!(source));
    assert_eq!(event["correlationId"], json!(correlation));
    assert_eq!(event["messageId"], json!(pending.event_id));

    let mut buys = Vec::new();
    for (command, intent, allocation) in saved_buys {
        assert_eq!(
            allocate(&restarted, &headers, target, plan, command, intent).await,
            Ok(allocation.clone())
        );
        let bytes = exact_handoff::buy_evidence(
            &restarted,
            &headers,
            target,
            plan,
            allocation.allocation_id,
        )
        .await
        .unwrap();
        buys.push(String::from_utf8(bytes).unwrap());
    }
    assert_eq!(
        reopen(&restarted, &headers, target)
            .await
            .unwrap()
            .allocations
            .len(),
        3
    );

    // The pinned SDK encodes these headers on publish. Its header builder
    // is private; materialize the reviewed mapping for the isolated transport.
    let headers = json!({
        "Erp4us-Protocol-Version": event["protocolVersion"],
        "Erp4us-Schema-Version": event["schemaVersion"],
        "Erp4us-Service-Version": event["serviceVersion"],
        "Erp4us-Message-Id": event["messageId"],
        "Erp4us-Correlation-Id": event["correlationId"],
        "Erp4us-Causation-Id": event["causationId"],
        "Erp4us-Source": event["sourceService"],
        "Erp4us-Tenant-Id": event["tenantId"],
        "Erp4us-Organization-Id": event["organizationId"],
        "Nats-Msg-Id": event["messageId"],
        "Content-Type": "application/json",
    });
    std::fs::write(
        std::env::var_os("ERP4US_EXACT_HANDOFF_FILE").unwrap(),
        serde_json::to_vec(&json!({
            "subject": event["messageType"], "headers": headers,
            "body": pending.envelope, "buys": buys,
        }))
        .unwrap(),
    )
    .unwrap();
}
