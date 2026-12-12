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
    // Unknown usage keeps the worst case charged; usage above the reservation is
    // charged in addition, so the cap closes instead of under-counting.
    ledger.settle(first, None);
    assert_eq!(ledger.reserved(), 100);
    ledger.settle(second, Some(500));
    assert_eq!(ledger.reserved(), 560);
    assert_eq!(ledger.reserve(1).err(), Some(Denied::Budget));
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

#[test]
fn a_clock_that_steps_back_never_resets_the_months_spend() {
    let path = temp("rollback");
    let now = Arc::new(AtomicU64::new(1_767_225_600)); // 2026-01
    let clock = {
        let now = now.clone();
        move || now.load(Ordering::SeqCst)
    };
    let ledger = Ledger::open_with_clock(100, Some(&path), clock.clone()).unwrap();
    drop(ledger.reserve(95).unwrap());
    now.store(1_767_225_000, Ordering::SeqCst); // back to 2025-12
    assert_eq!(ledger.reserve(10).err(), Some(Denied::Budget));
    assert_eq!(ledger.reserved(), 95);
    drop(ledger);
    // A restart with the earlier clock reads the later stored month, not zero.
    let restarted = Ledger::open_with_clock(100, Some(&path), clock).unwrap();
    assert_eq!(restarted.reserved(), 95);
    assert_eq!(restarted.reserve(10).err(), Some(Denied::Budget));
    std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
}

#[test]
fn a_missing_ledger_starts_empty_but_must_be_creatable_and_a_malformed_month_is_rejected() {
    let path = temp("missing");
    assert!(!path.exists());
    let ledger = Ledger::open(100, Some(&path)).unwrap();
    assert!(
        path.exists(),
        "the file is created at start, not at the first paid call"
    );
    drop(ledger);
    let parent = path.parent().unwrap().to_path_buf();
    assert_eq!(
        Ledger::open(100, Some(&parent.join("absent").join("ledger.json"))).err(),
        Some(Denied::LedgerUnavailable)
    );
    for bad in [
        r#"{"month":"2026-1","reserved_micro_eur":1}"#,
        r#"{"month":"abcd-ef","reserved_micro_eur":1}"#,
        r#"{"month":"2026-01","reserved_micro_eur":-1}"#,
        r#"{"month":"2026-01","reserved_micro_eur":1,"extra":true}"#,
    ] {
        std::fs::write(&path, bad).unwrap();
        assert_eq!(
            Ledger::open(100, Some(&path)).err(),
            Some(Denied::LedgerUnavailable),
            "{bad}"
        );
    }
    std::fs::remove_dir_all(parent).unwrap();
}

#[test]
fn metered_prices_must_be_positive_except_for_embedding_output() {
    let price = |input, output| Cost::Metered {
        input_micro_eur_per_million: input,
        output_micro_eur_per_million: output,
    };
    assert!(price(1, 1).priced(false));
    assert!(!price(0, 1).priced(false));
    assert!(!price(1, 0).priced(false));
    assert!(price(1, 0).priced(true));
    assert!(!price(0, 0).priced(true));
    assert!(Cost::Free.priced(false));
}

mod metered {
    use super::*;
    use erp4us_model_adapter::v1::{ProviderOutput, TokenUsage};
    use std::sync::atomic::AtomicUsize;

    struct Provider {
        calls: AtomicUsize,
        usage: Option<TokenUsage>,
        fail: bool,
    }

    impl ModelProvider for Provider {
        fn descriptor(&self) -> ModelDescriptor<'_> {
            ModelDescriptor {
                model_id: "fixture",
                generation: true,
                structured_proposals: false,
                embedding_dimensions: None,
            }
        }

        async fn invoke(
            &self,
            request: ModelRequest<'_>,
            _budget: CallBudget,
        ) -> Result<ProviderResponse, ProviderError> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            if self.fail {
                return Err(ProviderError::Unavailable);
            }
            Ok(ProviderResponse {
                output: match request {
                    ModelRequest::Embed { .. } => ProviderOutput::Embedding(vec![0.0]),
                    _ => ProviderOutput::Generation("ok".into()),
                },
                usage: self.usage,
            })
        }
    }

    const BUDGET: CallBudget = CallBudget {
        max_input_bytes: 1000,
        max_output_bytes: 1000,
        max_input_tokens: 1000,
        max_output_tokens: 100,
    };
    // 1000 input and 100 output tokens at 1,000 and 10,000 micro-EUR per million.
    const WORST: u64 = 1 + 1;
    const COST: Cost = Cost::Metered {
        input_micro_eur_per_million: 1_000,
        output_micro_eur_per_million: 10_000,
    };

    fn provider(usage: Option<(u32, u32)>, fail: bool) -> Provider {
        Provider {
            calls: AtomicUsize::new(0),
            usage: usage.map(|(input_tokens, output_tokens)| TokenUsage {
                input_tokens,
                output_tokens,
            }),
            fail,
        }
    }

    async fn chat(metered: &Metered<Provider>) -> Result<ProviderResponse, ProviderError> {
        metered
            .invoke(
                ModelRequest::Chat {
                    system: "s",
                    user: "u",
                },
                BUDGET,
            )
            .await
    }

    #[tokio::test]
    async fn every_request_kind_is_admitted_by_the_same_ledger_and_denied_calls_never_reach_the_provider()
     {
        let ledger = Arc::new(Ledger::open(2 * WORST, None).unwrap());
        let metered = Metered::new(provider(None, false), ledger.clone(), COST);
        let generate = || ModelRequest::Generate { prompt: "p" };
        assert!(chat(&metered).await.is_ok());
        assert!(metered.invoke(generate(), BUDGET).await.is_ok());
        // Embeddings are charged at the input price only.
        assert_eq!(ledger.reserved(), 2 * WORST);
        assert_eq!(
            chat(&metered).await.err(),
            Some(ProviderError::BudgetExceeded)
        );
        assert_eq!(
            metered
                .invoke(ModelRequest::Embed { text: "t" }, BUDGET)
                .await
                .err(),
            Some(ProviderError::BudgetExceeded)
        );
        assert_eq!(metered.inner.calls.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn reported_usage_refunds_while_unknown_usage_and_failures_stay_charged() {
        let ledger = Arc::new(Ledger::open(1_000, None).unwrap());
        let known = Metered::new(provider(Some((100, 10)), false), ledger.clone(), COST);
        chat(&known).await.unwrap();
        assert_eq!(ledger.reserved(), 1);
        let unknown = Metered::new(provider(None, false), ledger.clone(), COST);
        chat(&unknown).await.unwrap();
        assert_eq!(ledger.reserved(), 1 + WORST);
        let failing = Metered::new(provider(None, true), ledger.clone(), COST);
        assert!(chat(&failing).await.is_err());
        assert_eq!(ledger.reserved(), 1 + 2 * WORST);
    }

    #[tokio::test]
    async fn free_routes_cost_nothing_and_stay_available_when_the_ledger_is_full() {
        let ledger = Arc::new(Ledger::open(WORST, None).unwrap());
        drop(ledger.reserve(WORST).unwrap());
        let free = Metered::new(provider(None, false), ledger.clone(), Cost::Free);
        chat(&free).await.unwrap();
        assert_eq!(ledger.reserved(), WORST);
        let paid = Metered::new(provider(None, false), ledger, COST);
        assert!(chat(&paid).await.is_err());
    }

    #[tokio::test]
    async fn concurrent_calls_on_two_routes_share_one_cap() {
        let ledger = Arc::new(Ledger::open(5 * WORST, None).unwrap());
        let fast = Arc::new(Metered::new(provider(None, false), ledger.clone(), COST));
        let assistant = Arc::new(Metered::new(provider(None, false), ledger.clone(), COST));
        let mut tasks = Vec::new();
        for index in 0..20 {
            let route = if index % 2 == 0 {
                fast.clone()
            } else {
                assistant.clone()
            };
            tasks.push(tokio::spawn(async move { chat(&route).await.is_ok() }));
        }
        let mut admitted = 0;
        for task in tasks {
            admitted += usize::from(task.await.unwrap());
        }
        assert_eq!(admitted, 5);
        let calls =
            fast.inner.calls.load(Ordering::SeqCst) + assistant.inner.calls.load(Ordering::SeqCst);
        assert_eq!(calls, 5);
    }
}
