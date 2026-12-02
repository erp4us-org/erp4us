use super::*;
use crate::run_release::fixture;
use mongodb::{
    Client,
    options::{ClientOptions, ServerAddress},
};

fn ready() -> Observation {
    let (_, mut observation) = fixture();
    observation.ready = true;
    observation.inputs[0].held = 20;
    observation.inputs[0].missing = 0;
    observation
}

#[test]
fn bson_is_scoped_versioned_and_fails_closed_on_corruption() {
    let (intent, _) = fixture();
    let saved = Saved {
        release: Release {
            id: Uuid::from_u128(42),
            instruction: instruct(&intent, &ready()).unwrap(),
            intent,
        },
        released_at: DateTime::from_millis(1_800_000_000_000),
    };
    let bson = record(&saved);
    let wire = mongodb::bson::to_vec(&bson).unwrap();
    assert_eq!(
        read(&mongodb::bson::from_slice(&wire).unwrap()),
        Some(saved)
    );
    for patch in [
        doc! {"schemaVersion": 2},
        doc! {"inputs": []},
        doc! {"outputPieces": 0},
        doc! {"commandKey": {"tenantId": "bad"}},
        doc! {"stockPosted": true},
    ] {
        let mut damaged = bson.clone();
        damaged.extend(patch);
        assert_eq!(read(&damaged), None);
    }
}

pub(in crate::run_release) async fn fixture_options() -> ClientOptions {
    let uri = std::env::var("MANUFACTURING_RELEASE_TEST_MONGO_URI").expect("isolated replica set");
    let options = ClientOptions::parse(uri).await.unwrap();
    assert!(matches!(options.hosts.as_slice(),
        [ServerAddress::Tcp { host, .. }] if host == "127.0.0.1"
    ));
    let client = Client::with_options(options.clone()).unwrap();
    let db = client
        .default_database()
        .expect("generated fixture database");
    let suffix = db
        .name()
        .strip_prefix("manufacturing_release_test_")
        .unwrap();
    let marker = Uuid::try_parse(suffix).unwrap();
    assert_eq!(marker.get_version_num(), 4);
    assert_eq!(marker.simple().to_string(), suffix);
    options
}

#[tokio::test]
#[ignore = "requires the dedicated loopback test replica set from tests/integration/manufacturing_release.py"]
async fn mongo_serializes_release_and_recovers_the_original_instruction() {
    let options = fixture_options().await;
    let db = Client::with_options(options.clone())
        .unwrap()
        .default_database()
        .unwrap();
    let store = Store::open(db.clone()).await.unwrap();
    let (intent, blocked) = fixture();
    assert_eq!(store.instructions(&intent.run).await.unwrap(), None);
    assert_eq!(
        store.establish(intent.clone(), async || Ok(blocked)).await,
        Err(Failure::Rejected(Reject::InputsBlocked))
    );
    assert_eq!(store.instructions(&intent.run).await.unwrap(), None);

    let (left, right) = tokio::join!(
        store.establish(intent.clone(), async || Ok(ready())),
        store.establish(intent.clone(), async || Ok(ready())),
    );
    let (saved, replay) = match (left.unwrap(), right.unwrap()) {
        (Outcome::Created(saved), Outcome::Replay(replay))
        | (Outcome::Replay(replay), Outcome::Created(saved)) => (saved, replay),
        _ => panic!("exactly one new release with the same idempotency command"),
    };
    assert_eq!(saved, replay);
    assert_eq!(store.releases.count_documents(doc! {}).await.unwrap(), 1);

    let reconnected = Client::with_options(options).unwrap();
    let recovered = Store::open(reconnected.default_database().unwrap())
        .await
        .unwrap();
    let readback = recovered.instructions(&intent.run).await.unwrap().unwrap();
    assert_eq!(readback, saved);
    assert_eq!(
        recovered
            .establish(intent.clone(), async || Err(Failure::Unavailable))
            .await,
        Ok(Outcome::Replay(saved))
    );
    let mut different_actor = intent.clone();
    different_actor.actor = Uuid::from_u128(100);
    assert_eq!(
        recovered
            .establish(different_actor, async || panic!(
                "command conflict must not call the peer"
            ))
            .await,
        Err(Failure::Rejected(Reject::CommandConflict))
    );
    let mut different_run = intent.clone();
    different_run.run.line = Uuid::from_u128(101);
    assert_eq!(
        recovered
            .establish(different_run, async || panic!(
                "reused command must not call the peer"
            ))
            .await,
        Err(Failure::Rejected(Reject::CommandConflict))
    );
    let mut different_command = intent.clone();
    different_command.command = Uuid::from_u128(102);
    assert_eq!(
        recovered
            .establish(different_command, async || panic!(
                "already released must not call the peer"
            ))
            .await,
        Err(Failure::Rejected(Reject::AlreadyReleased))
    );
    let mut other_org = intent;
    other_org.run.organization = Uuid::from_u128(103);
    assert_eq!(recovered.instructions(&other_org.run).await.unwrap(), None);
    assert_eq!(recovered.lookup(&other_org).await.unwrap(), None);
    let mut evidence = ready();
    evidence.run = other_org.run.clone();
    let separate = recovered
        .establish(other_org, async || Ok(evidence))
        .await
        .unwrap();
    let Outcome::Created(separate) = separate else {
        panic!("other organization has independent keys");
    };
    assert_ne!(separate.release.id, readback.release.id);
    assert_eq!(store.releases.count_documents(doc! {}).await.unwrap(), 2);

    // Both requests finish their absent lookup before either can create.
    // Their different _ids cannot protect the scoped command on their own.
    let mut left = readback.release.intent.clone();
    left.command = Uuid::from_u128(104);
    left.run.line = Uuid::from_u128(105);
    let mut right = left.clone();
    right.run.line = Uuid::from_u128(106);
    let gate = tokio::sync::Barrier::new(2);
    let (left_result, right_result) = tokio::join!(
        recovered.establish(left.clone(), async || {
            timeout(READ_LIMIT, gate.wait()).await.unwrap();
            let mut evidence = ready();
            evidence.run = left.run.clone();
            Ok(evidence)
        }),
        recovered.establish(right.clone(), async || {
            timeout(READ_LIMIT, gate.wait()).await.unwrap();
            let mut evidence = ready();
            evidence.run = right.run.clone();
            Ok(evidence)
        }),
    );
    let (denied, result) = match (left_result, right_result) {
        (Ok(Outcome::Created(_)), error @ Err(_)) => (right, error),
        (error @ Err(_), Ok(Outcome::Created(_))) => (left, error),
        _ => panic!("one command ID cannot create two different run keys"),
    };
    assert!(matches!(
        result,
        Err(Failure::Rejected(Reject::CommandConflict) | Failure::Unavailable)
    ));
    assert_eq!(
        recovered
            .establish(denied, async || panic!(
                "conflict is durable without a peer read"
            ))
            .await,
        Err(Failure::Rejected(Reject::CommandConflict))
    );
    assert_eq!(store.releases.count_documents(doc! {}).await.unwrap(), 3);
}
