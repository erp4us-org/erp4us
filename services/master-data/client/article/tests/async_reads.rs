#![cfg(feature = "hyper-transport")]

#[path = "support/workspace_goals.rs"]
mod workspace_goals;

use erp4us_article_catalog::{
    AsyncClient, CatalogClassification, CatalogFilters, CatalogOptions, CatalogRequest,
    ClassRevision, ClientError, Criterion, Lifecycle, NewDocumentUse, OwnerError, Predicate, Scope,
    ValidationError,
};
use erp4us_owner_http::hyper_transport::{Error, HeaderValue, Peer};
use serde_json::{Value, json};
use std::{io::ErrorKind, time::Duration};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::{TcpListener, TcpStream},
    task::JoinHandle,
    time::timeout,
};
use uuid::Uuid;

const SCOPE: Scope = Scope {
    tenant_id: Uuid::from_u128(1),
    organization_id: Uuid::from_u128(2),
};
const FOREIGN_COMPANY: Scope = Scope {
    organization_id: Uuid::from_u128(20),
    ..SCOPE
};
const FOREIGN_TENANT: Scope = Scope {
    tenant_id: Uuid::from_u128(21),
    ..SCOPE
};
const ARTICLE_ID: Uuid = Uuid::from_u128(3);
const BEARER: &str = "bEaReR synthetic-manufacturing-actor";
static BEARER_HEADER: HeaderValue = HeaderValue::from_static(BEARER);
const LOOKUP: &str = "/v1/articles:find-by-sku?sku=GEAR";
const CATALOG: &str = "/v1/articles:catalog";
const SUCCESS_HEADERS: &str = "Content-Type: application/json\r\nCache-Control: no-store\r\n";
const TEST_DEADLINE: Duration = Duration::from_secs(3);

fn fixture() -> Value {
    serde_json::from_str(include_str!("fixtures/async-reads-v1.json")).unwrap()
}

fn catalog_request() -> CatalogRequest {
    CatalogRequest::new(CatalogOptions {
        query: Some("GEAR".into()),
        filters: CatalogFilters {
            has_image: Some(false),
            ..CatalogFilters::default()
        },
        limit: Some(1),
        ..CatalogOptions::default()
    })
    .unwrap()
}

async fn listener() -> TcpListener {
    TcpListener::bind("127.0.0.1:0").await.unwrap()
}

fn peer(listener: &TcpListener, deadline: Duration) -> Peer {
    Peer::new(
        &listener.local_addr().unwrap().to_string(),
        "fixture-master-data",
        deadline,
    )
    .unwrap()
}

struct Exchange {
    target: String,
    request: Option<Value>,
    scope: Scope,
    reply: String,
}

impl Exchange {
    fn new(target: &str, request: Option<Value>, reply: String) -> Self {
        Self {
            target: target.into(),
            request,
            scope: SCOPE,
            reply,
        }
    }
}

async fn read_request(
    listener: &TcpListener,
    target: &str,
    request: Option<Value>,
    scope: Scope,
) -> TcpStream {
    let (mut stream, _) = listener.accept().await.unwrap();
    let mut reader = BufReader::new(&mut stream);
    let mut head = Vec::new();
    while !head.ends_with(b"\r\n\r\n") {
        assert!(reader.read_until(b'\n', &mut head).await.unwrap() > 0);
        assert!(head.len() < 4096);
    }
    let head = String::from_utf8(head).unwrap();
    let mut lines = head.lines();
    let method = if request.is_some() { "POST" } else { "GET" };
    assert_eq!(
        lines.next(),
        Some(format!("{method} {target} HTTP/1.1").as_str())
    );
    let headers: Vec<_> = lines.filter_map(|line| line.split_once(": ")).collect();
    let header = |name: &str| {
        let values: Vec<_> = headers
            .iter()
            .filter(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| *value)
            .collect();
        let [value] = values.as_slice() else {
            panic!("expected exactly one {name} header");
        };
        *value
    };
    assert_eq!(header("Host"), "fixture-master-data");
    assert_eq!(header("Authorization"), BEARER);
    for (name, value) in scope.headers() {
        assert_eq!(header(name), value);
    }
    assert!(!headers.iter().any(|(name, _)| {
        name.to_ascii_lowercase()
            .starts_with("x-erp4us-classification-")
    }));
    if let Some(expected) = request {
        assert_eq!(header("Content-Type"), "application/json");
        let length: usize = header("Content-Length").parse().unwrap();
        assert!(length <= 8192);
        let mut bytes = vec![0; length];
        reader.read_exact(&mut bytes).await.unwrap();
        assert_eq!(serde_json::from_slice::<Value>(&bytes).unwrap(), expected);
    } else {
        assert_eq!(header("Accept"), "application/json");
        assert!(reader.buffer().is_empty());
    }
    stream
}

async fn assert_closed(stream: &mut TcpStream) {
    match stream.read(&mut [0]).await {
        Ok(0) => (),
        Err(error) if error.kind() == ErrorKind::ConnectionReset => (),
        other => panic!("expected the Article client to close the exchange: {other:?}"),
    }
}

fn owner(listener: TcpListener, exchanges: Vec<Exchange>) -> JoinHandle<()> {
    tokio::spawn(async move {
        timeout(TEST_DEADLINE, async {
            for exchange in exchanges {
                let mut stream = read_request(
                    &listener,
                    &exchange.target,
                    exchange.request,
                    exchange.scope,
                )
                .await;
                stream.write_all(exchange.reply.as_bytes()).await.unwrap();
                assert_closed(&mut stream).await;
            }
        })
        .await
        .expect("loopback exchanges did not finish");
    })
}

fn reply(status: &str, headers: &str, body: &str) -> String {
    format!(
        "HTTP/1.1 {status}\r\n{headers}Content-Length: {}\r\n\r\n{body}",
        body.len()
    )
}

fn ok(body: &Value) -> String {
    reply("200 OK", SUCCESS_HEADERS, &body.to_string())
}

#[tokio::test]
async fn sends_scoped_exact_lookup_detail_and_live_catalog_pages() {
    let fixture = fixture();
    let catalog = &fixture["catalog"];
    let mut next_query = catalog["query"].clone();
    next_query["after"] = catalog["first"]["next_after"].clone();
    let listener = listener().await;
    let peer = peer(&listener, TEST_DEADLINE);
    let server = owner(
        listener,
        vec![
            Exchange::new(LOOKUP, None, ok(&fixture["lookup"]["response"])),
            Exchange::new(
                &format!("/v1/articles/{ARTICLE_ID}"),
                None,
                ok(&fixture["lookup"]["response"]),
            ),
            Exchange::new(
                CATALOG,
                Some(catalog["query"].clone()),
                ok(&catalog["first"]),
            ),
            Exchange::new(CATALOG, Some(next_query), ok(&catalog["last"])),
        ],
    );
    let client = AsyncClient::new(&peer, &BEARER_HEADER, SCOPE);
    let article = client.find_by_sku("GEAR").await.unwrap();
    assert_eq!(article.scope(), SCOPE);
    assert_eq!(article.article.id, ARTICLE_ID);
    assert_eq!(article.article.revision, 8);
    assert_eq!(article.created_by, Uuid::from_u128(9));
    assert_eq!(client.detail(ARTICLE_ID).await.unwrap(), article);

    let first = client.catalog(&catalog_request()).await.unwrap();
    let [item] = first.page.items.as_slice() else {
        panic!("expected one catalog row");
    };
    assert_eq!(item.article, article.article);
    assert_eq!(item.management.facts.lifecycle, Lifecycle::PhaseOut);
    assert_eq!(
        item.management.new_document_use,
        NewDocumentUse::Discouraged
    );
    assert_eq!(item.management.replacement_count, 2);
    let next = first.next.unwrap();
    for other in [FOREIGN_TENANT, FOREIGN_COMPANY] {
        assert!(matches!(
            AsyncClient::new(&peer, &BEARER_HEADER, other)
                .catalog(&next)
                .await,
            Err(ClientError::ScopeMismatch)
        ));
    }
    let last = client.catalog(&next).await.unwrap();
    assert_eq!(last.page.items[0].article.sku, "GEAR-SHIM");
    assert_eq!(
        last.page.items[0].management.facts.lifecycle,
        Lifecycle::Blocked
    );
    assert_eq!(
        last.page.items[0].management.new_document_use,
        NewDocumentUse::Denied
    );
    assert!(last.next.is_none());
    server.await.unwrap();
}

#[tokio::test]
async fn preserves_owner_status_without_reading_error_bodies() {
    let fixture = fixture();
    let request = &fixture["catalog"]["query"];
    let cases = [
        ("401 Unauthorized", OwnerError::Unauthorized, SCOPE),
        ("403 Forbidden", OwnerError::Forbidden, FOREIGN_TENANT),
        ("404 Not Found", OwnerError::NotFound, FOREIGN_COMPANY),
        ("503 Service Unavailable", OwnerError::Unavailable, SCOPE),
    ];
    let listener = listener().await;
    let peer = peer(&listener, TEST_DEADLINE);
    let mut exchanges = Vec::new();
    for (status, _, scope) in cases {
        // The server does not send the advertised bytes. Status must win
        // over body timeouts, parse errors and response-size errors.
        let wire = format!("HTTP/1.1 {status}\r\nContent-Length: 1000000\r\n\r\n");
        for (target, body) in [(LOOKUP, None), (CATALOG, Some(request.clone()))] {
            exchanges.push(Exchange {
                scope,
                ..Exchange::new(target, body, wire.clone())
            });
        }
    }
    exchanges.push(Exchange::new(
        CATALOG,
        Some(request.clone()),
        ok(&json!({"items": [], "next_after": null, "truncated": false})),
    ));
    let server = owner(listener, exchanges);
    for (_, expected, scope) in cases {
        let client = AsyncClient::new(&peer, &BEARER_HEADER, scope);
        assert!(matches!(client.find_by_sku("GEAR").await,
            Err(ClientError::Owner(error)) if error == expected));
        assert!(matches!(client.catalog(&catalog_request()).await,
            Err(ClientError::Owner(error)) if error == expected));
    }
    let empty = AsyncClient::new(&peer, &BEARER_HEADER, SCOPE)
        .catalog(&catalog_request())
        .await
        .unwrap();
    assert!(empty.page.items.is_empty() && empty.next.is_none());
    server.await.unwrap();
}

#[tokio::test]
async fn rejects_malformed_lookup_and_catalog_data() {
    let fixture = fixture();
    let article = &fixture["lookup"]["response"];
    let catalog = &fixture["catalog"];
    let listener = listener().await;
    let peer = peer(&listener, TEST_DEADLINE);
    let mut exchanges = vec![
        Exchange::new(LOOKUP, None, reply("200 OK", SUCCESS_HEADERS, "{")),
        Exchange::new(
            LOOKUP,
            None,
            reply(
                "200 OK",
                "Content-Type: application/json\r\n",
                &article.to_string(),
            ),
        ),
    ];
    for (field, value) in [
        ("sku", json!("GEAR-SHIM")),
        ("id", json!(Uuid::nil())),
        ("name", json!(" ")),
        ("revision", json!(0)),
        ("schema_version", json!(2)),
        ("tenant_id", json!(FOREIGN_TENANT.tenant_id)),
        ("organization_id", json!(FOREIGN_COMPANY.organization_id)),
    ] {
        let mut malformed = article.clone();
        malformed[field] = value;
        exchanges.push(Exchange::new(LOOKUP, None, ok(&malformed)));
    }
    let mut wrong_cursor = catalog["first"].clone();
    wrong_cursor["next_after"]["sku"] = json!("GEAR-SHIM");
    let mut invalid_facts = catalog["first"].clone();
    invalid_facts["items"][0]["management"]["replacement_count"] = json!(2.5);
    for body in [wrong_cursor, invalid_facts] {
        exchanges.push(Exchange::new(
            CATALOG,
            Some(catalog["query"].clone()),
            ok(&body),
        ));
    }
    let server = owner(listener, exchanges);
    let client = AsyncClient::new(&peer, &BEARER_HEADER, SCOPE);
    for _ in 0..7 {
        assert!(matches!(
            client.find_by_sku("GEAR").await,
            Err(ClientError::InvalidResponse)
        ));
    }
    for _ in 0..2 {
        assert!(matches!(
            client.find_by_sku("GEAR").await,
            Err(ClientError::ScopeMismatch)
        ));
    }
    assert!(matches!(
        client.catalog(&catalog_request()).await,
        Err(ClientError::InvalidPosition)
    ));
    assert!(matches!(
        client.catalog(&catalog_request()).await,
        Err(ClientError::InvalidResponse)
    ));
    server.await.unwrap();
}

#[tokio::test]
async fn rejects_oversize_content_length_and_chunked_bodies_before_decode() {
    let fixture = fixture();
    let listener = listener().await;
    let peer = peer(&listener, TEST_DEADLINE);
    let server = owner(
        listener,
        vec![
            Exchange::new(
                LOOKUP,
                None,
                format!("HTTP/1.1 200 OK\r\n{SUCCESS_HEADERS}Content-Length: 4097\r\n\r\n"),
            ),
            Exchange::new(
                CATALOG,
                Some(fixture["catalog"]["query"].clone()),
                format!(
                    "HTTP/1.1 200 OK\r\n{SUCCESS_HEADERS}Transfer-Encoding: chunked\r\n\r\n10000\r\n{}\r\n1\r\nx\r\n",
                    "x".repeat(65_536)
                ),
            ),
        ],
    );
    let client = AsyncClient::new(&peer, &BEARER_HEADER, SCOPE);
    assert!(matches!(
        client.find_by_sku("GEAR").await,
        Err(ClientError::ResponseTooLarge)
    ));
    assert!(matches!(
        client.catalog(&catalog_request()).await,
        Err(ClientError::ResponseTooLarge)
    ));
    server.await.unwrap();
}

#[tokio::test]
async fn rejects_invalid_scope_sku_and_classified_catalog_without_contacting_owner() {
    let listener = listener().await;
    let peer = peer(&listener, TEST_DEADLINE);
    let client = AsyncClient::new(&peer, &BEARER_HEADER, SCOPE);
    assert!(matches!(
        client.find_by_sku("gear").await,
        Err(ClientError::InvalidRequest(ValidationError::Sku))
    ));
    let nil_scope = Scope {
        tenant_id: Uuid::nil(),
        ..SCOPE
    };
    assert!(matches!(
        AsyncClient::new(&peer, &BEARER_HEADER, nil_scope)
            .find_by_sku("GEAR")
            .await,
        Err(ClientError::ScopeMismatch)
    ));

    let class = ClassRevision::new(Uuid::from_u128(12), 1).unwrap();
    let criteria = vec![Criterion {
        attribute_id: Uuid::from_u128(13),
        predicate: Predicate::Boolean { value: true },
    }];
    for criteria in [vec![], criteria] {
        let request = CatalogRequest::new(CatalogOptions {
            classification: Some(CatalogClassification::new(class, criteria).unwrap()),
            ..CatalogOptions::default()
        })
        .unwrap();
        assert!(matches!(
            client.catalog(&request).await,
            Err(ClientError::ClassificationUnsupported)
        ));
    }
    assert!(
        timeout(Duration::from_millis(30), listener.accept())
            .await
            .is_err()
    );
}

#[tokio::test]
async fn deadline_and_caller_cancellation_close_a_stalled_exchange() {
    let timeout_listener = listener().await;
    let timeout_peer = peer(&timeout_listener, Duration::from_millis(300));
    let headers = format!("HTTP/1.1 200 OK\r\n{SUCCESS_HEADERS}Content-Length: 1000\r\n\r\n");
    let server = owner(
        timeout_listener,
        vec![Exchange::new(LOOKUP, None, headers.clone())],
    );
    let client = AsyncClient::new(&timeout_peer, &BEARER_HEADER, SCOPE);
    assert!(matches!(
        client.find_by_sku("GEAR").await,
        Err(ClientError::Transport(Error::Timeout))
    ));
    server.await.unwrap();

    let cancel_listener = listener().await;
    let cancel_peer = peer(&cancel_listener, TEST_DEADLINE);
    let server_and_client = async {
        let client = AsyncClient::new(&cancel_peer, &BEARER_HEADER, SCOPE);
        let mut stream = {
            let request = client.find_by_sku("GEAR");
            tokio::pin!(request);
            tokio::select! {
                result = &mut request => panic!("exchange finished before cancellation: {result:?}"),
                stream = read_request(&cancel_listener, LOOKUP, None, SCOPE) => stream,
            }
        };
        assert_closed(&mut stream).await;
    };
    timeout(TEST_DEADLINE, server_and_client).await.unwrap();
}
