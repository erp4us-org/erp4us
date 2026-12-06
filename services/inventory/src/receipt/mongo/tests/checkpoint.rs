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
    let empty = read().await.unwrap();
    assert_eq!((empty.accepted, empty.sequence), (0, 0));

    let lot = prepare_new(&store, sample, None, &stock).await;
    let mut session = store.session().await.unwrap();
    begin_snapshot(&mut session).await.unwrap();
    let Ok(Post::Created(original)) = store
        .apply_confirm(&mut session, lot, &issued, &stock, ActorKind::User)
        .await
    else {
        panic!("expected a staged confirmation");
    };
    // The full write set exists in the transaction, but must be invisible.
    let during = read().await.unwrap();
    assert_eq!((during.accepted, during.sequence), (0, 0));
    assert!(confirm_commit(&mut session).await.unwrap());
    let checkpoint = read().await.unwrap();
    assert_eq!((checkpoint.accepted, checkpoint.sequence), (8, 1));
    assert_eq!(checkpoint.binding.row.original.buy, 12);
    assert_eq!(checkpoint.binding.purchase, PURCHASE);
    assert_eq!(
        store.post(lot, &issued, &stock, ActorKind::User).await,
        Ok(Post::Replay(original))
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

    if drop_database {
        db.drop().await.unwrap();
    }
}
