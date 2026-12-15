use super::*;
use crate::{
    delivery::{self, OrderConfirmed},
    domain::{CreateDraft, Draft, ShipmentTerms},
    store::Confirmation,
};
use erp4us_messaging::Envelope;
use serde_json::json;

const DISPATCHER: Scope = Scope {
    tenant: Uuid::from_u128(1),
    organization: Uuid::from_u128(2),
    actor: Uuid::from_u128(3),
};
const OTHER: Uuid = Uuid::from_u128(100);

pub(super) fn six() -> Decimal {
    Decimal::new(6, 0).unwrap()
}

pub(super) fn fixture() -> (SavedOrder, Request, VerifiedShipComplete) {
    let creator = Scope {
        actor: Uuid::from_u128(4),
        ..DISPATCHER
    };
    let mut order = atlas_draft(creator, "ATLAS", None);
    let at_revision = order.draft.clone().confirmed(String::new(), Uuid::nil());
    let event = delivery::envelope(creator, OrderConfirmed(at_revision.fact()), None).unwrap();
    let line_id = event.payload.0.lines[0].line_id;
    order.confirmation = Some(Confirmation {
        command_id: Uuid::from_u128(7),
        expected_revision: 1,
        confirmed_by: creator.actor.to_string(),
        confirmed_at: event.timestamp.clone(),
        message_id: event.message_id,
        envelope_json: serde_json::to_string(&event).unwrap(),
        pending: false,
        order_number: None,
        shipment_terms: None,
        letterhead_revision: None,
    });
    let request = Request::new(
        DISPATCHER,
        order.draft.id,
        line_id,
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

fn atlas_draft(
    creator: Scope,
    customer_code: &str,
    shipment_terms: Option<ShipmentTerms>,
) -> SavedOrder {
    let order_id = Uuid::from_u128(5);
    let customer_id = Uuid::from_u128(6);
    let input = CreateDraft {
        id: order_id,
        customer_id,
        sku: "NM-1000".into(),
        product_revision: "A".into(),
        quantity: erp4us_values::Quantity::parse("10", "EA").unwrap(),
        shipment_terms,
    };
    let address = json!({
        "street": "Example 1", "postal_code": "12345", "city": "Example", "country": "DE"
    });
    let customer = serde_json::from_value(json!({
        "id": customer_id, "revision": 1, "code": customer_code, "name": "Atlas",
        "profile": {
            "contact": "Dispatch", "address": address, "delivery_address": address,
            "payment_days": 30, "currency": "EUR", "language": "en"
        }
    }))
    .unwrap();
    let product = crate::domain::Product::revision_of(
        "NM-1000".into(),
        "A".into(),
        "Module".into(),
        "2490.00",
    )
    .unwrap();
    let draft = Draft::new(&input, customer, product, "2026-11-27T09:00:00Z".into()).unwrap();
    SavedOrder::new(creator, input, draft)
}

#[cfg(feature = "preview-execution-proof")]
#[test]
fn dispatch_uses_only_the_explicit_term_frozen_with_the_exact_novamotion_line() {
    use crate::{preview, store::ConfirmOrder};
    use mongodb::bson;

    let creator = Scope {
        tenant: preview::TENANT,
        organization: preview::ORGANIZATION,
        actor: Uuid::new_v4(),
    };
    let dispatcher = Scope {
        actor: Uuid::new_v4(),
        ..creator
    };
    let command = ConfirmOrder {
        command_id: Uuid::new_v4(),
        expected_revision: 1,
        letterhead_revision: None,
    };
    let confirm = |order: &mut SavedOrder| {
        let (confirmation, confirmed) =
            Confirmation::new(order, creator, &command, None, "SO-00000001".into()).unwrap();
        order.draft = confirmed;
        order.confirmation = Some(confirmation);
    };

    let mut prior = atlas_draft(creator, "CUS-ATLAS", None);
    confirm(&mut prior);
    let mut prior: SavedOrder = bson::from_document(bson::to_document(&prior).unwrap()).unwrap();
    assert!(VerifiedShipComplete::from_confirmed(&prior).is_none());
    // A term on a draft cannot retroactively qualify an older confirmation.
    prior.shipment_terms = Some(ShipmentTerms::ShipComplete);
    assert!(VerifiedShipComplete::from_confirmed(&prior).is_none());
    assert!(
        serde_json::to_value(prior.view()).unwrap()["line"]
            .get("shipment_terms")
            .is_none()
    );

    let mut explicit = atlas_draft(creator, "CUS-ATLAS", Some(ShipmentTerms::ShipComplete));
    let reopen = |order: &SavedOrder| -> SavedOrder {
        bson::from_document(bson::to_document(order).unwrap()).unwrap()
    };
    assert_eq!(
        serde_json::to_value(reopen(&explicit).draft_view()).unwrap()["line"]["shipment_terms"],
        "ship-complete"
    );
    let mut same_input = explicit.input.clone().unwrap();
    assert!(!explicit.is_retry(creator, &same_input));
    same_input.shipment_terms = Some(ShipmentTerms::ShipComplete);
    assert!(explicit.is_retry(creator, &same_input));
    assert!(VerifiedShipComplete::from_confirmed(&explicit).is_none());
    confirm(&mut explicit);
    assert_eq!(
        explicit.confirmation.as_ref().unwrap().shipment_terms,
        Some(ShipmentTerms::ShipComplete)
    );
    assert_eq!(
        serde_json::to_value(reopen(&explicit).view()).unwrap()["line"]["shipment_terms"],
        "ship-complete"
    );
    let row = bson::to_document(&explicit).unwrap();
    assert!(
        !row.get_document("input")
            .unwrap()
            .contains_key("shipment_terms")
    );
    let mut saved: SavedOrder = bson::from_document(row).unwrap();
    let line = saved.draft.single_line().unwrap().id;
    let request = Request::new(dispatcher, saved.draft.id, line, Uuid::new_v4(), 2, "10").unwrap();
    let terms = VerifiedShipComplete::from_confirmed(&saved);
    assert!(matches!(
        request.decide(Some(&saved), terms, None, None),
        Ok(Decision::New(_))
    ));
    assert_eq!(
        Request {
            pieces: six(),
            ..request
        }
        .decide(Some(&saved), terms, None, None),
        Err(Reject::ShipCompleteRequired)
    );
    saved.input.as_mut().unwrap().quantity = erp4us_values::Quantity::parse("6", "EA").unwrap();
    assert!(VerifiedShipComplete::from_confirmed(&saved).is_none());
    let mut other_customer =
        atlas_draft(creator, "CUS-BLUEPEAK", Some(ShipmentTerms::ShipComplete));
    confirm(&mut other_customer);
    assert!(VerifiedShipComplete::from_confirmed(&other_customer).is_none());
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
    let confirmed = order.draft.single_line().unwrap();
    assert_eq!(accepted.request.line.order_id, order.draft.id);
    assert_eq!(accepted.request.line.line_id, confirmed.id);
    assert_eq!(accepted.request.expected_revision, 2);
    assert_eq!(accepted.request.actor, DISPATCHER.actor);
    assert_ne!(order.created_by, accepted.request.actor.to_string());
    assert_eq!(accepted.request.pieces.to_string(), "10");
    assert_eq!(accepted.sku, confirmed.sku());
    assert_eq!(
        Some(accepted.product_revision.as_str()),
        confirmed.product_revision()
    );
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
    let mut event: Envelope<OrderConfirmed> =
        serde_json::from_str(&confirmation.envelope_json).unwrap();
    event.payload.0.lines[0].quantity = erp4us_values::Quantity::parse("11", "EA").unwrap();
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
            pieces: six(),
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
