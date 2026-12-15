use super::{
    ARTICLE_ID, BEARER_HEADER, Exchange, SCOPE, SUCCESS_HEADERS, TEST_DEADLINE, listener, ok,
    owner, peer, reply,
};
use erp4us_article_catalog::workspace::{Client, Coverage, Error, Profile, SearchResult};
use serde_json::{Value, json};
use uuid::Uuid;

const TEXT: &str = "  Gear & \"kit\"  ";
const SEARCH_PATH: &str = "/v1/articles:search";
const SEARCH_MODE: &str = "article_search_v1";
const PREVIEW_MODE: &str = "article_evidence_v1";
const OBSERVED_AT: i64 = 1_791_400_123;

fn goal(mode: &str, response: String) -> Exchange {
    Exchange::new(
        "/v1/workspace/goals",
        Some(json!({"text":TEXT,"mode":mode,"allow_model":false})),
        response,
    )
}

fn no_match() -> Value {
    json!({"kind":"no_match","source":"deterministic","evidence":SEARCH_PATH})
}

fn answer(matches: &[Value], truncated: bool) -> Value {
    json!({"kind":"answer","source":"deterministic","evidence":SEARCH_PATH,
           "data":{"matches":matches,"truncated":truncated}})
}

fn preview(classical: Value, coverage: &str, items: &[Value]) -> Value {
    json!({"kind":"article_evidence","classical":classical,
           "retrieval":{"coverage":coverage,"items":items}})
}

fn evidence(id: Uuid) -> Value {
    json!({"article_id":id,"revision":9,"profile":"service_parts",
           "source":format!("/v1/articles/{id}"),"observed_at_unix_seconds":OBSERVED_AT})
}

#[tokio::test]
async fn selects_modes_and_preserves_classical_and_retrieval_outcomes() {
    let rows = [
        json!({"id":ARTICLE_ID,"sku":"GEAR","name":"Gear","revision":8}),
        json!({"id":Uuid::from_u128(4),"sku":"ASSEMBLY","name":"Gear kit","revision":1}),
    ];
    let classical = answer(&rows, false);
    let scenarios = [
        ("disabled", Coverage::Disabled, vec![]),
        ("unavailable", Coverage::Unavailable, vec![]),
        (
            "incomplete",
            Coverage::Incomplete,
            vec![evidence(ARTICLE_ID)],
        ),
        (
            "complete",
            Coverage::CompleteWithinBounds,
            vec![evidence(ARTICLE_ID)],
        ),
    ];
    let listener = listener().await;
    let peer = peer(&listener, TEST_DEADLINE);
    let mut exchanges = vec![
        goal(SEARCH_MODE, ok(&classical)),
        goal(SEARCH_MODE, ok(&answer(&[], true))),
        goal(SEARCH_MODE, ok(&no_match())),
        goal(PREVIEW_MODE, ok(&preview(no_match(), "complete", &[]))),
    ];
    for (coverage, _, items) in &scenarios {
        exchanges.push(goal(
            PREVIEW_MODE,
            ok(&preview(classical.clone(), coverage, items)),
        ));
    }
    let server = owner(listener, exchanges);
    let client = Client::new(&peer, &BEARER_HEADER, SCOPE);
    let ranked = client.search(TEXT).await.unwrap();
    assert_eq!(ranked.evidence_path(), SEARCH_PATH);
    let SearchResult::Answer(ranked) = ranked else {
        panic!("expected ranked results")
    };
    assert_eq!(
        ranked
            .matches
            .iter()
            .map(|row| row.sku.as_str())
            .collect::<Vec<_>>(),
        ["GEAR", "ASSEMBLY"]
    );
    assert!(!ranked.truncated);
    assert!(
        matches!(client.search(TEXT).await.unwrap(), SearchResult::Answer(result)
                     if result.matches.is_empty() && result.truncated)
    );
    assert!(matches!(
        client.search(TEXT).await.unwrap(),
        SearchResult::NoMatch
    ));
    let empty = client.article_evidence_preview(TEXT).await.unwrap();
    assert!(matches!(empty.classical, SearchResult::NoMatch));
    assert_eq!(empty.retrieval.coverage(), Coverage::CompleteWithinBounds);
    assert!(empty.retrieval.items().is_empty());
    for (_, expected, items) in scenarios {
        let result = client.article_evidence_preview(TEXT).await.unwrap();
        let SearchResult::Answer(classical) = result.classical else {
            panic!("lost classical results")
        };
        assert_eq!(classical.matches, ranked.matches);
        assert_eq!(classical.truncated, ranked.truncated);
        assert_eq!(result.retrieval.coverage(), expected);
        assert_eq!(result.retrieval.items().len(), items.len());
        if let [item] = result.retrieval.items() {
            assert_eq!(item.profile(), Profile::ServiceParts);
            assert_eq!(item.article_id(), ARTICLE_ID);
            // Evidence has its own verified revision and may differ from the ranked search.
            assert_eq!(item.revision(), 9);
            assert_eq!(item.source(), format!("/v1/articles/{ARTICLE_ID}"));
            assert_eq!(item.observed_at_unix_seconds(), OBSERVED_AT);
        }
    }
    server.await.unwrap();
}

#[tokio::test]
async fn rejects_invalid_modes_search_bounds_and_unbound_evidence() {
    let mut wrong_classical_source = no_match();
    wrong_classical_source["source"] = json!("model");
    let mut wrong_classical_path = no_match();
    wrong_classical_path["evidence"] = json!("/v1/partners:search");
    let too_many = (1..=11)
        .map(|id| json!({"id":Uuid::from_u128(id),"sku":"GEAR","name":"Gear","revision":1}))
        .collect::<Vec<_>>();
    let search_failures = [
        wrong_classical_source,
        wrong_classical_path,
        answer(&too_many, false),
        answer(&[], false),
        preview(no_match(), "disabled", &[]),
    ];
    let mut preview_failures = vec![
        no_match(),
        preview(no_match(), "disabled", &[evidence(ARTICLE_ID)]),
        preview(no_match(), "unavailable", &[evidence(ARTICLE_ID)]),
        preview(no_match(), "unknown", &[]),
        preview(
            no_match(),
            "complete",
            &[evidence(ARTICLE_ID), evidence(ARTICLE_ID)],
        ),
        preview(
            no_match(),
            "complete",
            &(1..=6)
                .map(|id| evidence(Uuid::from_u128(id)))
                .collect::<Vec<_>>(),
        ),
        preview(no_match(), "complete", &[evidence(Uuid::nil())]),
    ];
    for (field, invalid) in [
        (
            "source",
            json!(format!("/v1/articles/{}", Uuid::from_u128(4))),
        ),
        (
            "source",
            json!(format!("/v1/articles/{ARTICLE_ID}?view=extra")),
        ),
        (
            "source",
            json!(format!("https://example.invalid/v1/articles/{ARTICLE_ID}")),
        ),
        ("revision", json!(0)),
        ("observed_at_unix_seconds", json!(null)),
        ("profile", json!("unreviewed")),
    ] {
        let mut row = evidence(ARTICLE_ID);
        row[field] = invalid;
        preview_failures.push(preview(no_match(), "complete", &[row]));
    }
    let listener = listener().await;
    let peer = peer(&listener, TEST_DEADLINE);
    let exchanges = search_failures
        .iter()
        .map(|body| goal(SEARCH_MODE, ok(body)))
        .chain(
            preview_failures
                .iter()
                .map(|body| goal(PREVIEW_MODE, ok(body))),
        )
        .collect();
    let server = owner(listener, exchanges);
    let client = Client::new(&peer, &BEARER_HEADER, SCOPE);
    for invalid in search_failures {
        assert!(
            matches!(client.search(TEXT).await, Err(Error::InvalidResponse)),
            "{invalid}"
        );
    }
    for invalid in preview_failures {
        assert!(
            matches!(
                client.article_evidence_preview(TEXT).await,
                Err(Error::InvalidResponse)
            ),
            "{invalid}"
        );
    }
    server.await.unwrap();
}

#[tokio::test]
async fn preserves_status_and_requires_bounded_uncached_json() {
    let listener = listener().await;
    let peer = peer(&listener, TEST_DEADLINE);
    let statuses = [302, 401, 403, 422, 429, 503];
    let mut exchanges = statuses
        .iter()
        .map(|status| {
            goal(
                PREVIEW_MODE,
                format!(
                    "HTTP/1.1 {status} fixture\r\n\
                     Location: /synthetic-location\r\n\
                     Content-Length: 1000000\r\n\r\nsynthetic-owner-body"
                ),
            )
        })
        .collect::<Vec<_>>();
    let malformed_headers = [
        "Content-Type: application/json\r\n",
        "Content-Type: application/json; charset=utf-8\r\nCache-Control: no-store\r\n",
        "Content-Type: application/json\r\nCache-Control: no-store\r\ncache-control: no-store\r\n",
    ];
    let body = no_match().to_string();
    exchanges.extend(
        malformed_headers
            .iter()
            .map(|headers| goal(SEARCH_MODE, reply("200 OK", headers, &body))),
    );
    exchanges.push(goal(
        SEARCH_MODE,
        format!("HTTP/1.1 200 OK\r\n{SUCCESS_HEADERS}Content-Length: 262145\r\n\r\n"),
    ));
    let server = owner(listener, exchanges);
    let client = Client::new(&peer, &BEARER_HEADER, SCOPE);
    assert!(matches!(client.search(" \t").await, Err(Error::Input(_))));
    for status in statuses {
        let error = client.article_evidence_preview(TEXT).await.unwrap_err();
        assert!(matches!(error, Error::Status(actual) if actual == status));
        assert!(!format!("{error} {error:?}").contains("synthetic-"));
    }
    for headers in malformed_headers {
        assert!(
            matches!(client.search(TEXT).await, Err(Error::InvalidResponse)),
            "{headers:?}"
        );
    }
    assert!(matches!(
        client.search(TEXT).await,
        Err(Error::ResponseTooLarge)
    ));
    server.await.unwrap();
}
