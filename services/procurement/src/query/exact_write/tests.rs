use super::*;
use crate::{
    drafts,
    material_plan::tests::{headers as event_headers, read, sample},
    query::{
        ISSUE_PURCHASE_PERMISSION, READ_PURCHASE_PERMISSION, READ_RECEIPT_SOURCE_PERMISSION,
        exact_handoff::{
            Admission, InventoryBinding,
            peer::{InventoryPeer, Target},
        },
        exact_read::issued_order,
        receipt_source_tests::{
            ACTOR, AUDIENCE, ORG, PLAN, TENANT, auth, auth_with_foreign_permissions, headers,
        },
    },
    supplier_quotes::{
        self, Currency, Evidence,
        exact_order::{Offer, tests::orders},
        store::DraftView,
    },
    terms::Supplier,
};
use mongodb::Client;
use serde_json::{Value, json};
use std::{io::Read, path::Path};

impl Store {
    async fn register(
        &self,
        binding: InventoryBinding<'_>,
        subject: &str,
        wire: &erp4us_messaging::HeaderMap,
        body: &[u8],
    ) -> Result<(), StatusCode> {
        Admission {
            db: &self.db,
            guard: &self.guard,
        }
        .register(binding, subject, wire, body)
        .await
    }
}

fn timestamp(value: &str) -> Timestamp {
    value.parse().unwrap()
}

fn joined_bytes(path: &str) -> Value {
    serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap()
}

fn wire_headers(exchange: &Value) -> erp4us_messaging::HeaderMap {
    let mut headers = erp4us_messaging::HeaderMap::new();
    for (name, value) in exchange["headers"].as_object().unwrap() {
        headers.insert(name.as_str(), value.as_str().unwrap());
    }
    headers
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

async fn save_quote(store: &Store, scope: Scope, value: &Value) -> (Uuid, Offer) {
    let allocation = &value["allocation"];
    let conversion = &allocation["conversion"];
    let mut roles = json!({
        "article_id": conversion["article_id"], "tenant_id": scope.tenant_id,
        "organization_id": scope.organization_id, "revision": conversion["unit_roles_revision"],
        "stock": {"unit": conversion["stock_increment"]["unit"], "increment": conversion["stock_increment"]["value"]},
        "purchase": {"unit": conversion["purchase_increment"]["unit"], "increment": conversion["purchase_increment"]["value"],
                     "stock_per_unit": conversion["to"]["value"]},
    });
    if conversion["kind"] == "fixed-pack" {
        roles["purchase_pack_rule"] =
            json!({"rule_id": conversion["rule_id"], "revision": conversion["rule_revision"]});
    }
    let terms: supplier_quotes::Terms = serde_json::from_value(json!({
        "article_id": conversion["article_id"], "supplier_id": allocation["supplier_id"],
        "quote_reference": "OWNER-QUOTE", "quantity": allocation["ordered_purchase"],
        "unit_price": value["offer"]["tier"]["unit_price"],
    }))
    .unwrap();
    let supplier = Supplier {
        id: serde_json::from_value(allocation["supplier_id"].clone()).unwrap(),
        code: "SUP-1".into(),
        name: "Supplier One".into(),
    };
    let calculation = terms
        .calculate(
            Evidence::UnitRoles(serde_json::from_value(roles).unwrap()),
            supplier,
            supplier_quotes::Policy::HalfUp,
        )
        .unwrap();
    let id = serde_json::from_value(value["quote_id"].clone()).unwrap();
    store
        .quotes
        .insert(scope, id, ACTOR, calculation, None)
        .await
        .ok()
        .unwrap();
    (id, serde_json::from_value(value["offer"].clone()).unwrap())
}

#[tokio::test]
#[ignore = "requires a disposable MongoDB replica set, scoped broker and Inventory fixture exchange"]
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
    let exchange = joined_bytes(&std::env::var("ERP4US_EXACT_HANDOFF_FILE").unwrap());
    let subject = exchange["subject"].as_str().unwrap();
    let wire = wire_headers(&exchange);
    let original = exchange["body"].as_str().unwrap().as_bytes();
    let event: Value = serde_json::from_slice(original).unwrap();
    let uuid = |value: &Value| serde_json::from_value::<Uuid>(value.clone()).unwrap();
    let peer = InventoryPeer::new(
        u16::try_from(exchange["port"].as_u64().unwrap()).unwrap(),
        std::env::var("ERP4US_EXACT_TEST_PEER")
            .unwrap()
            .parse()
            .unwrap(),
    );
    let caller = std::env::var("ERP4US_EXACT_TEST_CALLER")
        .unwrap()
        .parse()
        .unwrap();
    let binding = InventoryBinding {
        scope,
        publisher: "erp4us.inventory",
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
    let review_grant = "procurement.approval.review";
    let budget_grant = "procurement.approval.budget";
    let review_grants = [
        READ_PERMISSION,
        review_grant,
        budget_grant,
        READ_PURCHASE_PERMISSION,
        ISSUE_PURCHASE_PERMISSION,
    ];
    let reviewer = auth(Uuid::from_u128(31), AUDIENCE, &review_grants);
    let budget = auth(Uuid::from_u128(32), AUDIENCE, &review_grants);
    let foreign_reviewer = auth_with_foreign_permissions(
        Uuid::from_u128(31),
        AUDIENCE,
        &review_grants,
        &review_grants,
    );
    let buyer = auth(ACTOR, AUDIENCE, &buyer_grants);
    let editor_with_approval = auth(ACTOR, AUDIENCE, &review_grants);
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
    let receiver = auth(
        Uuid::from_u128(503),
        AUDIENCE,
        &[READ_RECEIPT_SOURCE_PERMISSION],
    );
    let foreign_receiver = auth_with_foreign_permissions(
        Uuid::from_u128(503),
        AUDIENCE,
        &[],
        &[READ_RECEIPT_SOURCE_PERMISSION],
    );
    let now = timestamp("2026-11-28T08:00:00Z");
    let later = timestamp("2026-12-02T08:00:00Z");
    let policy_id = Uuid::new_v4();
    let make_policy = |currency: Currency, budget_at: &str| {
        Policy::parse_exact(&serde_json::to_vec(&json!({
        "schema_version": 1, "tenant_id": TENANT, "organization_id": ORG,
        "policy_id": policy_id, "revision": 1, "currency": currency.as_str(),
        "require_distinct_approvers": true,
        "stages": [{"key":"review","minimum_amount":"0.00"}, {"key":"budget","minimum_amount":budget_at}],
    })).unwrap(), currency).unwrap()
    };
    let policy = make_policy(Currency::EUR, "10.00");

    let fixtures = orders();
    let mut case = quote_from(&fixtures[0], 0);
    let mut kg = quote_from(&fixtures[0], 1);
    let mut second_supplier = quote_from(&fixtures[1], 0);
    second_supplier["allocation"]["supplier_id"] = fixtures[3]["supplier_id"].clone();
    let targets: Vec<_> = exchange["buys"]
        .as_array()
        .unwrap()
        .iter()
        .map(|allocation| Target {
            plan: uuid(&exchange["plan"]),
            allocation: uuid(allocation),
            order: uuid(&event["payload"]["orderId"]),
            line: uuid(&event["payload"]["lineId"]),
        })
        .collect();
    assert_eq!(targets.len(), 3);
    for (fixture, target) in [&mut case, &mut kg, &mut second_supplier]
        .into_iter()
        .zip(&targets)
    {
        fixture["allocation"]["plan_id"] = json!(target.plan);
        fixture["allocation"]["allocation_id"] = json!(target.allocation);
    }

    let legacy = drafts::Store::new(store.db.clone());
    let mut legacy_sample = sample();
    legacy_sample["payload"]["planId"] = json!(Uuid::new_v4());
    let legacy_event = read(&legacy_sample).unwrap();
    legacy.record(&legacy_event).await.unwrap();
    let mut on_legacy = event.clone();
    on_legacy["payload"]["planId"] = json!(legacy_event.plan.plan_id);
    assert_eq!(
        store
            .register(
                binding,
                subject,
                &wire,
                &serde_json::to_vec(&on_legacy).unwrap()
            )
            .await,
        Err(CONFLICT),
    );
    assert_eq!(
        peer.register_buy(&store, &caller, scope, targets[0]).await,
        Err(StatusCode::NOT_FOUND)
    );
    for (subject, headers) in [
        (subject.replace(".netted.v2", ".netted.v1"), wire.clone()),
        (subject.to_owned(), {
            let mut headers = wire.clone();
            headers.insert("Erp4us-Schema-Version", "2.0.1");
            headers
        }),
    ] {
        assert_eq!(
            store.register(binding, &subject, &headers, original).await,
            Err(INVALID)
        );
    }
    for denied in [
        InventoryBinding {
            publisher: "erp4us.sales",
            ..binding
        },
        InventoryBinding {
            scope: Scope {
                organization_id: Uuid::new_v4(),
                ..scope
            },
            ..binding
        },
    ] {
        assert_eq!(
            store.register(denied, subject, &wire, original).await,
            Err(StatusCode::FORBIDDEN),
        );
    }
    assert_eq!(
        peer.register_buy(
            &store,
            &caller,
            Scope {
                organization_id: Uuid::new_v4(),
                ..scope
            },
            targets[0]
        )
        .await,
        Err(StatusCode::FORBIDDEN)
    );
    let mut wrong_source = event.clone();
    wrong_source["sourceService"] = json!("erp4us.sales");
    assert_eq!(
        store
            .register(
                binding,
                subject,
                &event_headers(&wrong_source),
                &serde_json::to_vec(&wrong_source).unwrap(),
            )
            .await,
        Err(StatusCode::FORBIDDEN),
    );
    let mut unsupported = event.clone();
    unsupported["schemaVersion"] = json!("2.0.1");
    assert_eq!(
        store
            .register(
                binding,
                subject,
                &event_headers(&unsupported),
                &serde_json::to_vec(&unsupported).unwrap(),
            )
            .await,
        Err(INVALID),
    );
    let mut oversized = original.to_vec();
    oversized.resize(7 * 1024 + 1, b' ');
    assert_eq!(
        store.register(binding, subject, &wire, &oversized).await,
        Err(INVALID)
    );
    crate::consumer::tests::exercise_exact_broker(&legacy, &store.guard, scope).await;
    let plan_id = Uuid::parse_str(event["payload"]["planId"].as_str().unwrap()).unwrap();
    assert!(legacy.get(scope, plan_id).await.unwrap().is_none());
    assert_eq!(
        store
            .collection(INBOX)
            .count_documents(doc! {"schemaVersion": 2})
            .await
            .unwrap(),
        1,
        "original and replay produced one scoped receipt"
    );
    let (first, duplicate) = tokio::join!(
        store.register(binding, subject, &wire, original),
        store.register(binding, subject, &wire, original),
    );
    assert_eq!((first, duplicate), (Ok(()), Ok(())));

    let mut changed_plan = event.clone();
    changed_plan["payload"]["demandRows"][0]["netShortageStock"]["value"] = json!("3");
    assert_eq!(
        store
            .register(
                binding,
                subject,
                &wire,
                &serde_json::to_vec(&changed_plan).unwrap()
            )
            .await,
        Err(CONFLICT)
    );
    let mut moved_message = event.clone();
    moved_message["payload"]["planId"] = json!(Uuid::new_v4());
    assert_eq!(
        store
            .register(
                binding,
                subject,
                &wire,
                &serde_json::to_vec(&moved_message).unwrap()
            )
            .await,
        Err(CONFLICT)
    );
    let mut new_message = event.clone();
    new_message["messageId"] = json!(Uuid::new_v4());
    assert_eq!(
        store
            .register(
                binding,
                subject,
                &event_headers(&new_message),
                &serde_json::to_vec(&new_message).unwrap()
            )
            .await,
        Err(CONFLICT)
    );

    let mut results = Vec::new();
    for (index, (fixture, expected_amount, currency)) in [
        (&case, "0.11", Currency::EUR),
        (&kg, "100.00", Currency::EUR),
        (&second_supplier, "2.51", Currency::USD),
    ]
    .into_iter()
    .enumerate()
    {
        let policy = make_policy(currency, "10.00");
        let allocation: Allocation = serde_json::from_value(fixture["allocation"].clone()).unwrap();
        let requested = targets[index];
        let (quote_id, offer) = save_quote(&store, scope, fixture).await;
        let target = Command {
            command_id: Uuid::new_v4(),
            plan_id: allocation.plan_id,
            allocation_id: allocation.allocation_id,
            draft_id: Uuid::new_v4(),
            terms_revision: 1,
        };
        let selection = Selection {
            target,
            quote_id,
            offer_pin: offer.pin(),
        };
        assert_eq!(
            store.claim(&buyer, &local, selection, &policy, now).await,
            Err(StatusCode::NOT_FOUND)
        );
        peer.register_buy(&store, &caller, scope, requested)
            .await
            .unwrap();
        let original_quote = store
            .quotes
            .get(scope, quote_id, DraftView::ConfiguredUnits)
            .await
            .unwrap();
        assert_eq!(
            store.claim(&buyer, &local, selection, &policy, now).await,
            Err(INVALID)
        );
        store
            .quotes
            .bind_offer(scope, quote_id, offer.clone(), now)
            .await
            .unwrap();
        store
            .quotes
            .bind_offer(scope, quote_id, offer.clone(), now)
            .await
            .unwrap();
        assert_eq!(
            store
                .quotes
                .get(scope, quote_id, DraftView::ConfiguredUnits)
                .await
                .unwrap(),
            original_quote
        );
        peer.register_buy(&store, &caller, scope, requested)
            .await
            .unwrap();
        let command = Command {
            command_id: Uuid::new_v4(),
            ..target
        };
        if results.is_empty() {
            let mut changed_offer = fixture["offer"].clone();
            changed_offer["offer_revision"] = json!(2);
            let changed_offer: Offer = serde_json::from_value(changed_offer).unwrap();
            assert!(matches!(
                store
                    .quotes
                    .bind_offer(scope, quote_id, changed_offer.clone(), now)
                    .await,
                Err(supplier_quotes::Failure::Conflict)
            ));
            assert_eq!(
                store
                    .claim(
                        &buyer,
                        &local,
                        Selection {
                            offer_pin: changed_offer.pin(),
                            ..selection
                        },
                        &policy,
                        now
                    )
                    .await,
                Err(INVALID)
            );
            assert_eq!(
                store.claim(&buyer, &local, selection, &policy, later).await,
                Err(INVALID)
            );

            let foreign_scope = Scope {
                organization_id: Uuid::new_v4(),
                ..scope
            };
            let mut foreign_fixture = fixture.clone();
            foreign_fixture["quote_id"] = json!(Uuid::new_v4());
            let (foreign_quote, foreign_offer) =
                save_quote(&store, foreign_scope, &foreign_fixture).await;
            store
                .quotes
                .bind_offer(foreign_scope, foreign_quote, foreign_offer, now)
                .await
                .unwrap();
            assert_eq!(
                store
                    .claim(
                        &buyer,
                        &local,
                        Selection {
                            quote_id: foreign_quote,
                            ..selection
                        },
                        &policy,
                        now
                    )
                    .await,
                Err(StatusCode::NOT_FOUND)
            );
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

            let original = peer.read(&caller, scope, requested).await.unwrap();
            assert_eq!(original, allocation);
            let mut changed = serde_json::to_value(&original).unwrap();
            changed["supplier_id"] = json!(Uuid::new_v4());
            assert_eq!(
                store
                    .save_buy(scope, requested, serde_json::from_value(changed).unwrap())
                    .await,
                Err(CONFLICT)
            );
            let mut wrong_pin = serde_json::to_value(&original).unwrap();
            wrong_pin["conversion"]["unit_roles_revision"] = json!(17);
            assert_eq!(
                store
                    .save_buy(scope, requested, serde_json::from_value(wrong_pin).unwrap())
                    .await,
                Err(INVALID)
            );
            assert_eq!(
                store
                    .save_buy(
                        scope,
                        Target {
                            line: Uuid::new_v4(),
                            ..requested
                        },
                        original
                    )
                    .await,
                Err(INVALID)
            );
            assert_eq!(
                peer.register_buy(
                    &store,
                    &caller,
                    scope,
                    Target {
                        plan: Uuid::new_v4(),
                        ..requested
                    }
                )
                .await,
                Err(UNAVAILABLE)
            );

            assert_eq!(
                store.claim(&issuer, &local, selection, &policy, now).await,
                Err(StatusCode::FORBIDDEN)
            );
            for outside in [headers(PLAN, ORG), headers(TENANT, PLAN)] {
                assert_eq!(
                    store.claim(&buyer, &outside, selection, &policy, now).await,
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
                    store
                        .claim(&foreign_buyer, &outside, selection, &policy, now)
                        .await,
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
                ("ordered_purchase", json!({"unit":"CASE","value":"3"})),
            ] {
                let mut quote_fixture = fixture.clone();
                quote_fixture["quote_id"] = json!(Uuid::new_v4());
                quote_fixture["allocation"][field] = wrong;
                let (bad_quote, offer) = save_quote(&store, scope, &quote_fixture).await;
                store
                    .quotes
                    .bind_offer(scope, bad_quote, offer, now)
                    .await
                    .unwrap();
                assert_eq!(
                    store
                        .claim(
                            &buyer,
                            &local,
                            Selection {
                                quote_id: bad_quote,
                                ..selection
                            },
                            &policy,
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
            store.claim(&buyer, &local, selection, &policy, now),
            store.claim(&buyer, &local, selection, &policy, now),
        );
        assert_eq!(first, Ok(target.draft_id));
        assert_eq!(retry, first);
        assert_eq!(
            store.claim(&buyer, &local, rival, &policy, now).await,
            Err(CONFLICT)
        );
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
                    &policy,
                    now
                )
                .await,
            Err(CONFLICT)
        );

        let stage = |key: &str| Intent {
            command_id: Uuid::new_v4(),
            terms_revision: 1,
            policy_id,
            policy_revision: 1,
            stage_key: key.into(),
        };
        let first = stage("review");
        let second = stage("budget");
        let stale_intent = Intent {
            terms_revision: 2,
            ..first.clone()
        };
        assert_eq!(
            store
                .approve(&reviewer, &local, target, stale_intent, &policy, now)
                .await,
            Err(CONFLICT)
        );
        let other_allocation = Command {
            allocation_id: Uuid::new_v4(),
            ..target
        };
        assert_eq!(
            store
                .approve(
                    &reviewer,
                    &local,
                    other_allocation,
                    first.clone(),
                    &policy,
                    now
                )
                .await,
            Err(CONFLICT)
        );
        assert_eq!(
            store
                .issue(&issuer, &local, command, &policy, now)
                .await
                .unwrap_err(),
            CONFLICT
        );
        assert_eq!(
            store
                .approve(&reviewer, &local, target, second.clone(), &policy, now)
                .await,
            Err(CONFLICT)
        );
        assert_eq!(
            store
                .approve(
                    &editor_with_approval,
                    &local,
                    target,
                    first.clone(),
                    &policy,
                    now
                )
                .await,
            Err(StatusCode::FORBIDDEN)
        );
        assert_eq!(
            store
                .approve(&issuer, &local, target, first.clone(), &policy, now)
                .await,
            Err(StatusCode::FORBIDDEN)
        );
        for outside in [headers(PLAN, ORG), headers(TENANT, PLAN)] {
            assert_eq!(
                store
                    .approve(
                        &foreign_reviewer,
                        &outside,
                        target,
                        first.clone(),
                        &policy,
                        now
                    )
                    .await,
                Err(StatusCode::NOT_FOUND)
            );
        }
        let first_result = store
            .approve(&reviewer, &local, target, first.clone(), &policy, now)
            .await
            .unwrap();
        let first_view = serde_json::to_value(&first_result).unwrap();
        assert_eq!(first_view["proposal_id"], json!(target.draft_id));
        assert_eq!(first_view["plan_id"], json!(target.plan_id));
        assert_eq!(first_view["total"], expected_amount);
        assert_eq!(first_view["currency"], currency.as_str());
        assert_eq!(
            store
                .approve(&reviewer, &local, target, first.clone(), &policy, now)
                .await,
            Ok(first_result.clone())
        );
        assert_eq!(
            store
                .approve(&budget, &local, target, first.clone(), &policy, now)
                .await,
            Err(CONFLICT)
        );
        if expected_amount == "100.00" {
            assert_eq!(first_view["state"], "pending");
            assert_eq!(
                store
                    .issue(&issuer, &local, command, &policy, now)
                    .await
                    .unwrap_err(),
                CONFLICT
            );
            assert_eq!(
                store
                    .approve(&reviewer, &local, target, second.clone(), &policy, now)
                    .await,
                Err(StatusCode::FORBIDDEN)
            );
            let completed = store
                .approve(&budget, &local, target, second, &policy, now)
                .await
                .unwrap();
            assert_eq!(
                serde_json::to_value(completed).unwrap()["state"],
                "approved"
            );
            assert_eq!(
                store
                    .approve(&reviewer, &local, target, first.clone(), &policy, later)
                    .await,
                Ok(first_result)
            );
        } else {
            assert_eq!(first_view["state"], "approved");
        }
        for excluded in [&editor_with_approval, &reviewer] {
            assert_eq!(
                store
                    .issue(excluded, &local, command, &policy, now)
                    .await
                    .unwrap_err(),
                StatusCode::FORBIDDEN
            );
        }

        if results.is_empty() {
            let changed_policy = make_policy(currency, "20.00");
            assert_eq!(
                store
                    .issue(&issuer, &local, command, &changed_policy, now)
                    .await
                    .unwrap_err(),
                CONFLICT
            );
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
            for (path, wrong) in [
                ("exact_offer.offer_revision", bson::Bson::Int32(2)),
                (
                    "exact_offer.tier.unit_price.amount",
                    bson::Bson::String("0.46".into()),
                ),
                (
                    "exact_offer.tier.unit_price.currency",
                    bson::Bson::String("USD".into()),
                ),
            ] {
                let filter = doc! {"draft.draft_id": quote_id.to_string()};
                store
                    .collection("configured_supplier_quote_drafts")
                    .update_one(filter.clone(), doc! {"$set": {path: wrong}})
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
                    .collection("configured_supplier_quote_drafts")
                    .update_one(
                        filter,
                        doc! {"$set": {"exact_offer": bson::to_document(&offer).unwrap()}},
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

        if currency == Currency::USD {
            let eur_only = make_policy(Currency::EUR, "10.00");
            assert_eq!(
                store
                    .issue(&issuer, &local, command, &eur_only, now)
                    .await
                    .unwrap_err(),
                CONFLICT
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
            json!({"amount":expected_amount, "currency":currency.as_str()})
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
    store
        .collection("configured_supplier_quote_drafts")
        .delete_many(doc! {})
        .await
        .unwrap();
    drop(store);
    let restarted = connect().await;
    let mut replay_headers = wire;
    replay_headers.insert(
        "Nats-Msg-Id",
        format!("replay-1-{}", event["messageId"].as_str().unwrap()),
    );
    assert_eq!(
        restarted
            .register(binding, subject, &replay_headers, original)
            .await,
        Ok(())
    );
    for request in targets {
        peer.register_buy(&restarted, &caller, scope, request)
            .await
            .unwrap();
    }
    let mut issued = Vec::new();
    for (selection, winner, expected) in results {
        assert_eq!(
            restarted
                .claim(&buyer, &local, selection, &policy, later)
                .await,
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
        let source = receiving::receipt_source(&restarted.db, &receiver, &local, id)
            .await
            .unwrap();
        assert_eq!(
            serde_json::to_value(source).unwrap(),
            serde_json::to_value(stored.receipt_source().unwrap()).unwrap()
        );
        let mut participants = vec![ACTOR, Uuid::from_u128(22), Uuid::from_u128(31)];
        if expected["document_net"]["amount"] == "100.00" {
            participants.push(Uuid::from_u128(32));
        }
        for participant in participants {
            let excluded = auth(participant, AUDIENCE, &[READ_RECEIPT_SOURCE_PERMISSION]);
            assert_eq!(
                receiving::receipt_source(&restarted.db, &excluded, &local, id)
                    .await
                    .unwrap_err(),
                StatusCode::FORBIDDEN
            );
        }
        assert_eq!(serde_json::to_value(stored).unwrap(), expected);
        for outside in [headers(PLAN, ORG), headers(TENANT, PLAN)] {
            assert_eq!(
                issued_order(&restarted.db, ORDERS, &foreign_issuer, &outside, id)
                    .await
                    .unwrap_err(),
                StatusCode::NOT_FOUND
            );
            assert_eq!(
                receiving::receipt_source(&restarted.db, &receiver, &outside, id)
                    .await
                    .unwrap_err(),
                StatusCode::FORBIDDEN
            );
            assert_eq!(
                receiving::receipt_source(&restarted.db, &foreign_receiver, &outside, id)
                    .await
                    .unwrap_err(),
                StatusCode::NOT_FOUND
            );
        }
        assert_eq!(
            receiving::receipt_source(&restarted.db, &issuer, &local, id)
                .await
                .unwrap_err(),
            StatusCode::FORBIDDEN
        );
        if issued.is_empty() {
            check_receipt_audit(&restarted, &receiver, &local, id.parse().unwrap(), scope).await;
        }
        issued.push(json!({"order": id, "line": expected["lines"][0]["purchase_line_id"]}));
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
    for collection in [DRAFTS, INBOX] {
        assert_eq!(
            restarted
                .collection(collection)
                .count_documents(doc! {"schemaVersion": 2})
                .await
                .unwrap(),
            1
        );
    }
    serve_receipt_source(restarted.db, &issued).await;
    let db = Client::with_uri_str(&uri)
        .await
        .unwrap()
        .default_database()
        .unwrap();
    observation::joined::observe(&db, &uri, scope, uuid(&event["payload"]["planId"]), &issued)
        .await;
}

async fn check_receipt_audit(
    store: &Store,
    receiver: &Auth,
    headers: &HeaderMap,
    id: Uuid,
    scope: Scope,
) {
    let records = store.collection(ORDERS);
    let key = doc! {"_id": order_key(erp4us_identity::Scope {
        tenant: scope.tenant_id, organization: scope.organization_id, actor: ACTOR,
    }, id)};
    let original = records.find_one(key.clone()).await.unwrap().unwrap();
    for corruption in [
        doc! {"issuedOrder.policy_revision": 2},
        doc! {"decisions": []},
    ] {
        records
            .update_one(key.clone(), doc! {"$set": corruption})
            .await
            .unwrap();
        assert_eq!(
            receiving::receipt_source(&store.db, receiver, headers, &id.to_string())
                .await
                .unwrap_err(),
            UNAVAILABLE
        );
        records
            .replace_one(key.clone(), original.clone())
            .await
            .unwrap();
    }
}

async fn serve_receipt_source(db: Database, issued: &[Value]) {
    use axum::{
        Router,
        extract::Path as RoutePath,
        http::{HeaderValue, header},
        response::IntoResponse,
        routing::get,
    };
    let handoff = std::env::var("ERP4US_EXACT_HANDOFF_FILE").unwrap();
    let folder = Path::new(&handoff).parent().unwrap();
    let auth = Auth::load(
        folder
            .join("receipt-procurement-policy.json")
            .to_str()
            .unwrap(),
        folder.join("issuer-jwks.json").to_str().unwrap(),
    )
    .unwrap();
    let server = Router::new().route(
        "/v3/procurement/purchase-orders/{order}/receipt-source",
        get(
            move |RoutePath(order): RoutePath<String>, headers: HeaderMap| {
                let db = db.clone();
                let auth = auth.clone();
                async move {
                    let mut response = receiving::receipt_source(&db, &auth, &headers, &order)
                        .await
                        .map(axum::Json)
                        .into_response();
                    response
                        .headers_mut()
                        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
                    response
                }
            },
        ),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let mut tasks = tokio::task::JoinSet::new();
    tasks.spawn(async move { axum::serve(listener, server).await.unwrap() });
    let metadata = folder.join("receipt-owner.json");
    let pending = metadata.with_extension("tmp");
    std::fs::write(
        &pending,
        serde_json::to_vec(&json!({"port": port, "issued": issued})).unwrap(),
    )
    .unwrap();
    std::fs::rename(pending, metadata).unwrap();
    tokio::task::spawn_blocking(|| {
        assert_eq!(std::io::stdin().read(&mut [0]).unwrap(), 0);
    })
    .await
    .unwrap();
    tasks.shutdown().await;
}
