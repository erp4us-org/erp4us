use super::*;
use serde_json::json;

const ENGLISH: &str = "Order twenty new input sockets for the machine";
const GERMAN: &str = "Bestelle zwanzig neue Eingangssteckdosen für die Maschine.";
const PLAN: Uuid = Uuid::from_u128(10);
const PROPOSAL: Uuid = Uuid::from_u128(11);
const SUPPLIER: Uuid = Uuid::from_u128(12);
const COMMAND: Uuid = Uuid::from_u128(13);
const SCOPE: Scope = Scope {
    tenant: Uuid::from_u128(1),
    organization: Uuid::from_u128(2),
    actor: Uuid::from_u128(3),
};
const ARTICLE: Article<'static> = Article {
    id: Uuid::from_u128(4),
    sku: "INPUT-20",
    name: "input sockets",
    revision: 7,
};
const PIN: ProductPin<'static> = ProductPin {
    sku: "MACHINE",
    revision: "B",
};
const PLAN_REF: PlanReference<'static> = PlanReference {
    plan_id: PLAN,
    order_id: Uuid::from_u128(5),
    line_id: Uuid::from_u128(6),
    product: PIN,
};
const ROW: Shortage<'static> = Shortage {
    sku: ARTICLE.sku,
    revision: None,
    pieces: 20,
};
const TERMS: TermsRead<'static> = TermsRead::Saved {
    plan_id: PLAN,
    proposal_id: PROPOSAL,
    revision: 2,
    row: &ROW,
    supplier_id: SUPPLIER,
    eur_unit_price: "2.07",
};

fn origin(expected_revision: i32) -> Origin {
    Origin::Plan {
        plan_id: PLAN,
        expected_revision,
        command_id: COMMAND,
    }
}

fn fixture() -> Evidence<'static> {
    Evidence {
        scope: SCOPE,
        articles: ArticleRead {
            query: ArticleLookup::ExactName(ARTICLE.name),
            matches: &[ARTICLE],
            has_more: false,
        },
        machine: Some(PIN),
        plan: Some(PlanRead {
            inventory: PLAN_REF,
            uncovered_materials: &[ROW],
            proposal: PLAN_REF,
            proposal_id: PROPOSAL,
            proposal_lines: &[ROW],
            terms: TERMS,
            issuance: Issuance::NotIssued,
        }),
        partner: Some(Partner {
            id: SUPPLIER,
            code: "SUP-1",
            name: "Scoped supplier",
            is_supplier: true,
        }),
    }
}

#[test]
fn bounded_text_preserves_exact_article_names_and_twenty_pieces() {
    let english = Intent::parse(ENGLISH).unwrap();
    let german = Intent::parse(GERMAN).unwrap();
    assert_eq!(english.pieces(), 20);
    assert_eq!(german.pieces(), 20);
    assert_eq!(
        english.article(),
        &ArticleLookup::ExactName("input sockets")
    );
    assert_eq!(
        german.article(),
        &ArticleLookup::ExactName("Eingangssteckdosen")
    );
    assert_eq!(
        Intent::parse("Order 20 new input sockets for the machine."),
        Ok(english)
    );
    assert_eq!(
        Intent::parse("Bestelle 20 neue Eingangssteckdosen für die Maschine"),
        Ok(german)
    );
    for text in [
        "Order +20 new input sockets for the machine",
        "Order 020 new input sockets for the machine",
        "Order 20.5 new input sockets for the machine",
        "Order 0 new input sockets for the machine",
        "Order 1000001 new input sockets for the machine",
        "Order 20 new input sockets for the machine and send it",
        "Order 20 new input sockets\nfor the machine",
    ] {
        assert!(Intent::parse(text).is_err(), "{text}");
    }
    assert!(Intent::parse(&format!("Order 20 new {} for the machine", "ä".repeat(121))).is_err());
    assert!(Intent::new(ArticleLookup::ExactSku("input sockets"), 20).is_err());
    assert!(Intent::new(ArticleLookup::ExactSku(ARTICLE.sku), 0).is_err());
}

#[test]
fn typed_and_structured_intents_make_the_same_repeatable_review_without_writes() {
    let evidence = fixture();
    let english = Intent::parse(ENGLISH).unwrap();
    let review = plan(&english, &origin(2), &evidence, Some(SCOPE)).unwrap();
    let mut structured_evidence = fixture();
    structured_evidence.articles.query = ArticleLookup::ExactSku(ARTICLE.sku);
    let structured = Intent::new(ArticleLookup::ExactSku(ARTICLE.sku), 20).unwrap();
    assert_eq!(
        plan(&structured, &origin(2), &structured_evidence, Some(SCOPE)).as_ref(),
        Ok(&review)
    );
    let german = Intent::parse(GERMAN).unwrap();
    let mut german_evidence = fixture();
    german_evidence.articles.query = ArticleLookup::ExactName("Eingangssteckdosen");
    german_evidence.articles.matches = &[Article {
        name: "Eingangssteckdosen",
        ..ARTICLE
    }];
    let german_review = plan(&german, &origin(2), &german_evidence, Some(SCOPE)).unwrap();
    assert_eq!(german_review.pieces, review.pieces);
    assert_eq!(german_review.command, review.command);
    assert_eq!(review.pieces, 20);
    assert_eq!(review.unit, "EA");
    assert_eq!(review.total_eur, "41.40");
    assert_eq!(review.machine, &PIN);
    assert_eq!(review.supplier.id, SUPPLIER);
    assert_eq!(review.tenant_id, SCOPE.tenant);
    assert_eq!(review.organization_id, SCOPE.organization);
    assert_eq!(review.actor_id, SCOPE.actor);
    assert_eq!(review.proposal_id, PROPOSAL);
    assert_eq!(
        review.command.path(),
        format!("/v1/procurement/proposals/by-plan/{PLAN}/terms")
    );
    assert_eq!(
        serde_json::to_value(&review.command.body).unwrap(),
        json!({
            "command_id": COMMAND,
            "expected_revision": 2,
            "lines": [{
                "sku": "INPUT-20",
                "revision": null,
                "supplier_id": SUPPLIER,
                "unit_price": "2.07"
            }]
        })
    );
    // Same command, scope and revision on repeat. There is no client, clock
    // or mutable store in the planning entry point.
    assert_eq!(
        plan(&english, &origin(2), &evidence, Some(SCOPE)),
        Ok(review)
    );
}

#[test]
fn planning_requires_each_scoped_read_and_terms_write_grant() {
    let evidence = fixture();
    let intent = Intent::parse(ENGLISH).unwrap();
    let planned = origin(2);
    for denied in [
        "master-data.article.read",
        "manufacturing.plan.read",
        "inventory.material-plan.read",
        "procurement.proposal.read",
        "procurement.proposal.terms.write",
        "procurement.purchase-order.read",
        "master-data.partner.read",
    ] {
        let identity = authorized_scope(&planned, true, |permission| {
            (permission != denied).then_some(SCOPE)
        });
        assert_eq!(
            plan(&intent, &planned, &evidence, identity),
            Err(Blocker::ActorDenied),
            "{denied}"
        );
    }
    let identity = authorized_scope(&planned, true, |_| Some(SCOPE));
    assert!(plan(&intent, &planned, &evidence, identity).is_ok());
}

#[test]
fn deny_before_exposing_ambiguous_evidence_for_other_scopes_or_actors() {
    let matches = [
        ARTICLE,
        Article {
            id: Uuid::from_u128(8),
            sku: "INPUT-21",
            ..ARTICLE
        },
    ];
    let mut evidence = fixture();
    evidence.articles.matches = &matches;
    let intent = Intent::parse(ENGLISH).unwrap();
    for scope in [
        None,
        Some(Scope {
            tenant: Uuid::from_u128(21),
            ..SCOPE
        }),
        Some(Scope {
            organization: Uuid::from_u128(22),
            ..SCOPE
        }),
        Some(Scope {
            actor: Uuid::from_u128(23),
            ..SCOPE
        }),
    ] {
        assert_eq!(
            plan(&intent, &origin(2), &evidence, scope),
            Err(Blocker::ActorDenied)
        );
    }
    assert_eq!(
        plan(&intent, &origin(2), &evidence, Some(SCOPE)),
        Err(Blocker::ArticleAmbiguous {
            matches: evidence.articles.matches,
            has_more: false,
        })
    );
    evidence.articles.matches = &[];
    assert_eq!(
        plan(&intent, &origin(2), &evidence, Some(SCOPE)),
        Err(Blocker::ArticleMissing)
    );
    evidence.articles.query = ArticleLookup::ExactName("wrong lookup");
    assert_eq!(
        plan(&intent, &origin(2), &evidence, Some(SCOPE)),
        Err(Blocker::ArticleReadMismatch)
    );
}

#[test]
fn missing_context_and_manual_origin_do_not_invent_a_plan() {
    let mut evidence = fixture();
    let intent = Intent::parse(ENGLISH).unwrap();
    // Even a perfectly matching plan cannot stand in for explicit manual origin.
    assert_eq!(
        plan(&intent, &Origin::Manual, &evidence, Some(SCOPE)),
        Err(Blocker::UnsupportedManualOrigin)
    );
    evidence.plan = None;
    assert_eq!(
        plan(&intent, &Origin::Manual, &evidence, Some(SCOPE)),
        Err(Blocker::UnsupportedManualOrigin)
    );
    assert_eq!(
        plan(&intent, &origin(2), &evidence, Some(SCOPE)),
        Err(Blocker::PlanMissing)
    );
    assert_eq!(
        plan(&intent, &Origin::Unselected, &evidence, Some(SCOPE)),
        Err(Blocker::PlanMissing)
    );
    evidence.machine = None;
    assert_eq!(
        plan(&intent, &origin(2), &evidence, Some(SCOPE)),
        Err(Blocker::MachineMissing)
    );
}

#[test]
fn terms_save_requires_the_complete_matching_immutable_plan() {
    let mut evidence = fixture();
    let intent = Intent::parse(ENGLISH).unwrap();
    let read = evidence.plan.as_mut().unwrap();
    read.proposal_lines = &[Shortage { pieces: 19, ..ROW }];
    read.uncovered_materials = read.proposal_lines;
    assert_eq!(
        plan(&intent, &origin(2), &evidence, Some(SCOPE)),
        Err(Blocker::ShortageDoesNotRepresentIntent)
    );

    evidence.plan.as_mut().unwrap().proposal_lines = &[
        ROW,
        Shortage {
            sku: "EXTRA",
            ..ROW
        },
    ];
    assert_eq!(
        plan(&intent, &origin(2), &evidence, Some(SCOPE)),
        Err(Blocker::ShortageDoesNotRepresentIntent)
    );
    evidence.plan.as_mut().unwrap().proposal.line_id = Uuid::from_u128(24);
    assert_eq!(
        plan(&intent, &origin(2), &evidence, Some(SCOPE)),
        Err(Blocker::PlanMismatch)
    );
}

#[test]
fn terms_are_bound_to_the_exact_plan_and_material_revision() {
    const REVISIONED: Shortage<'static> = Shortage {
        revision: Some("A"),
        ..ROW
    };
    let mut evidence = fixture();
    let intent = Intent::parse(ENGLISH).unwrap();
    let read = evidence.plan.as_mut().unwrap();
    read.proposal_lines = &[REVISIONED];
    read.uncovered_materials = read.proposal_lines;
    assert_eq!(
        plan(&intent, &origin(2), &evidence, Some(SCOPE)),
        Err(Blocker::OwnerStateUnavailable)
    );
    evidence.plan.as_mut().unwrap().terms = saved_price(&REVISIONED, "2.07");
    let review = plan(&intent, &origin(2), &evidence, Some(SCOPE)).unwrap();
    assert_eq!(
        serde_json::to_value(review.command.body).unwrap()["lines"][0]["revision"],
        "A"
    );
}

fn saved_price(
    row: &'static Shortage<'static>,
    eur_unit_price: &'static str,
) -> TermsRead<'static> {
    TermsRead::Saved {
        plan_id: PLAN,
        proposal_id: PROPOSAL,
        revision: 2,
        row,
        supplier_id: SUPPLIER,
        eur_unit_price,
    }
}

#[test]
fn changed_revision_issued_plan_and_missing_commercial_evidence_block_commands() {
    let mut evidence = fixture();
    let intent = Intent::parse(ENGLISH).unwrap();
    let check = |evidence: &Evidence<'_>, revision, expected: Blocker<'_>| {
        assert_eq!(
            plan(&intent, &origin(revision), evidence, Some(SCOPE)),
            Err(expected)
        );
    };
    check(
        &evidence,
        1,
        Blocker::RevisionChanged {
            expected: 1,
            latest: 2,
        },
    );
    evidence.plan.as_mut().unwrap().issuance = Issuance::Issued;
    check(&evidence, 2, Blocker::PlanAlreadyIssued);
    evidence.plan.as_mut().unwrap().issuance = Issuance::Unavailable;
    check(&evidence, 2, Blocker::OwnerStateUnavailable);
    evidence.plan.as_mut().unwrap().issuance = Issuance::NotIssued;
    evidence.partner.as_mut().unwrap().is_supplier = false;
    check(&evidence, 2, Blocker::SupplierUnavailable);
    evidence.partner = None;
    check(&evidence, 2, Blocker::SupplierUnavailable);
    evidence.plan.as_mut().unwrap().terms = TermsRead::NoSavedTerms;
    check(&evidence, 0, Blocker::PriceUnavailable);
    evidence.plan.as_mut().unwrap().terms = saved_price(&ROW, "2.071");
    check(&evidence, 2, Blocker::PriceUnavailable);
}
