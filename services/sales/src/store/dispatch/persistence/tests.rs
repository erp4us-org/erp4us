use super::*;
use crate::store::{
    Confirm, ConfirmOrder, Insert,
    dispatch::{
        http,
        tests::{fixture, new_dispatch, six},
    },
};
use mongodb::{
    Client, bson,
    options::{ClientOptions, ServerAddress},
};
use serde_json::{Value, json};

pub(super) mod joined;
mod numbers;
pub(super) mod posting;

const OTHER: Uuid = Uuid::from_u128(100);
const DB_PREFIX: &str = "sales_dispatch_test_";
const REPLICA_SET: &str = "fixture";

fn accepted(order: &SavedOrder, request: Request, terms: VerifiedShipComplete) -> Accepted {
    let mut dispatch = new_dispatch(order, request, terms);
    dispatch.id = Uuid::new_v4();
    Accepted::new(
        dispatch,
        Stamp {
            message_id: Uuid::new_v4(),
            requested_at: OffsetDateTime::UNIX_EPOCH,
            actor_kind: ActorKind::User,
        },
    )
    .unwrap()
}

#[test]
fn one_versioned_record_round_trips_the_intent_and_original_command_bytes() {
    let (order, request, terms) = fixture();
    let saved = accepted(&order, request, terms);
    let row = saved.record();
    let wire = bson::to_vec(&row).unwrap();
    let stored: Document = bson::from_slice(&wire).unwrap();
    let outbox = stored.get_document("outbox").unwrap();
    assert!(outbox.get_bool("pending").unwrap());
    assert_eq!(
        outbox.get_binary_generic("body").unwrap(),
        &saved.command_body
    );
    assert_eq!(Accepted::read(&stored), Some(saved));

    // A change to the service build must not produce new outbox bytes on retry.
    let mut prior_version = stored;
    let body = prior_version
        .get_document_mut("outbox")
        .unwrap()
        .get_binary_generic_mut("body")
        .unwrap();
    let prior = std::str::from_utf8(body).unwrap().replace(
        concat!("\"serviceVersion\":\"", env!("CARGO_PKG_VERSION"), "\""),
        "\"serviceVersion\":\"1.2.3\"",
    );
    assert_ne!(body.as_slice(), prior.as_bytes());
    *body = prior.into_bytes();
    assert_eq!(
        Accepted::read(&prior_version).unwrap().record(),
        prior_version
    );
}

#[test]
fn replay_fails_closed_when_the_scoped_intent_and_outbox_disagree() {
    let (order, request, terms) = fixture();
    let saved = accepted(&order, request, terms);
    let row = saved.record();
    for change in [
        doc! { "schema_version": 2 },
        doc! { "tenant_id": OTHER.to_string() },
        doc! { "organization_id": OTHER.to_string() },
        doc! { "line_id": OTHER.to_string() },
        doc! { "actor_id": OTHER.to_string() },
        doc! { "confirmation_event_id": OTHER.to_string() },
        doc! { "pieces": "6" },
        doc! { "unit": "KG" },
        doc! { "outbox": { "pending": true } },
        doc! { "shipped": true },
    ] {
        let mut damaged = row.clone();
        damaged.extend(change.clone());
        assert!(Accepted::read(&damaged).is_none(), "{change:?}");
    }

    let body = std::str::from_utf8(&saved.command_body).unwrap();
    let envelope: Value = serde_json::from_str(body).unwrap();
    for (field, value) in [
        ("messageId", json!(request.command_id)),
        ("sourceService", json!("erp4us.inventory")),
        ("correlationId", json!(OTHER)),
    ] {
        let old = format!("\"{field}\":{}", envelope[field]);
        assert!(body.contains(&old));
        let mut damaged = row.clone();
        *damaged
            .get_document_mut("outbox")
            .unwrap()
            .get_binary_generic_mut("body")
            .unwrap() = body
            .replacen(&old, &format!("\"{field}\":{value}"), 1)
            .into_bytes();
        assert!(Accepted::read(&damaged).is_none(), "{field}");
    }
}

#[test]
fn both_recovery_selectors_include_tenant_and_organization() {
    let (_, request, _) = fixture();
    let line = request.line;
    assert_eq!(
        line_selector(line),
        doc! {
            "tenant_id": line.tenant_id.to_string(),
            "organization_id": line.organization_id.to_string(),
            "order_id": line.order_id.to_string(),
            "line_id": line.line_id.to_string(),
        }
    );
    assert_eq!(
        command_selector(request),
        doc! {
            "tenant_id": line.tenant_id.to_string(),
            "organization_id": line.organization_id.to_string(),
            "command_id": request.command_id.to_string(),
        }
    );
}

fn fixture_db_name(name: &str) -> bool {
    name.strip_prefix(DB_PREFIX)
        .and_then(|suffix| Uuid::try_parse(suffix).ok().map(|id| (suffix, id)))
        .is_some_and(|(suffix, id)| id.get_version_num() == 4 && id.simple().to_string() == suffix)
}

pub(super) async fn fixture_options(uri: &str) -> Option<ClientOptions> {
    // Reject SRV before parsing, which would otherwise perform DNS discovery.
    if !uri.starts_with("mongodb://") {
        return None;
    }
    let mut options = ClientOptions::parse(uri).await.ok()?;
    if !matches!(options.hosts.as_slice(), [ServerAddress::Tcp { host, port: Some(_) }] if host == "127.0.0.1")
        || options.direct_connection != Some(true)
        || options.repl_set_name.as_deref() != Some(REPLICA_SET)
        || !options
            .default_database
            .as_deref()
            .is_some_and(fixture_db_name)
    {
        return None;
    }
    options.server_selection_timeout = Some(DB_LIMIT);
    options.connect_timeout = Some(DB_LIMIT);
    options.write_concern = Some(
        WriteConcern::builder()
            .w(Acknowledgment::Majority)
            .w_timeout(DB_LIMIT)
            .build(),
    );
    Some(options)
}

#[tokio::test]
async fn fixture_selection_rejects_nonisolated_database_settings_without_connecting() {
    let name = format!("{DB_PREFIX}{}", Uuid::new_v4().simple());
    let replica = format!("replicaSet={REPLICA_SET}&directConnection=true");
    let uri = format!("mongodb://127.0.0.1:37017/{name}?{replica}");
    assert!(fixture_options(&uri).await.is_some());
    for unrelated in [
        uri.replace("mongodb://", "mongodb+srv://"),
        uri.replace("127.0.0.1", "example.invalid"),
        uri.replace(":37017", ""),
        uri.replace(&name, "sales"),
        uri.replace(
            &name,
            "sales_dispatch_test_00000000000000000000000000000000",
        ),
        uri.replace(REPLICA_SET, "rs0"),
        uri.replace("directConnection=true", "directConnection=false"),
    ] {
        assert!(fixture_options(&unrelated).await.is_none());
    }
}

async fn confirm_fixture(orders: &Store, request: Request) -> (SavedOrder, VerifiedShipComplete) {
    let actor_scope = scope(request);
    let order_id = request.line.order_id;
    let command = ConfirmOrder {
        command_id: Uuid::new_v4(),
        expected_revision: 1,
        letterhead_revision: None,
    };
    assert!(matches!(
        orders
            .confirm(actor_scope, order_id, command, None)
            .await
            .unwrap(),
        Confirm::Saved(_)
    ));
    let order = orders.get(actor_scope, order_id).await.unwrap().unwrap();
    let confirmation = order.confirmation.as_ref().unwrap().message_id;
    let terms =
        VerifiedShipComplete::from_persisted(request.line, confirmation, "ship-complete").unwrap();
    (order, terms)
}

fn assert_replay(outcome: Result<Outcome, Reject>, saved: &Accepted) {
    let Outcome::Replay(recovered) = outcome.unwrap() else {
        panic!("expected the original dispatch");
    };
    assert_eq!(&recovered, saved);
}

#[tokio::test]
#[ignore = "requires SALES_DISPATCH_TEST_MONGO_URI for a fresh database on a dedicated loopback replica set"]
async fn mongo_commits_one_pending_dispatch_and_recovers_after_an_uncertain_insert() {
    let uri = std::env::var("SALES_DISPATCH_TEST_MONGO_URI").expect("dedicated test Mongo URI");
    let options = fixture_options(&uri)
        .await
        .expect("isolated fixture settings");
    let db = Client::with_options(options.clone())
        .unwrap()
        .default_database()
        .unwrap();
    assert!(db.list_collection_names().await.unwrap().is_empty());
    let orders = Store::open(db).await.unwrap();
    let store = DispatchStore::open(&orders).await.unwrap();
    let (mut order, request, mismatched_terms) = fixture();
    order.confirmation = None;
    let actor_kind = ActorKind::User;
    assert_eq!(
        store.recover_insert(request).await,
        Err(Reject::Unavailable)
    );
    assert_eq!(
        store.accept(request, None, actor_kind).await,
        Err(Reject::OrderLineNotFound)
    );
    assert!(matches!(
        orders.insert(&order).await.unwrap(),
        Insert::Created
    ));
    assert_eq!(
        store
            .accept(request, Some(mismatched_terms), actor_kind)
            .await,
        Err(Reject::DispatchIneligible)
    );
    let (confirmed, terms) = confirm_fixture(&orders, request).await;
    for (request, terms, reject) in [
        (request, None, Reject::DispatchIneligible),
        (request, Some(mismatched_terms), Reject::DispatchIneligible),
        (
            Request {
                pieces: six(),
                ..request
            },
            Some(terms),
            Reject::ShipCompleteRequired,
        ),
        (
            Request {
                expected_revision: 1,
                ..request
            },
            Some(terms),
            Reject::OrderChanged,
        ),
    ] {
        assert_eq!(store.accept(request, terms, actor_kind).await, Err(reject));
    }
    assert_eq!(store.dispatches.count_documents(doc! {}).await.unwrap(), 0);

    let saved = http::tests::prove_acceptance(&store, request, terms).await;
    let command: Value = serde_json::from_slice(&saved.command_body).unwrap();
    assert_eq!(
        command["actor"],
        json!({"id": request.actor, "kind": "agent"})
    );
    assert_eq!(
        saved.dispatch.intent.confirmation_event_id,
        terms.confirmation_event_id
    );
    // Simulate an unknown acknowledgment by recovering without using the
    // original response. Retain it only to compare with the durable data.
    let db = Client::with_options(options.clone())
        .unwrap()
        .default_database()
        .unwrap();
    let reopened = DispatchStore::open(&Store::open(db).await.unwrap())
        .await
        .unwrap();
    assert_replay(reopened.recover_insert(request).await, &saved);
    assert_replay(reopened.accept(request, None, actor_kind).await, &saved);

    // Force a separately prepared candidate to reach the insert path, as it
    // would if two requests validated before either insert became visible.
    let duplicate = accepted(&confirmed, request, terms);
    assert_ne!(duplicate.dispatch.id, saved.dispatch.id);
    assert_ne!(duplicate.command_body, saved.command_body);
    assert_replay(reopened.insert(duplicate).await, &saved);
    let another_command = Request {
        command_id: OTHER,
        ..request
    };
    assert_eq!(
        reopened
            .insert(accepted(&confirmed, another_command, terms))
            .await,
        Err(Reject::DispatchConflict)
    );

    // Prepare a confirmed line under the same Sales scope to exercise the
    // command index independently of the line index.
    let (mut second, mut second_request, _) = fixture();
    second.draft.id = Uuid::new_v4();
    second.input.as_mut().unwrap().id = second.draft.id;
    second_request.line.order_id = second.draft.id;
    second.confirmation = None;
    assert!(matches!(
        orders.insert(&second).await.unwrap(),
        Insert::Created
    ));
    let (second, second_terms) = confirm_fixture(&orders, second_request).await;
    assert_eq!(second_request.command_id, request.command_id);
    assert_eq!(
        reopened
            .insert(accepted(&second, second_request, second_terms))
            .await,
        Err(Reject::DispatchConflict)
    );
    for changed in [
        Request {
            actor: OTHER,
            ..request
        },
        Request {
            pieces: six(),
            ..request
        },
        Request {
            expected_revision: 1,
            ..request
        },
    ] {
        assert_eq!(
            reopened.accept(changed, None, actor_kind).await,
            Err(Reject::DispatchConflict)
        );
    }
    for line in [
        super::super::LineKey {
            tenant_id: OTHER,
            ..request.line
        },
        super::super::LineKey {
            organization_id: OTHER,
            ..request.line
        },
    ] {
        let foreign = Request { line, ..request };
        assert_eq!(reopened.lookup(foreign).await, Ok(None));
        assert_eq!(
            reopened.accept(foreign, Some(terms), actor_kind).await,
            Err(Reject::OrderLineNotFound)
        );
    }
    assert_eq!(
        reopened.dispatches.count_documents(doc! {}).await.unwrap(),
        1
    );
    assert_eq!(
        reopened.lookup(request).await.unwrap().as_ref(),
        Some(&saved)
    );
    posting::prove_result_application(&orders, &reopened, options, saved).await;
}
