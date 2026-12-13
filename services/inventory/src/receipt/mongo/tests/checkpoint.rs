use super::*;

#[tokio::test]
#[ignore = "requires INVENTORY_RECEIPT_TEST_MONGO_URI for a dedicated disposable replica set"]
async fn mongo_checkpoint_attests_only_committed_exact_line_history() {
    let (_, db, drop_database) = receipt_fixture().await;
    let store = Store::open(&db).await.unwrap();
    let sample = command(SCOPE, 11, "8");
    let stock = stock(sample, "NM-ENDPLATE");
    seed_waiting_endplates(&db, sample, &stock_key(&stock)).await;
    let selection = sample.selection();
    let issued = source(sample, &stock.item);
    let read = || store.receipt_checkpoint(selection, &issued);
    let read_timing = || store.receipt_timing(selection, &issued);
    let empty = read().await.unwrap();
    assert_eq!((empty.accepted, empty.sequence), (0, 0));
    assert!(matches!(
        read_timing().await.unwrap().history,
        ReceiptHistory::Complete(receipts) if receipts.is_empty()
    ));

    let lot = prepare_new(&store, sample, None, &stock).await;
    let mut session = store.session().await.unwrap();
    begin_snapshot(&mut session).await.unwrap();
    let Ok(Post::Created(original)) = store
        .apply_confirm(&mut session, lot.into(), &issued, &stock, ActorKind::User)
        .await
    else {
        panic!("expected a staged confirmation");
    };
    // The full write set exists in the transaction, but must be invisible.
    let during = read().await.unwrap();
    assert_eq!((during.accepted, during.sequence), (0, 0));
    assert!(matches!(
        read_timing().await.unwrap().history,
        ReceiptHistory::Complete(receipts) if receipts.is_empty()
    ));
    assert!(confirm_commit(&mut session).await.unwrap());
    let checkpoint = read().await.unwrap();
    assert_eq!((checkpoint.accepted, checkpoint.sequence), (8, 1));
    assert_eq!(checkpoint.binding.row.original.buy, 12);
    assert_eq!(checkpoint.binding.purchase, PURCHASE);
    let ReceiptHistory::Complete(legacy) = read_timing().await.unwrap().history else {
        panic!("expected committed legacy receipt");
    };
    assert_eq!(legacy.as_slice(), std::slice::from_ref(&original));
    assert!(original.effective_accepted_at.is_none());
    assert_eq!(
        store
            .post(lot.into(), &issued, &stock, ActorKind::User)
            .await,
        Ok(Post::Replay(original))
    );
    assert_eq!(
        store
            .post(
                Confirmation {
                    command: lot,
                    effective_accepted_at: Some(DateTime::from_millis(0)),
                },
                &issued,
                &stock,
                ActorKind::User
            )
            .await,
        Err(Failure::Rejected(Reject::IntentChanged)),
    );
    let replayed = read().await.unwrap();
    assert_eq!((replayed.accepted, replayed.sequence), (8, 1));
    assert_eq!(
        store
            .majority_read(RECEIPTS)
            .count_documents(doc! {"_id": receipt_key(lot), "outbox.pending": true})
            .await
            .unwrap(),
        1,
        "the checkpoint includes the committed lot before publication"
    );

    let foreign = Uuid::new_v4();
    let sibling = Item {
        sku: "NM-SCREW".into(),
        revision: None,
    };
    let revised = Item {
        sku: stock.item.sku.clone(),
        revision: Some("B".into()),
    };
    for evidence in [
        IssuedLine {
            actor: foreign,
            ..issued.clone()
        },
        IssuedLine {
            plan: foreign,
            ..issued.clone()
        },
        IssuedLine {
            ordered: 11,
            ..issued.clone()
        },
        IssuedLine {
            item: &sibling,
            ..issued.clone()
        },
        IssuedLine {
            item: &revised,
            ..issued.clone()
        },
        IssuedLine {
            unit: "KG",
            ..issued.clone()
        },
    ] {
        assert!(
            store
                .receipt_checkpoint(selection, &evidence)
                .await
                .is_err()
        );
    }
    // A competing issuance for this row is incompatible, not empty.
    let purchase = PurchaseLine {
        line: foreign,
        ..PURCHASE
    };
    assert!(matches!(
        store
            .receipt_checkpoint(
                Selection {
                    purchase,
                    ..selection
                },
                &IssuedLine { purchase, ..issued }
            )
            .await,
        Err(Failure::Rejected(Reject::InvalidState))
    ));

    // Simulate an incomplete restore in the disposable store, not a supported correction.
    db.collection::<Document>(RECEIPTS)
        .delete_one(doc! {"_id": receipt_key(lot)})
        .await
        .unwrap();
    assert!(matches!(
        read_timing().await,
        Err(Failure::Rejected(Reject::InvalidState))
    ));

    if drop_database {
        db.drop().await.unwrap();
    }
}

#[tokio::test]
#[ignore = "requires INVENTORY_RECEIPT_TEST_MONGO_URI for a dedicated disposable replica set"]
async fn mongo_timing_reports_the_bound_without_returning_a_partial_history() {
    let (_, db, drop_database) = receipt_fixture().await;
    let store = Store::open(&db).await.unwrap();
    let sample = command(SCOPE, 11, "1");
    let stock = stock(sample, "NM-ENDPLATE");
    seed_waiting_endplates(&db, sample, &stock_key(&stock)).await;
    db.collection::<Document>("material_plans")
        .update_one(
            doc! {"_id": sales_key(sample.sales)},
            doc! {"$set": {
                "plan.materials.0.requested": "59", "plan.materials.0.uncovered": "51",
            }},
        )
        .await
        .unwrap();
    let issued = IssuedLine {
        ordered: 51,
        ..source(sample, &stock.item)
    };
    let mut acknowledged = None;
    for expected in 1..=51 {
        let request = Preparation::new(sample.selection(), acknowledged, "1").unwrap();
        let Prepare::Created(intent) = store.prepare(request, &issued, &stock).await.unwrap()
        else {
            panic!("expected a new intent");
        };
        let Post::Created(saved) = store
            .post(intent.command.into(), &issued, &stock, ActorKind::User)
            .await
            .unwrap()
        else {
            panic!("expected a new receipt");
        };
        assert_eq!(saved.effect.line.sequence, expected);
        acknowledged = Some(intent.command.receipt_id);
        if expected < 50 {
            continue;
        }
        let timing = store
            .receipt_timing(sample.selection(), &issued)
            .await
            .unwrap();
        assert_eq!(timing.checkpoint.sequence, expected);
        assert_eq!(timing.checkpoint.accepted, expected);
        match timing.history {
            ReceiptHistory::Complete(receipts) => assert_eq!((expected, receipts.len()), (50, 50)),
            ReceiptHistory::LimitExceeded => assert_eq!(expected, 51),
        }
    }

    if drop_database {
        db.drop().await.unwrap();
    }
}
