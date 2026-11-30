use super::*;
use crate::run_release::{
    HeldInput, Observation, Release,
    completion::tests::{command, measured, release},
    store::{Outcome as ReleaseOutcome, Saved as ReleaseSaved, tests::fixture_options},
};
use mongodb::Client;

pub(super) async fn establish_fixture(store: &Store, fixture: Release) -> ReleaseSaved {
    let observation = Observation {
        run: fixture.intent.run.clone(),
        observed_for: fixture.intent.actor,
        plan: fixture.intent.expected_plan,
        ready: true,
        output_pieces: fixture.instruction.output_pieces,
        inputs: fixture
            .instruction
            .inputs
            .iter()
            .map(|(item, pieces)| HeldInput {
                item: item.clone(),
                required: *pieces,
                held: *pieces,
                missing: 0,
            })
            .collect(),
    };
    let ReleaseOutcome::Created(saved) = store
        .releases
        .establish(fixture.intent, async || Ok(observation))
        .await
        .unwrap()
    else {
        panic!("create the scoped release fixture");
    };
    saved
}

#[test]
fn delivery_metadata_does_not_change_immutable_completion_or_replay_bytes() {
    let fixture = release();
    let actuals = command(&fixture, measured(&fixture))
        .unwrap()
        .accept(&fixture)
        .unwrap();
    let stamp = Stamp {
        completion: Uuid::new_v4(),
        message: Uuid::new_v4(),
        at: DateTime::from_millis(1_800_000_000_000),
        actor_kind: ActorKind::User,
    };
    let envelope = fact::encode(&actuals, stamp).unwrap();
    let original = Saved {
        actuals,
        stamp,
        envelope,
    };
    let pending = document(&original).unwrap();
    assert_eq!(read(&pending).as_ref(), Some(&original));

    let mut delivered = pending.clone();
    delivered
        .get_document_mut("outbox")
        .unwrap()
        .insert("pending", false);
    assert!(read(&delivered).is_none());
    delivered
        .get_document_mut("outbox")
        .unwrap()
        .insert("publishedAt", stamp.at);
    assert_eq!(read(&delivered).as_ref(), Some(&original));
    delivered
        .get_document_mut("outbox")
        .unwrap()
        .insert("pending", true);
    assert!(read(&delivered).is_none());
    delivered
        .get_document_mut("outbox")
        .unwrap()
        .insert("pending", false);
    delivered
        .get_document_mut("outbox")
        .unwrap()
        .insert("envelope", "{}");
    assert!(read(&delivered).is_none());
}

#[tokio::test]
#[ignore = "requires the dedicated loopback test replica set from tests/integration/manufacturing_release.py"]
async fn mongo_records_actuals_and_exact_pending_fact_together() {
    let options = fixture_options().await;
    let client = Client::with_options(options.clone()).unwrap();
    let store = Store::open(client.default_database().unwrap())
        .await
        .unwrap();
    let fixture = release();
    assert_eq!(
        store
            .record(
                command(&fixture, measured(&fixture)).unwrap(),
                ActorKind::User
            )
            .await,
        Err(Failure::Rejected(Reject::HiddenRelease))
    );
    let original_release = establish_fixture(&store, fixture).await;
    let release = &original_release.release;
    let mut self_completion = command(release, measured(release)).unwrap();
    self_completion.actor = release.intent.actor;
    assert_eq!(
        store.record(self_completion, ActorKind::User).await,
        Err(Failure::Rejected(Reject::SameActor))
    );
    let mut variance = measured(release);
    variance.output = 9;
    assert_eq!(
        store
            .record(command(release, variance).unwrap(), ActorKind::User)
            .await,
        Err(Failure::Rejected(Reject::QuantityVariance))
    );
    assert_eq!(store.completions.count_documents(doc! {}).await.unwrap(), 0);

    let (first, second) = tokio::join!(
        store.record(
            command(release, measured(release)).unwrap(),
            ActorKind::User
        ),
        store.record(
            command(release, measured(release)).unwrap(),
            ActorKind::User
        ),
    );
    let (recorded, replay) = match (first.unwrap(), second.unwrap()) {
        (Outcome::Recorded(recorded), Outcome::Replay(replay))
        | (Outcome::Replay(replay), Outcome::Recorded(recorded)) => (recorded, replay),
        _ => panic!("exactly one completion with one original outbox"),
    };
    assert_eq!(recorded, replay);
    assert_eq!(
        store
            .completions
            .count_documents(doc! {"outbox.pending": true})
            .await
            .unwrap(),
        1
    );
    assert!(fact::decode(&recorded.actuals, recorded.stamp, &recorded.envelope).is_ok());

    // Simulate an acknowledged marker to exercise recovery without a broker.
    let marked = store.completions.update_one(
        doc! {"_id": run_key(&release.intent.run), "outbox.pending": true, "outbox.messageId": recorded.stamp.message.to_string()},
        doc! {"$set": {"outbox.pending": false, "outbox.publishedAt": DateTime::now()}},
    ).await.unwrap();
    assert_eq!(marked.modified_count, 1);
    let replacement = Client::with_options(options).unwrap();
    let recovered = Store::open(replacement.default_database().unwrap())
        .await
        .unwrap();
    assert_eq!(
        recovered
            .by_run(&release.intent.run)
            .await
            .unwrap()
            .as_ref(),
        Some(&recorded)
    );
    let replayed = recovered
        .record(
            command(release, measured(release)).unwrap(),
            ActorKind::User,
        )
        .await
        .unwrap();
    assert!(matches!(replayed, Outcome::Replay(saved) if saved == recorded));
    assert_eq!(
        recovered
            .releases
            .instructions(&release.intent.run)
            .await
            .unwrap(),
        Some(original_release)
    );
    let reread = recovered
        .by_run(&recorded.actuals.command.run)
        .await
        .unwrap()
        .unwrap();
    let mut wrong_org = reread.actuals.command.run.clone();
    wrong_org.organization = Uuid::from_u128(44);
    assert_eq!(recovered.by_run(&wrong_org).await.unwrap(), None);
    let mut changed = reread.actuals.command;
    changed.actuals.output = 9;
    assert_eq!(
        recovered.record(changed, ActorKind::User).await,
        Err(Failure::CommandConflict)
    );
    assert_eq!(
        recovered
            .completions
            .count_documents(doc! {})
            .await
            .unwrap(),
        1
    );

    let mut corrupted = document(&recorded).unwrap();
    corrupted
        .get_document_mut("outbox")
        .unwrap()
        .insert("messageId", Uuid::from_u128(45).to_string());
    assert!(read(&corrupted).is_none());
}
