use super::*;
use crate::{
    drafts,
    material_plan::tests::{read, sample},
    query::{
        ISSUE_PURCHASE_PERMISSION, READ_PURCHASE_PERMISSION,
        exact_read::issued_order,
        receipt_source_tests::{
            ACTOR, AUDIENCE, ORG, PLAN, TENANT, auth, auth_with_foreign_permissions, headers,
        },
    },
    supplier_quotes::{Currency, exact_order::tests::orders},
};
use mongodb::Client;
use serde_json::{Value, json};

fn timestamp(value: &str) -> Timestamp {
    value.parse().unwrap()
}

fn quote_from(document: &Value, line: usize) -> Value {
    let line = &document["lines"][line];
    json!({
        "quote_id": Uuid::new_v4(),
        "allocation": {
            "plan_id": document["plan_id"], "allocation_id": line["allocation_id"],
            "demand_id": line["demand_id"], "supplier_id": document["supplier_id"],
            "sku": line["sku"], "revision": line["revision"],
            "ordered_purchase": line["ordered_purchase"], "ordered_stock": line["ordered_stock"],
            "conversion": line["conversion"],
        },
        "offer": line["selected_offer"],
    })
}

async fn save_quote(store: &Store, scope: Scope, value: &Value) -> SyntheticQuote {
    let quote: SyntheticQuote = serde_json::from_value(value.clone()).unwrap();
    store
        .collection(QUOTES)
        .insert_one(doc! {
            "_id": scoped(scope, quote.quote_id), "quote": bson::to_document(&quote).unwrap(),
        })
        .await
        .unwrap();
    quote
}

#[tokio::test]
#[ignore = "requires a disposable MongoDB replica set"]
async fn mongo_claims_and_issues_exact_allocations_once() {
    let uri = std::env::var("PROCUREMENT_LIFECYCLE_TEST_MONGO_URI").unwrap();
    let connect = || async {
        Store::open(
            Client::with_uri_str(&uri)
                .await
                .unwrap()
                .default_database()
                .unwrap(),
        )
        .await
        .unwrap()
    };
    let store = connect().await;
    let scope = Scope {
        tenant_id: TENANT.parse().unwrap(),
        organization_id: ORG.parse().unwrap(),
    };
    let local = headers(TENANT, ORG);
    let buyer_grants = [
        READ_PERMISSION,
        WRITE_TERMS_PERMISSION,
        READ_QUOTES,
        ARTICLE_READ,
        ROLES_READ,
        READ_PARTNERS_PERMISSION,
    ];
    let buyer = auth(ACTOR, AUDIENCE, &buyer_grants);
    let foreign_buyer = auth_with_foreign_permissions(ACTOR, AUDIENCE, &[], &buyer_grants);
    let foreign_issuer = auth_with_foreign_permissions(
        Uuid::from_u128(22),
        AUDIENCE,
        &[],
        &[READ_PURCHASE_PERMISSION, ISSUE_PURCHASE_PERMISSION],
    );
    let issuer = auth(
        Uuid::from_u128(22),
        AUDIENCE,
        &[READ_PURCHASE_PERMISSION, ISSUE_PURCHASE_PERMISSION],
    );
    let changed_actor = auth(
        Uuid::from_u128(23),
        AUDIENCE,
        &[READ_PURCHASE_PERMISSION, ISSUE_PURCHASE_PERMISSION],
    );
    let now = timestamp("2026-11-28T08:00:00Z");
    let later = timestamp("2026-12-02T08:00:00Z");
    let policy_id = Uuid::new_v4();
    let make_policy = |currency: Currency| {
        Policy::parse_exact(&serde_json::to_vec(&json!({
        "schema_version": 1, "tenant_id": TENANT, "organization_id": ORG,
        "policy_id": policy_id, "revision": 1, "currency": currency.code(),
        "require_distinct_approvers": true,
        "stages": [{"key":"review","minimum_amount":"0.00"}, {"key":"budget","minimum_amount":"10.00"}],
    })).unwrap(), currency).unwrap()
    };
    let policy = make_policy(Currency::Eur);

    let fixtures = orders();
    let case = quote_from(&fixtures[0], 0);
    let kg = quote_from(&fixtures[0], 1);
    let mut second_supplier = case.clone();
    second_supplier["quote_id"] = json!(Uuid::new_v4());
    second_supplier["allocation"]["allocation_id"] = json!(Uuid::new_v4());
    second_supplier["allocation"]["supplier_id"] = json!(Uuid::new_v4());
    second_supplier["offer"]["offer_id"] = json!(Uuid::new_v4());
    second_supplier["offer"]["tier"]["tier_id"] = json!(Uuid::new_v4());
    second_supplier["offer"]["tier"]["unit_price"]["currency"] = json!("USD");

    let legacy = drafts::Store::new(store.db.clone());
    let mut legacy_sample = sample();
    legacy_sample["payload"]["planId"] = json!(Uuid::new_v4());
    let legacy_event = read(&legacy_sample).unwrap();
    legacy.record(&legacy_event).await.unwrap();
    let mut on_legacy = case["allocation"].clone();
    on_legacy["plan_id"] = json!(legacy_event.plan.plan_id);
    assert_eq!(
        store
            .admit(scope, &serde_json::from_value(on_legacy).unwrap())
            .await,
        Err(CONFLICT),
    );

    let mut results = Vec::new();
    for (fixture, expected_amount, currency) in [
        (&case, "0.11", Currency::Eur),
        (&kg, "100.00", Currency::Eur),
        (&second_supplier, "0.11", Currency::Usd),
    ] {
        let policy = make_policy(currency);
        let allocation: Allocation = serde_json::from_value(fixture["allocation"].clone()).unwrap();
        store.admit(scope, &allocation).await.unwrap();
        store.admit(scope, &allocation).await.unwrap();
        let quote = save_quote(&store, scope, fixture).await;
        let target = Command {
            command_id: Uuid::new_v4(),
            plan_id: allocation.plan_id,
            allocation_id: allocation.allocation_id,
            draft_id: Uuid::new_v4(),
            terms_revision: 1,
        };
        let selection = Selection {
            target,
            quote_id: quote.quote_id,
        };
        let command = Command {
            command_id: Uuid::new_v4(),
            ..target
        };
        if results.is_empty() {
            legacy_sample["payload"]["planId"] = json!(allocation.plan_id);
            legacy_sample["messageId"] = json!(Uuid::new_v4());
            assert_eq!(
                legacy.record(&read(&legacy_sample).unwrap()).await,
                Err(drafts::Failure::ConflictingPlan)
            );
            assert!(
                legacy
                    .get(scope, allocation.plan_id)
                    .await
                    .unwrap()
                    .is_none()
            );
            assert!(
                legacy
                    .get(scope, legacy_event.plan.plan_id)
                    .await
                    .unwrap()
                    .is_some()
            );

            let mut changed = fixture["allocation"].clone();
            changed["supplier_id"] = json!(Uuid::new_v4());
            assert_eq!(
                store
                    .admit(scope, &serde_json::from_value(changed).unwrap())
                    .await,
                Err(CONFLICT)
            );
            let mut moved = fixture["allocation"].clone();
            moved["plan_id"] = json!(Uuid::new_v4());
            let moved: Allocation = serde_json::from_value(moved).unwrap();
            assert_eq!(store.admit(scope, &moved).await, Err(CONFLICT));
            assert!(
                store
                    .collection(DRAFTS)
                    .find_one(doc! {"_id": scoped_plan(scope, moved.plan_id)})
                    .await
                    .unwrap()
                    .is_none()
            );

            assert_eq!(
                store.claim(&issuer, &local, selection, now).await,
                Err(StatusCode::FORBIDDEN)
            );
            for outside in [headers(PLAN, ORG), headers(TENANT, PLAN)] {
                assert_eq!(
                    store.claim(&buyer, &outside, selection, now).await,
                    Err(StatusCode::FORBIDDEN)
                );
                assert_eq!(
                    store
                        .issue(&issuer, &outside, command, &policy, now)
                        .await
                        .unwrap_err(),
                    StatusCode::FORBIDDEN
                );
                assert_eq!(
                    store.claim(&foreign_buyer, &outside, selection, now).await,
                    Err(StatusCode::NOT_FOUND)
                );
                assert_eq!(
                    store
                        .issue(&foreign_issuer, &outside, command, &policy, now)
                        .await
                        .unwrap_err(),
                    StatusCode::NOT_FOUND
                );
            }
            assert_eq!(
                store
                    .issue(&issuer, &local, command, &policy, now)
                    .await
                    .unwrap_err(),
                StatusCode::NOT_FOUND
            );

            for (field, wrong) in [
                ("supplier_id", json!(Uuid::new_v4())),
                ("ordered_purchase", json!({"unit":"EA","value":"2"})),
            ] {
                let mut quote_fixture = fixture.clone();
                quote_fixture["quote_id"] = json!(Uuid::new_v4());
                quote_fixture["allocation"][field] = wrong;
                let bad_quote = save_quote(&store, scope, &quote_fixture).await;
                assert_eq!(
                    store
                        .claim(
                            &buyer,
                            &local,
                            Selection {
                                quote_id: bad_quote.quote_id,
                                ..selection
                            },
                            now
                        )
                        .await,
                    Err(INVALID)
                );
            }
        }

        let rival = Selection {
            target: Command {
                command_id: Uuid::new_v4(),
                draft_id: Uuid::new_v4(),
                ..target
            },
            ..selection
        };
        // The authorized retry can race a response loss and must get the same draft.
        let (first, retry) = tokio::join!(
            store.claim(&buyer, &local, selection, now),
            store.claim(&buyer, &local, selection, now),
        );
        assert_eq!(first, Ok(target.draft_id));
        assert_eq!(retry, first);
        assert_eq!(store.claim(&buyer, &local, rival, now).await, Err(CONFLICT));
        assert_eq!(
            store
                .claim(
                    &buyer,
                    &local,
                    Selection {
                        target: Command {
                            command_id: target.command_id,
                            ..rival.target
                        },
                        ..rival
                    },
                    now
                )
                .await,
            Err(CONFLICT)
        );

        let mut decisions = vec![json!({"stage":"review","actor":Uuid::from_u128(31)})];
        if expected_amount == "100.00" {
            decisions.push(json!({"stage":"budget","actor":Uuid::from_u128(32)}));
        }
        let approved = json!({
            "draft_id": target.draft_id, "terms_revision": 1, "quote": quote,
            "editor": ACTOR, "policy_id": policy_id, "policy_revision": 1,
            "policy_snapshot": policy.snapshot(), "decisions": decisions,
        });
        store.collection(TERMS).insert_one(doc! {
            "_id": scoped(scope, target.draft_id), "approval": bson::to_document(&approved).unwrap(),
        }).await.unwrap();

        if results.is_empty() {
            assert_eq!(
                store
                    .issue(&buyer, &local, command, &policy, now)
                    .await
                    .unwrap_err(),
                StatusCode::FORBIDDEN
            );
            assert_eq!(
                store
                    .issue(&issuer, &local, command, &policy, later)
                    .await
                    .unwrap_err(),
                INVALID
            );
            let terms_key = doc! {"_id": scoped(scope, target.draft_id)};
            let mut self_approval = approved.clone();
            self_approval["decisions"][0]["actor"] = json!(ACTOR);
            store
                .collection(TERMS)
                .update_one(
                    terms_key.clone(),
                    doc! {
                        "$set": {"approval": bson::to_document(&self_approval).unwrap()},
                    },
                )
                .await
                .unwrap();
            assert_eq!(
                store
                    .issue(&issuer, &local, command, &policy, now)
                    .await
                    .unwrap_err(),
                INVALID
            );
            store
                .collection(TERMS)
                .update_one(
                    terms_key,
                    doc! {
                        "$set": {"approval": bson::to_document(&approved).unwrap()},
                    },
                )
                .await
                .unwrap();
            for (field, wrong) in [("amount", "0.46"), ("currency", "USD")] {
                let path = format!("quote.offer.tier.unit_price.{field}");
                store
                    .collection(QUOTES)
                    .update_one(
                        doc! {"_id": scoped(scope, quote.quote_id)},
                        doc! {"$set": {path: wrong}},
                    )
                    .await
                    .unwrap();
                assert_eq!(
                    store
                        .issue(&issuer, &local, command, &policy, now)
                        .await
                        .unwrap_err(),
                    INVALID
                );
                store
                    .collection(QUOTES)
                    .update_one(
                        doc! {"_id": scoped(scope, quote.quote_id)},
                        doc! {"$set": {"quote": bson::to_document(&quote).unwrap()}},
                    )
                    .await
                    .unwrap();
            }
            assert_eq!(
                store
                    .collection(ORDERS)
                    .count_documents(doc! {})
                    .await
                    .unwrap(),
                0
            );
        }

        if currency == Currency::Usd {
            let eur_only = make_policy(Currency::Eur);
            assert_eq!(
                store
                    .issue(&issuer, &local, command, &eur_only, now)
                    .await
                    .unwrap_err(),
                INVALID
            );
        }
        let different_issue = Command {
            command_id: Uuid::new_v4(),
            ..command
        };
        let (issued, competing) = tokio::join!(
            store.issue(&issuer, &local, command, &policy, now),
            store.issue(&issuer, &local, different_issue, &policy, now),
        );
        let (winner, order) = match (issued, competing) {
            (Ok(order), Err(CONFLICT)) => (command, order),
            (Err(CONFLICT), Ok(order)) => (different_issue, order),
            other => panic!("expected exactly one committed issuance: {other:?}"),
        };
        let verified = serde_json::to_value(&order).unwrap();
        assert_eq!(
            verified["document_net"],
            json!({"amount":expected_amount, "currency":currency.code()})
        );
        assert_eq!(
            verified["supplier_id"],
            fixture["allocation"]["supplier_id"]
        );
        for field in [
            "demand_id",
            "allocation_id",
            "ordered_purchase",
            "ordered_stock",
            "conversion",
        ] {
            assert_eq!(verified["lines"][0][field], fixture["allocation"][field]);
        }
        assert_eq!(verified["lines"][0]["selected_offer"], fixture["offer"]);
        if expected_amount == "0.11" {
            assert_eq!(
                verified["lines"][0]["unrounded_net"],
                json!({"numerator":"27","denominator":"250"})
            );
        }
        results.push((selection, winner, verified));
    }

    // Drop the reply and reopen the same database with a fresh owner/client.
    // Replays must precede any current quote or validity lookup.
    store.collection(QUOTES).delete_many(doc! {}).await.unwrap();
    drop(store);
    let restarted = connect().await;
    for (selection, winner, expected) in results {
        assert_eq!(
            restarted.claim(&buyer, &local, selection, later).await,
            Ok(winner.draft_id)
        );
        assert_eq!(
            restarted
                .issue(&changed_actor, &local, winner, &policy, later)
                .await
                .unwrap_err(),
            CONFLICT
        );
        let changed = Command {
            terms_revision: 2,
            ..winner
        };
        assert_eq!(
            restarted
                .issue(&issuer, &local, changed, &policy, later)
                .await
                .unwrap_err(),
            CONFLICT
        );
        let replay = restarted
            .issue(&issuer, &local, winner, &policy, later)
            .await
            .unwrap();
        assert_eq!(serde_json::to_value(replay).unwrap(), expected);
        let id = expected["purchase_order_id"].as_str().unwrap();
        let stored = issued_order(&restarted.db, ORDERS, &issuer, &local, id)
            .await
            .unwrap();
        assert_eq!(serde_json::to_value(stored).unwrap(), expected);
        for outside in [headers(PLAN, ORG), headers(TENANT, PLAN)] {
            assert_eq!(
                issued_order(&restarted.db, ORDERS, &foreign_issuer, &outside, id)
                    .await
                    .unwrap_err(),
                StatusCode::NOT_FOUND
            );
        }
    }
    for collection in [ALLOCATIONS, CLAIMS, ORDERS] {
        assert_eq!(
            restarted
                .collection(collection)
                .count_documents(doc! {})
                .await
                .unwrap(),
            3
        );
    }
}
