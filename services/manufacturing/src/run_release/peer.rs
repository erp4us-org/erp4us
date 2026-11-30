//! Validate the bounded reply from the fixed Inventory owner. Scope and actor
//! come from the already verified request that the peer independently checks.

use super::{
    HeldInput, Item, MAX_INPUTS, MAX_PIECES, Observation, ReadinessFailure, http::ReadinessRequest,
};
use axum::http::{HeaderMap, HeaderValue, Request, StatusCode, header};
use erp4us_identity::{ORGANIZATION_HEADER, TENANT_HEADER};
use http_body_util::{BodyExt, Empty, Limited};
use hyper::body::Bytes;
use hyper_util::rt::TokioIo;
use serde::{Deserialize, Deserializer};
use std::{net::SocketAddr, time::Duration};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};
use tokio::{net::TcpStream, task::JoinSet, time::timeout};
use uuid::Uuid;

const MAX_BODY: usize = 8 * 1024;
const PEER_LIMIT: Duration = Duration::from_secs(3);

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Response {
    order_id: String,
    line_id: String,
    plan_id: String,
    sku: String,
    revision: String,
    output_pieces: String,
    unit: String,
    observed_at: String,
    state: State,
    inputs: Vec<Input>,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum State {
    Ready,
    Blocked,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Input {
    sku: String,
    #[serde(deserialize_with = "revision")]
    revision: Option<String>,
    required_pieces: String,
    held_pieces: String,
    missing_pieces: String,
}

fn revision<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<String>, D::Error> {
    Option::deserialize(deserializer)
}

fn pieces(value: &str, minimum: i32) -> Option<i32> {
    let count = value.parse::<i32>().ok()?;
    ((minimum..=MAX_PIECES).contains(&count) && value == count.to_string()).then_some(count)
}

fn request(input: &ReadinessRequest) -> Result<Request<()>, ReadinessFailure> {
    let run = &input.run;
    let revision = run
        .assembly
        .revision
        .as_deref()
        .ok_or(ReadinessFailure::Unavailable)?;
    if run.tenant != input.scope.tenant
        || run.organization != input.scope.organization
        || !run.assembly.valid()
    {
        return Err(ReadinessFailure::Unavailable);
    }
    Request::get(format!(
        "/v1/inventory/reservations/{}/{}/material-plan/execution-readiness/{}/{}",
        run.order, run.line, run.assembly.sku, revision,
    ))
    .header(header::AUTHORIZATION, &input.authorization)
    .header(TENANT_HEADER, input.scope.tenant.to_string())
    .header(ORGANIZATION_HEADER, input.scope.organization.to_string())
    .header(header::ACCEPT, "application/json")
    .body(())
    .map_err(|_| ReadinessFailure::Unavailable)
}

/// The caller supplies the configured owner address, never a browser origin.
/// A future runtime mount must confirm the shared issuer and actor bindings.
pub(super) async fn observe(
    owner: SocketAddr,
    input: ReadinessRequest,
) -> Result<Observation, ReadinessFailure> {
    let mut request = request(&input)?.map(|()| Empty::<Bytes>::new());
    request
        .headers_mut()
        .insert(header::HOST, HeaderValue::from_static("inventory"));
    request
        .headers_mut()
        .insert(header::CONNECTION, HeaderValue::from_static("close"));
    timeout(PEER_LIMIT, async {
        let stream = TcpStream::connect(owner)
            .await
            .map_err(|_| ReadinessFailure::Unavailable)?;
        let (mut peer, connection) = hyper::client::conn::http1::handshake(TokioIo::new(stream))
            .await
            .map_err(|_| ReadinessFailure::Unavailable)?;
        let mut connection_task = JoinSet::new();
        connection_task.spawn(connection);
        let response = peer
            .send_request(request)
            .await
            .map_err(|_| ReadinessFailure::Unavailable)?;
        let (head, body) = response.into_parts();
        if head.status != StatusCode::OK {
            return parse(&input, head.status, &head.headers, b"");
        }
        let body = Limited::new(body, MAX_BODY)
            .collect()
            .await
            .map_err(|_| ReadinessFailure::Unavailable)?
            .to_bytes();
        parse(&input, head.status, &head.headers, &body)
    })
    .await
    .map_err(|_| ReadinessFailure::Unavailable)?
}

fn parse(
    input: &ReadinessRequest,
    status: StatusCode,
    headers: &HeaderMap,
    body: &[u8],
) -> Result<Observation, ReadinessFailure> {
    let run = &input.run;
    let failure = ReadinessFailure::Unavailable;
    if run.tenant != input.scope.tenant || run.organization != input.scope.organization {
        return Err(failure);
    }
    match status {
        StatusCode::OK => {}
        StatusCode::FORBIDDEN => return Err(ReadinessFailure::Forbidden),
        StatusCode::NOT_FOUND => return Err(ReadinessFailure::NotFound),
        StatusCode::CONFLICT => return Err(ReadinessFailure::Ineligible),
        _ => return Err(failure),
    }
    let mut content = headers.get_all(header::CONTENT_TYPE).iter();
    if body.len() > MAX_BODY
        || content.next().and_then(|value| value.to_str().ok()) != Some("application/json")
        || content.next().is_some()
    {
        return Err(failure);
    }
    let response: Response =
        serde_json::from_slice(body).map_err(|_| ReadinessFailure::Unavailable)?;
    let plan = Uuid::try_parse(&response.plan_id).map_err(|_| ReadinessFailure::Unavailable)?;
    let output = Item {
        sku: response.sku,
        revision: Some(response.revision),
    };
    if response.order_id != run.order.to_string()
        || response.line_id != run.line.to_string()
        || output != run.assembly
        || plan.is_nil()
        || response.plan_id != plan.to_string()
        || response.unit != "EA"
        || !OffsetDateTime::parse(&response.observed_at, &Rfc3339)
            .is_ok_and(|at| at.offset().is_utc())
        || !(1..=MAX_INPUTS).contains(&response.inputs.len())
    {
        return Err(failure);
    }
    let output_pieces = pieces(&response.output_pieces, 1).ok_or(ReadinessFailure::Unavailable)?;
    let mut inputs: Vec<HeldInput> = Vec::with_capacity(response.inputs.len());
    for input in response.inputs {
        let item = Item {
            sku: input.sku,
            revision: input.revision,
        };
        let required = pieces(&input.required_pieces, 1).ok_or(ReadinessFailure::Unavailable)?;
        let held = pieces(&input.held_pieces, 0).ok_or(ReadinessFailure::Unavailable)?;
        let missing = pieces(&input.missing_pieces, 0).ok_or(ReadinessFailure::Unavailable)?;
        if !item.valid()
            || item == output
            || inputs.last().is_some_and(|prior| prior.item >= item)
            || required.checked_sub(held) != Some(missing)
        {
            return Err(failure);
        }
        inputs.push(HeldInput {
            item,
            required,
            held,
            missing,
        });
    }
    let ready = matches!(response.state, State::Ready);
    if ready != inputs.iter().all(|input| input.missing == 0) {
        return Err(failure);
    }
    Ok(Observation {
        run: run.clone(),
        observed_for: input.scope.actor,
        plan,
        output_pieces,
        ready,
        inputs,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::run_release::{Intent, Reject, instruct};
    use erp4us_identity::Scope;
    use serde_json::{Value, json};

    fn fixture() -> (Value, Intent, ReadinessRequest) {
        let sample: Value = serde_json::from_str(include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../contracts/examples/inventory/novamotion-frame-readiness-v1.json"
        )))
        .unwrap();
        let id = |key: &str| Uuid::parse_str(sample[key].as_str().unwrap()).unwrap();
        let scope = Scope {
            tenant: Uuid::new_v4(),
            organization: Uuid::new_v4(),
            actor: Uuid::new_v4(),
        };
        let intent = Intent::new(
            scope,
            id("order_id"),
            id("line_id"),
            Item {
                sku: "NM-1100".into(),
                revision: Some("A".into()),
            },
            Uuid::new_v4(),
            id("plan_id"),
        )
        .unwrap();
        let selection = ReadinessRequest {
            authorization: "Bearer synthetic-fixture".parse().unwrap(),
            scope,
            run: intent.run.clone(),
            expected_plan: intent.expected_plan,
        };
        (sample, intent, selection)
    }

    #[test]
    fn reads_inventory_fixture_and_does_not_turn_unavailable_or_foreign_evidence_into_ready() {
        let (sample, intent, selection) = fixture();
        let scope = selection.scope;
        let outgoing = request(&selection).unwrap();
        assert_eq!(outgoing.uri().host(), None);
        assert!(
            outgoing
                .uri()
                .path()
                .ends_with("/execution-readiness/NM-1100/A")
        );
        assert_eq!(
            outgoing.headers()[header::AUTHORIZATION],
            "Bearer synthetic-fixture"
        );
        assert_eq!(outgoing.headers()[TENANT_HEADER], scope.tenant.to_string());
        assert_eq!(
            outgoing.headers()[ORGANIZATION_HEADER],
            scope.organization.to_string()
        );
        assert_eq!(outgoing.headers().len(), 4);
        let mut headers = HeaderMap::new();
        headers.insert(header::CONTENT_TYPE, "application/json".parse().unwrap());
        let read = |body: &Value| {
            parse(
                &selection,
                StatusCode::OK,
                &headers,
                &serde_json::to_vec(body).unwrap(),
            )
        };
        let observed = read(&sample).unwrap();
        assert_eq!(observed.observed_for, intent.actor);
        assert_eq!(instruct(&intent, &observed), Err(Reject::InputsBlocked));

        let mut ready = sample.clone();
        ready["state"] = json!("ready");
        assert!(matches!(read(&ready), Err(ReadinessFailure::Unavailable)));
        ready["inputs"][0]["held_pieces"] = json!("20");
        ready["inputs"][0]["missing_pieces"] = json!("0");
        assert!(instruct(&intent, &read(&ready).unwrap()).is_ok());
        let mut stale = ready.clone();
        stale["plan_id"] = json!(Uuid::new_v4());
        assert_eq!(
            instruct(&intent, &read(&stale).unwrap()),
            Err(Reject::PlanChanged)
        );
        let mut foreign = ready.clone();
        foreign["line_id"] = json!(Uuid::new_v4());
        assert!(matches!(read(&foreign), Err(ReadinessFailure::Unavailable)));
        let mut absent_revision = ready;
        absent_revision["inputs"][0]
            .as_object_mut()
            .unwrap()
            .remove("revision");
        assert!(matches!(
            read(&absent_revision),
            Err(ReadinessFailure::Unavailable)
        ));

        for (status, expected) in [
            (StatusCode::NOT_FOUND, ReadinessFailure::NotFound),
            (StatusCode::CONFLICT, ReadinessFailure::Ineligible),
            (StatusCode::FORBIDDEN, ReadinessFailure::Forbidden),
            (StatusCode::UNAUTHORIZED, ReadinessFailure::Unavailable),
            (
                StatusCode::TEMPORARY_REDIRECT,
                ReadinessFailure::Unavailable,
            ),
        ] {
            assert!(
                matches!(parse(&selection, status, &headers, b""), Err(error) if error == expected)
            );
        }
    }

    #[tokio::test]
    async fn exchanges_only_one_scoped_get_over_the_fixed_peer_connection() {
        use axum::{Router, extract::Request as Incoming};
        use tokio::net::TcpListener;

        for (status, valid) in [
            (StatusCode::OK, true),
            (StatusCode::OK, false),
            (StatusCode::TEMPORARY_REDIRECT, false),
        ] {
            let (sample, intent, selection) = fixture();
            let scope = selection.scope;
            let path = request(&selection).unwrap().uri().to_owned();
            let body = if valid {
                sample.to_string()
            } else {
                " ".repeat(MAX_BODY + 1)
            };
            let app = Router::new().fallback(move |request: Incoming| async move {
                assert_eq!(request.method(), axum::http::Method::GET);
                assert_eq!(request.uri(), &path);
                assert_eq!(request.headers()[header::HOST], "inventory");
                assert_eq!(
                    request.headers()[header::AUTHORIZATION],
                    "Bearer synthetic-fixture"
                );
                assert_eq!(request.headers()[TENANT_HEADER], scope.tenant.to_string());
                assert_eq!(
                    request.headers()[ORGANIZATION_HEADER],
                    scope.organization.to_string()
                );
                (
                    status,
                    [
                        (header::CONTENT_TYPE, "application/json"),
                        (header::LOCATION, "http://example.invalid"),
                    ],
                    body,
                )
            });
            let socket = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let owner = socket.local_addr().unwrap();
            let mut server = JoinSet::new();
            server.spawn(async move { axum::serve(socket, app).await.unwrap() });
            let result = observe(owner, selection).await;
            if valid {
                assert_eq!(
                    instruct(&intent, &result.unwrap()),
                    Err(Reject::InputsBlocked)
                );
            } else {
                assert!(matches!(result, Err(ReadinessFailure::Unavailable)));
            }
        }
    }
}
