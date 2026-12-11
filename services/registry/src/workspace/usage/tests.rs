use super::*;
use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering},
};

fn temp(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("erp4us-usage-{}-{name}", Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    dir.join("ledger.json")
}

#[test]
fn calendar_months_follow_utc_including_leap_days_and_year_ends() {
    assert_eq!(month_label(0), "1970-01");
    assert_eq!(month_label(951_782_400), "2000-02"); // 2000-02-29
    assert_eq!(month_label(951_868_800), "2000-03"); // 2000-03-01
    assert_eq!(month_label(1_767_225_599), "2025-12"); // 2025-12-31T23:59:59Z
    assert_eq!(month_label(1_767_225_600), "2026-01");
}

#[test]
fn costs_round_up_and_free_profiles_charge_nothing() {
    let cost = Cost::Metered {
        input_micro_eur_per_million: 1_000_000,
        output_micro_eur_per_million: 2_000_000,
    };
    assert_eq!(cost.charge(1, 0), Some(1));
    assert_eq!(cost.charge(1_000_000, 500_000), Some(2_000_000));
    assert_eq!(Cost::Free.charge(u32::MAX, u32::MAX), Some(0));
}

#[test]
fn reservations_are_hard_limited_and_only_known_usage_refunds() {
    let ledger = Ledger::open(100, None).unwrap();
    let first = ledger.reserve(60).unwrap();
    assert_eq!(ledger.reserve(41).err(), Some(Denied::Budget));
    let second = ledger.reserve(40).unwrap();
    assert_eq!(ledger.reserve(1).err(), Some(Denied::Budget));
    // Unknown usage and an over-bound claim keep the worst case charged.
    ledger.settle(first, None);
    assert_eq!(ledger.reserved(), 100);
    ledger.settle(second, Some(500));
    assert_eq!(ledger.reserved(), 100);
}

#[test]
fn refund_applies_only_the_unused_part() {
    let ledger = Ledger::open(100, None).unwrap();
    let reservation = ledger.reserve(70).unwrap();
    ledger.settle(reservation, Some(20));
    assert_eq!(ledger.reserved(), 20);
}

#[test]
fn concurrent_reservations_never_exceed_the_limit() {
    let ledger = Arc::new(Ledger::open(1000, None).unwrap());
    let granted = Arc::new(AtomicU64::new(0));
    let threads: Vec<_> = (0..32)
        .map(|_| {
            let ledger = ledger.clone();
            let granted = granted.clone();
            std::thread::spawn(move || {
                for _ in 0..10 {
                    if let Ok(reservation) = ledger.reserve(7) {
                        granted.fetch_add(7, Ordering::SeqCst);
                        // Dropped: the outstanding worst case stays charged.
                        drop(reservation);
                    }
                }
            })
        })
        .collect();
    for thread in threads {
        thread.join().unwrap();
    }
    assert_eq!(granted.load(Ordering::SeqCst), 994);
    assert_eq!(ledger.reserved(), 994);
}

#[test]
fn spend_survives_restart_and_resets_in_a_new_month() {
    let path = temp("restart");
    let now = Arc::new(AtomicU64::new(1_767_225_000)); // 2025-12
    let clock = {
        let now = now.clone();
        move || now.load(Ordering::SeqCst)
    };
    let ledger = Ledger::open_with_clock(100, Some(&path), clock.clone()).unwrap();
    drop(ledger.reserve(90).unwrap()); // crash while in flight: never settled
    drop(ledger);
    let restarted = Ledger::open_with_clock(100, Some(&path), clock.clone()).unwrap();
    assert_eq!(restarted.reserved(), 90);
    assert_eq!(restarted.reserve(11).err(), Some(Denied::Budget));
    now.store(1_767_225_600, Ordering::SeqCst); // 2026-01
    assert!(restarted.reserve(100).is_ok());
    drop(restarted);
    let january = Ledger::open_with_clock(100, Some(&path), clock).unwrap();
    assert_eq!(january.reserved(), 100);
    std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
}

#[test]
fn unreadable_or_unwritable_ledgers_fail_closed() {
    let path = temp("corrupt");
    std::fs::write(&path, b"{not json").unwrap();
    assert_eq!(
        Ledger::open(100, Some(&path)).err(),
        Some(Denied::LedgerUnavailable)
    );
    std::fs::write(&path, vec![b' '; 4096]).unwrap();
    assert!(Ledger::open(100, Some(&path)).is_err());
    std::fs::remove_file(&path).unwrap();
    let ledger = Ledger::open(100, Some(&path)).unwrap();
    std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    assert_eq!(ledger.reserve(1).err(), Some(Denied::LedgerUnavailable));
    assert_eq!(ledger.reserved(), 0);
}

#[test]
fn sessions_are_bounded_per_actor_and_refund_known_usage() {
    let sessions = Sessions::new(100);
    let (alice, bob, session) = (Uuid::from_u128(1), Uuid::from_u128(2), Uuid::from_u128(3));
    sessions.reserve(alice, session, 80).unwrap();
    assert_eq!(sessions.reserve(alice, session, 21), Err(Denied::Budget));
    sessions.reserve(bob, session, 100).unwrap();
    sessions.refund(alice, session, 50);
    sessions.reserve(alice, session, 70).unwrap();
}
