use super::*;
use crate::{
    delivery,
    domain::{CreateDraft, Draft},
    store::Confirmation,
};
use serde_json::json;

const DISPATCHER: Scope = Scope {
    tenant: Uuid::from_u128(1),
    organization: Uuid::from_u128(2),
    actor: Uuid::from_u128(3),
};
const OTHER: Uuid = Uuid::from_u128(100);

pub(super) fn fixture() -> (SavedOrder, Request, VerifiedShipComplete) {
    let creator = Scope {
        actor: Uuid::from_u128(4),
        ..DISPATCHER
    };
    let order_id = Uuid::from_u128(5);
    let customer_id = Uuid::from_u128(6);
    let input = CreateDraft {
        id: order_id,
        customer_id,
        sku: "NM-1000".into(),
        product_revision: "A".into(),
        pieces: "10".into(),
    };
    let address = json!({
        "street": "Example 1", "postal_code": "12345", "city": "Example", "country": "DE"
    });
    let customer = serde_json::from_value(json!({
        "id": customer_id, "revision": 1, "code": "ATLAS", "name": "Atlas",
        "profile": {
            "contact": "Dispatch", "address": address, "delivery_address": address,
            "payment_days": 30, "currency": "EUR", "language": "en"
        }
    }))
    .unwrap();
    let product = serde_json::from_value(json!({
        "sku": "NM-1000", "revision": "A", "name": "Module", "price_eur": "2490.00"
    }))
    .unwrap();
    let draft = Draft::new(
        &input,
        input.quantity().unwrap(),
        customer,
        product,
        "2026-11-27T09:00:00Z".into(),
    )
    .unwrap();
    let mut order = SavedOrder::new(creator, input, draft);
    let event = delivery::event(creator, order.draft.confirmation_payload(), None).unwrap();
    order.confirmation = Some(Confirmation {
        command_id: Uuid::from_u128(7),
        expected_revision: 1,
        confirmed_by: creator.actor.to_string(),
        confirmed_at: event.timestamp.clone(),
        message_id: event.message_id,
        envelope_json: serde_json::to_string(&event).unwrap(),
        pending: false,
    });
    let request = Request::new(
        DISPATCHER,
        order_id,
        event.payload.line_id,
        Uuid::from_u128(8),
        2,
        "10",
    )
    .unwrap();
    let terms =
        VerifiedShipComplete::from_persisted(request.line, event.message_id, "ship-complete")
            .unwrap();
    (order, request, terms)
}

pub(super) fn new_dispatch(
    order: &SavedOrder,
    request: Request,
    terms: VerifiedShipComplete,
) -> SavedDispatch {
    let Decision::New(intent) = request
        .decide(Some(order), Some(terms), None, None)
        .unwrap()
    else {
        panic!("expected a new Sales intent");
    };
    SavedDispatch {
        id: Uuid::from_u128(9),
        intent,
    }
}

#[test]
fn pins_the_full_confirmed_line_for_the_verified_dispatcher() {
    let (order, request, terms) = fixture();
    let accepted = new_dispatch(&order, request, terms).intent;
    let confirmed = order.draft.confirmation_payload();
    assert_eq!(accepted.request.line.order_id, order.draft.id);
    assert_eq!(accepted.request.line.line_id, confirmed.line_id);
    assert_eq!(accepted.request.expected_revision, confirmed.revision);
    assert_eq!(accepted.request.actor, DISPATCHER.actor);
    assert_ne!(order.created_by, accepted.request.actor.to_string());
    assert_eq!(accepted.request.pieces, 10);
    assert_eq!(accepted.sku, confirmed.sku);
    assert_eq!(accepted.product_revision, confirmed.product_revision);
    assert_eq!(accepted.unit, Unit::Each);
    assert_eq!(
        accepted.confirmation_event_id,
        order.confirmation.unwrap().message_id
    );
}

#[test]
fn six_against_ten_is_a_conflict_and_malformed_quantities_are_invalid() {
    let (order, request, terms) = fixture();
    for quantity in ["6", "11"] {
        let changed = Request::new(
            DISPATCHER,
            request.line.order_id,
            request.line.line_id,
            request.command_id,
            request.expected_revision,
            quantity,
        )
        .unwrap();
        assert_eq!(
            changed.decide(Some(&order), Some(terms), None, None),
            Err(Reject::ShipCompleteRequired)
        );
    }
    for quantity in ["0", "010", "10.0", "10\n", "1001"] {
        assert_eq!(
            Request::new(
                DISPATCHER,
                request.line.order_id,
                request.line.line_id,
                request.command_id,
                request.expected_revision,
                quantity,
            ),
            Err(Reject::InvalidRequest)
        );
    }
}

#[test]
fn requires_the_committed_confirmation_to_match_the_saved_line() {
    let (mut order, request, terms) = fixture();
    let confirmation = order.confirmation.as_mut().unwrap();
    let mut event: Envelope<ConfirmedOrder> =
        serde_json::from_str(&confirmation.envelope_json).unwrap();
    event.payload.pieces = "11".into();
    confirmation.envelope_json = serde_json::to_string(&event).unwrap();
    assert_eq!(
        request.decide(Some(&order), Some(terms), None, None),
        Err(Reject::Unavailable)
    );
}

#[test]
fn new_intent_requires_ship_complete_terms_for_the_exact_scoped_confirmation() {
    let (order, request, terms) = fixture();
    let wrong_line = VerifiedShipComplete {
        line: LineKey {
            line_id: OTHER,
            ..terms.line
        },
        ..terms
    };
    let wrong_organization = VerifiedShipComplete {
        line: LineKey {
            organization_id: OTHER,
            ..terms.line
        },
        ..terms
    };
    for terms in [
        None,
        VerifiedShipComplete::from_persisted(request.line, terms.confirmation_event_id, "split"),
        Some(wrong_line),
        Some(wrong_organization),
        Some(VerifiedShipComplete {
            confirmation_event_id: OTHER,
            ..terms
        }),
    ] {
        assert_eq!(
            request.decide(Some(&order), terms, None, None),
            Err(Reject::DispatchIneligible)
        );
    }
}

#[test]
fn new_intent_requires_the_visible_confirmed_order_line_and_current_revision() {
    let (mut order, request, terms) = fixture();
    for line in [
        LineKey {
            tenant_id: OTHER,
            ..request.line
        },
        LineKey {
            organization_id: OTHER,
            ..request.line
        },
        LineKey {
            order_id: OTHER,
            ..request.line
        },
        LineKey {
            line_id: OTHER,
            ..request.line
        },
    ] {
        assert_eq!(
            Request { line, ..request }.decide(Some(&order), Some(terms), None, None),
            Err(Reject::OrderLineNotFound)
        );
    }
    assert_eq!(
        Request {
            expected_revision: 1,
            ..request
        }
        .decide(Some(&order), Some(terms), None, None),
        Err(Reject::OrderChanged)
    );
    order.confirmation = None;
    assert_eq!(
        request.decide(Some(&order), Some(terms), None, None),
        Err(Reject::DispatchIneligible)
    );
}

#[test]
fn exact_replay_returns_the_original_dispatch_without_terms_or_order_lookup() {
    let (order, request, terms) = fixture();
    let saved = new_dispatch(&order, request, terms);
    let by_command = new_dispatch(&order, request, terms);
    let decision = request.decide(None, None, Some(&saved), Some(&by_command));
    assert_eq!(decision, Ok(Decision::Replay(&saved)));
    let Ok(Decision::Replay(replayed)) = decision else {
        panic!("expected the original dispatch");
    };
    assert!(std::ptr::eq(replayed, &by_command));
}

#[test]
fn changed_actor_quantity_revision_command_or_line_is_not_a_replay() {
    let (order, request, terms) = fixture();
    let saved = new_dispatch(&order, request, terms);
    for changed in [
        Request {
            actor: OTHER,
            ..request
        },
        Request {
            pieces: 6,
            ..request
        },
        Request {
            expected_revision: 1,
            ..request
        },
    ] {
        assert_eq!(
            changed.decide(None, None, Some(&saved), Some(&saved)),
            Err(Reject::DispatchConflict)
        );
    }
    assert_eq!(
        Request {
            command_id: OTHER,
            ..request
        }
        .decide(None, None, Some(&saved), None),
        Err(Reject::DispatchConflict)
    );
    assert_eq!(
        Request {
            line: LineKey {
                line_id: OTHER,
                ..request.line
            },
            ..request
        }
        .decide(None, None, None, Some(&saved)),
        Err(Reject::DispatchConflict)
    );
}

#[test]
fn foreign_or_inconsistent_lookup_evidence_cannot_replay_or_create_a_dispatch() {
    let (order, request, terms) = fixture();
    let saved = new_dispatch(&order, request, terms);
    for line in [
        LineKey {
            tenant_id: OTHER,
            ..request.line
        },
        LineKey {
            organization_id: OTHER,
            ..request.line
        },
    ] {
        let foreign = Request { line, ..request };
        assert_eq!(
            foreign.decide(None, None, Some(&saved), Some(&saved)),
            Err(Reject::Unavailable)
        );
        assert_eq!(
            foreign.decide(None, None, None, Some(&saved)),
            Err(Reject::Unavailable)
        );
    }

    let different = SavedDispatch {
        id: OTHER,
        ..new_dispatch(&order, request, terms)
    };
    for lookups in [
        (Some(&saved), None),
        (None, Some(&saved)),
        (Some(&saved), Some(&different)),
    ] {
        assert_eq!(
            request.decide(Some(&order), Some(terms), lookups.0, lookups.1),
            Err(Reject::Unavailable)
        );
    }
}
