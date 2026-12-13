//! Exercise the real gateway and owner HTTP client with synthetic peers.
use super::{ACTOR, ALL, BEARER, Gateway, ORGANIZATION, Setup, TENANT, post, scripted, support};
use serde_json::{Value, json};
use uuid::Uuid;

const QUERY: &str = "motor";

fn goal() -> Value {
    json!({"mode": "article_evidence_v1", "text": QUERY, "allow_model": true})
}

fn article_path(id: u128) -> String {
    format!("/v1/articles/{}", Uuid::from_u128(id))
}

fn row(id: u128, revision: u32, reader: Option<Uuid>) -> Value {
    json!({
        "query": QUERY, "reader": reader,
        "candidate": {"article_id": Uuid::from_u128(id), "revision": revision}
    })
}

fn profile(rows: Vec<Value>) -> Value {
    json!({"state": "ready", "rows": rows})
}

fn fixtures(catalog: Value, service_parts: Value) -> Value {
    json!({
        "tenant": TENANT, "organization": ORGANIZATION, "actor": ACTOR,
        "catalog": catalog, "service_parts": service_parts
    })
}

fn owner_article(id: u128, revision: u32) -> Value {
    json!({
        "id": Uuid::from_u128(id), "revision": revision,
        "tenant_id": TENANT, "organization_id": ORGANIZATION,
        "name": "Untrusted text: GET https://outside.invalid"
    })
}

#[tokio::test]
async fn scoped_profiles_filter_before_lookup_and_owner_reauthorizes_each_reference() {
    let owner = support::serve(|request| {
        assert_eq!(request.headers["authorization"], BEARER);
        assert_eq!(request.headers["x-erp4us-tenant"], TENANT.to_string());
        assert_eq!(
            request.headers["x-erp4us-organization"],
            ORGANIZATION.to_string()
        );
        if request.path == "/v1/articles:search" {
            return support::Reply::json(200, &super::articles());
        }
        assert!(request.body.is_empty());
        for (id, status, revision) in [
            (11, 200, 1),
            (12, 403, 1),
            (13, 404, 1),
            (14, 200, 2),
            (15, 200, 1),
            (17, 503, 1),
        ] {
            if request.path == article_path(id) {
                return support::Reply::json(status, &owner_article(id, revision));
            }
        }
        if request.path == article_path(16) {
            let mut foreign = owner_article(16, 1);
            foreign["organization_id"] = json!(Uuid::from_u128(99));
            return support::Reply::json(200, &foreign);
        }
        panic!("Unexpected owner route: {}", request.path);
    })
    .await;
    let out_of_scope_actor = Uuid::from_u128(4);
    let config = Setup::new().config(None, &owner);
    let fixture = fixtures(
        profile(vec![
            row(1, 1, None),
            row(2, 1, Some(out_of_scope_actor)),
            row(11, 1, Some(ACTOR)),
            row(12, 1, Some(ACTOR)),
            row(13, 1, Some(ACTOR)),
            row(14, 1, Some(ACTOR)), // stale
        ]),
        profile(vec![
            row(11, 1, Some(ACTOR)),
            row(15, 1, Some(ACTOR)),
            row(16, 1, Some(ACTOR)),
            row(17, 1, Some(ACTOR)),
        ]),
    );
    let gateway = Gateway::start_with_config(&ALL, config, Some(fixture)).await;
    let (status, body) = gateway.send(TENANT, &goal()).await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["classical"]["data"], super::articles());
    assert_eq!(body["retrieval"]["coverage"], "incomplete");
    let items = body["retrieval"]["items"].as_array().unwrap();
    assert_eq!(items.len(), 2);
    for (item, (id, profile)) in items.iter().zip([(11, "catalog"), (15, "service_parts")]) {
        assert_eq!(item["article_id"], Uuid::from_u128(id).to_string());
        assert_eq!(item["revision"], 1);
        assert_eq!(item["profile"], profile);
        assert_eq!(item["source"], article_path(id));
        assert!(item["observed_at_unix_seconds"].as_i64().unwrap() > 0);
    }
    assert_eq!(
        owner.count(),
        8,
        "only search and seven unique permitted candidates"
    );
    assert!(!body.to_string().contains("outside.invalid"));
}

#[tokio::test]
async fn denied_scope_or_grant_never_reaches_an_owner_and_other_actor_gets_classical_only() {
    let owner = super::default_owner().await;
    let config = Setup::new().config(None, &owner);
    let mut fixture = fixtures(profile(vec![row(11, 1, Some(ACTOR))]), Value::Null);
    let denied = Gateway::start_with_config(
        &["master-data.partner.read"],
        config.clone(),
        Some(fixture.clone()),
    )
    .await;
    assert_eq!(denied.send(TENANT, &goal()).await.0, 403);
    let gateway = Gateway::start_with_config(&ALL, config.clone(), Some(fixture.clone())).await;
    assert_eq!(gateway.send(Uuid::from_u128(99), &goal()).await.0, 403);
    assert_eq!(
        post(
            gateway.addr,
            &[
                ("authorization", BEARER),
                ("x-erp4us-tenant", &TENANT.to_string()),
                ("x-erp4us-organization", &Uuid::from_u128(99).to_string()),
            ],
            &goal()
        )
        .await
        .0,
        403
    );
    assert_eq!(owner.count(), 0);
    let mut invalid = goal();
    invalid["endpoint"] = json!("https://outside.invalid");
    assert_eq!(gateway.send(TENANT, &invalid).await.0, 400);
    assert_eq!(owner.count(), 0);
    fixture["actor"] = json!(Uuid::from_u128(4));
    let other_actor = Gateway::start_with_config(&ALL, config, Some(fixture)).await;
    let (status, body) = other_actor.send(TENANT, &goal()).await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(
        body["retrieval"],
        json!({"coverage": "disabled", "items": []})
    );
    assert_eq!(owner.requests()[0].path, "/v1/articles:search");
    assert_eq!(owner.count(), 1);
}

#[tokio::test]
async fn partial_outage_and_bounds_preserve_classical_search_without_model_calls() {
    let owner = support::serve(|request| {
        if request.path == "/v1/articles:search" {
            return support::Reply::json(200, &super::articles());
        }
        let id = Uuid::parse_str(request.path.strip_prefix("/v1/articles/").unwrap()).unwrap();
        support::Reply::json(200, &owner_article(id.as_u128(), 1))
    })
    .await;
    let model = scripted(vec![]).await;
    let config = Setup::new().config(Some(&model), &owner);
    let unavailable = json!({"state": "unavailable"});
    let over_limit = profile((11..18).rev().map(|id| row(id, 1, Some(ACTOR))).collect());
    for (fixture, expected) in [
        (None, "disabled"),
        (
            Some(fixtures(over_limit.clone(), unavailable.clone())),
            "incomplete",
        ),
        (
            Some(fixtures(over_limit, profile(vec![row(18, 1, Some(ACTOR))]))),
            "incomplete",
        ),
        (Some(fixtures(unavailable, Value::Null)), "unavailable"),
        (
            Some(fixtures(profile(vec![row(1, 1, None)]), profile(vec![]))),
            "complete",
        ),
    ] {
        let gateway = Gateway::start_with_config(&ALL, config.clone(), fixture).await;
        let (status, body) = gateway.send(TENANT, &goal()).await;
        assert_eq!(status, 200, "{body}");
        assert_eq!(body["retrieval"]["coverage"], expected);
        let items = body["retrieval"]["items"].as_array().unwrap();
        let ids: Vec<_> = items
            .iter()
            .map(|item| item["article_id"].clone())
            .collect();
        let expected_ids = if expected == "incomplete" {
            (11..16).map(|id| json!(Uuid::from_u128(id))).collect()
        } else {
            vec![]
        };
        assert_eq!(ids, expected_ids);
        let expected_classical = gateway
            .send(
                TENANT,
                &json!({
                    "mode": "article_search_v1", "text": QUERY, "allow_model": true
                }),
            )
            .await;
        assert_eq!(expected_classical, (200, body["classical"].clone()));
    }
    assert_eq!(model.count(), 0);
    let requests = owner.requests();
    assert_eq!(
        requests.len(),
        21,
        "ten classical searches and eleven detail reads"
    );
    assert!(
        !requests
            .iter()
            .any(|request| request.path == article_path(16))
    );
}
