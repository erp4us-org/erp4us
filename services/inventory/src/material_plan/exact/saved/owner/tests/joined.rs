use super::{super::handoff as exact_handoff, *};
use crate::{
    exact_handoff_broker::connect as connect_broker,
    material_plan::exact::{Plan, saved::relay::publish_next},
};
use erp4us_messaging::{Contract, Delivery, consumer, stream};
use std::{io::Read, path::PathBuf, time::Duration};

#[tokio::test]
#[ignore = "requires a disposable MongoDB replica set, scoped broker and fixture exchange file"]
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
        buys.push(allocation.allocation_id);
    }
    assert_eq!(
        reopen(&restarted, &headers, target)
            .await
            .unwrap()
            .allocations
            .len(),
        3
    );

    let subject = event["messageType"].as_str().unwrap();
    let provisioner = connect_broker("provisioner")
        .await
        .jetstream(Duration::from_secs(3));
    let publisher = connect_broker("inventory_exact_plan_relay").await;
    let js = publisher.jetstream(Duration::from_secs(3));
    assert!(
        publish_next(&restarted.db, &js, scope.tenant, scope.organization)
            .await
            .is_err(),
        "no stream can ACK"
    );
    let after_failure = exact_handoff::prepare(&restarted, &headers, target)
        .await
        .unwrap();
    assert!(after_failure.pending);
    assert_eq!(after_failure.envelope, pending.envelope);
    drop(publisher);

    let Delivery::JetStream(name) = Plan::DELIVERY else {
        panic!("expected JetStream")
    };
    use super::super::super::receiving::outbox::Fact;
    let receipt_subject = Fact::ROUTE
        .subject(1, erp4us_messaging::Scope::Tenant(scope.tenant), 2)
        .unwrap();
    let stream = provisioner
        .operations()
        .create_stream(stream::Config {
            name: name.into(),
            subjects: vec![subject.into(), receipt_subject.clone()],
            storage: stream::StorageType::File,
            ..Default::default()
        })
        .await
        .unwrap();
    stream
        .create_consumer(consumer::pull::Config {
            durable_name: Some("procurement-purchase-receipts-v2".into()),
            filter_subject: receipt_subject,
            deliver_policy: consumer::DeliverPolicy::All,
            ack_policy: consumer::AckPolicy::Explicit,
            ack_wait: Duration::from_secs(3),
            max_ack_pending: 1,
            max_deliver: -1,
            ..Default::default()
        })
        .await
        .unwrap();
    stream
        .create_consumer(consumer::pull::Config {
            durable_name: Some("procurement-material-plans-v2".into()),
            filter_subject: subject.into(),
            deliver_policy: consumer::DeliverPolicy::All,
            ack_policy: consumer::AckPolicy::Explicit,
            ack_wait: Duration::from_secs(30),
            max_ack_pending: 1,
            max_deliver: -1,
            ..Default::default()
        })
        .await
        .unwrap();

    let publisher = connect_broker("inventory_exact_plan_relay").await;
    let js = publisher.jetstream(Duration::from_secs(3));
    assert_eq!(
        publish_next(&connect().await, &js, scope.tenant, scope.organization).await,
        Ok(true)
    );
    let published = exact_handoff::prepare(&restarted, &headers, target)
        .await
        .unwrap();
    assert!(!published.pending);
    assert_eq!(published.envelope, pending.envelope);
    assert_eq!(
        publish_next(&restarted.db, &js, scope.tenant, scope.organization).await,
        Ok(false)
    );
    let wire = stream.get_raw_message(1).await.unwrap();
    assert_eq!(wire.subject.as_str(), subject);
    assert_eq!(wire.payload.as_ref(), pending.envelope.as_bytes());
    // Re-create the durable state after a process exits between broker ACK
    // and marking the outbox. The relay retries the original deduplication ID.
    assert_eq!(
        plans(&restarted.db)
            .update_one(
                doc! {"_id": key(scope, target.order, target.line).unwrap(), "exactHandoff.pending": false},
                doc! {"$set": {"exactHandoff.pending": true}, "$unset": {"exactHandoff.published_at": ""}},
            )
            .await
            .unwrap()
            .modified_count,
        1
    );
    assert_eq!(
        publish_next(&connect().await, &js, scope.tenant, scope.organization).await,
        Ok(true)
    );
    assert_eq!(js.replay::<Plan>(&wire).await.unwrap().sequence, 2);
    assert_eq!(
        stream.get_raw_message(2).await.unwrap().payload,
        wire.payload
    );
    // The trusted relay can produce malformed evidence. The owner must
    // still independently check versions, publisher metadata and scope.
    for (field, header, value) in [
        ("schemaVersion", "Erp4us-Schema-Version", json!("2.0.1")),
        ("sourceService", "Erp4us-Source", json!("erp4us.sales")),
        (
            "organizationId",
            "Erp4us-Organization-Id",
            json!(Uuid::new_v4()),
        ),
    ] {
        let mut invalid = event.clone();
        let id = Uuid::new_v4().to_string();
        invalid[field] = value.clone();
        invalid["messageId"] = json!(id);
        let mut headers = wire.headers.clone();
        headers.insert(header, value.as_str().unwrap());
        headers.insert("Erp4us-Message-Id", id.as_str());
        headers.insert("Nats-Msg-Id", id.as_str());
        js.operations()
            .publish_with_headers(
                subject.to_owned(),
                headers,
                serde_json::to_vec(&invalid).unwrap().into(),
            )
            .await
            .unwrap()
            .await
            .unwrap();
    }

    let headers = wire
        .headers
        .iter()
        .map(|(name, values)| (name.to_string(), json!(values.first().unwrap().as_str())))
        .collect::<serde_json::Map<_, _>>();
    let make = allocate(
        &restarted,
        &fixture_headers(scope),
        target,
        plan,
        Uuid::new_v4(),
        make(uuid(&payload["demandRows"][1]["demandId"]), "1", "EA"),
    )
    .await
    .unwrap();
    let legacy_line = line();
    let legacy_warehouse = Warehouse {
        id: Uuid::new_v4(),
        ..warehouse
    };
    // Legacy netting distinguishes configured zero stock from an unknown item.
    restarted
        .db
        .collection::<Document>("balances")
        .insert_one(doc! {"_id": legacy_warehouse.stock_key("COUNT", None), "available": 0})
        .await
        .unwrap();
    seed_reservation(
        &restarted.db,
        scope,
        legacy_line,
        &legacy_warehouse,
        Uuid::new_v4(),
    )
    .await;
    legacy(&restarted, scope, legacy_line).await.unwrap();
    assert!(matches!(
        material_plan::read(
            &restarted,
            &fixture_headers(scope),
            legacy_line.order,
            legacy_line.line,
            PlanPath::Legacy
        )
        .await,
        Ok(PlanView::Legacy(_))
    ));
    assert!(matches!(
        material_plan::read(
            &restarted,
            &fixture_headers(scope),
            target.order,
            target.line,
            PlanPath::Legacy
        )
        .await,
        Err(StatusCode::NOT_FOUND)
    ));
    let corrupt = line();
    let corrupt_scope = Scope {
        organization: std::env::var("ERP4US_EXACT_TEST_EMPTY_ORG")
            .unwrap()
            .parse()
            .unwrap(),
        ..scope
    };
    plans(&restarted.db)
        .insert_one(doc! {
            "_id": key(corrupt_scope, corrupt.order, corrupt.line).unwrap(),
            "schemaVersion": 2, "planningPath": "exact-v2", "exactSavedPlan": "invalid",
        })
        .await
        .unwrap();

    let path = PathBuf::from(std::env::var_os("ERP4US_EXACT_HANDOFF_FILE").unwrap());
    let peer = erp4us_identity::Auth::load(
        path.with_file_name("identity-policy.json")
            .to_str()
            .unwrap(),
        path.with_file_name("issuer-jwks.json").to_str().unwrap(),
    )
    .unwrap();
    let peer_actor = Uuid::from_u128(501);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let mut tasks = tokio::task::JoinSet::new();
    tasks.spawn(async move {
        let inventory = Inventory {
            auth: peer,
            ..restarted
        };
        axum::serve(listener, super::super::peer::router(inventory, peer_actor))
            .await
            .unwrap();
    });
    let pending_file = path.with_extension("tmp");
    std::fs::write(
        &pending_file,
        serde_json::to_vec(&json!({
            "subject": event["messageType"], "headers": headers,
            "body": pending.envelope, "plan": plan, "buys": buys, "port": port,
            "make": make.allocation_id,
            "legacy": [legacy_line.order, legacy_line.line],
            "corrupt": [corrupt.order, corrupt.line],
        }))
        .unwrap(),
    )
    .unwrap();
    std::fs::rename(pending_file, &path).unwrap();
    // EOF means Procurement has committed issuance and started its owner GET.
    tokio::task::spawn_blocking(|| {
        assert_eq!(std::io::stdin().read(&mut [0]).unwrap(), 0);
    })
    .await
    .unwrap();
    tasks.shutdown().await;
    super::super::super::receiving::joined::receive(
        &path,
        &uri,
        scope,
        (target.order, target.line),
        plan,
        &buys,
        &fixture["lots"],
    )
    .await;
    assert!(matches!(
        material_plan::read(
            &state(connect().await, PERMISSIONS),
            &fixture_headers(scope),
            legacy_line.order,
            legacy_line.line,
            PlanPath::Legacy,
        )
        .await,
        Ok(PlanView::Legacy(_))
    ));
}
