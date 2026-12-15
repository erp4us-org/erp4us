use erp4us_article_catalog::{
    ClassRevision, Client, ClientError, Criterion, FACETS_MAX_BYTES, FacetKind, FacetQuery,
    OwnerError, Predicate, Response, Scope,
};
use serde_json::{Value, json};
use uuid::Uuid;

const SCOPE: Scope = Scope {
    tenant_id: Uuid::from_u128(0x10000000_0000_4000_8000_000000000001),
    organization_id: Uuid::from_u128(0x10000000_0000_4000_8000_000000000002),
};

fn fixture() -> Value {
    serde_json::from_str(include_str!(
        "fixtures/article-classification-facets-v1.json"
    ))
    .unwrap()
}

fn query() -> FacetQuery {
    let class =
        ClassRevision::new(Uuid::from_u128(0x20000000_0000_4000_8000_000000000001), 3).unwrap();
    FacetQuery::new(
        class,
        &[Criterion {
            attribute_id: Uuid::from_u128(0x20000000_0000_4000_8000_000000000005),
            predicate: Predicate::Boolean { value: false },
        }],
    )
    .unwrap()
}

#[test]
fn reads_all_typed_facets_with_exact_criteria_and_independent_opt_ins() {
    let fixture = fixture();
    let case = &fixture["exchanges"]["facets"];
    let mut client = Client::new(SCOPE, |scope, request| {
        assert_eq!(scope, SCOPE);
        assert_eq!(
            serde_json::to_value(request.http()).unwrap(),
            case["request"]
        );
        let headers: Vec<_> = request.opt_in_headers().collect();
        assert_eq!(headers.len(), 3);
        for (key, value) in headers {
            assert_eq!(fixture["headers"][key], value);
        }
        Ok::<_, ()>(Response {
            status: 200,
            location: None,
            body: serde_json::to_vec(&case["response"]).unwrap(),
        })
    });
    let facets = client.facets(&query()).unwrap();
    assert_eq!(facets.articles, 4);
    let FacetKind::Decimal {
        unit,
        min: Some(min),
        max: Some(max),
    } = &facets.attributes[1].kind
    else {
        panic!("expected decimal bounds");
    };
    assert_eq!(unit, "MM");
    assert_eq!(min.as_str(), "0.000001");
    assert_eq!(max.as_str(), "999999999999999999.999999");
    assert_eq!(facets.attributes[1].unknown, 1);
    assert!(matches!(
        facets.attributes[2].kind,
        FacetKind::Integer {
            min: None,
            max: None
        }
    ));
    let FacetKind::Boolean { values } = &facets.attributes[3].kind else {
        panic!("expected boolean counts");
    };
    assert!(values.iter().any(|entry| entry.value && entry.count == 0));
}

#[test]
fn rejects_mismatched_pin_bad_counts_types_and_oversized_results() {
    let fixture = fixture();
    let valid = &fixture["exchanges"]["facets"]["response"];
    for (pointer, replacement) in [
        ("/class_revision", json!(2)),
        ("/attributes/1/min", json!(0.000001)),
        ("/attributes/1/max", json!("0")),
        ("/attributes/1/unknown", json!(0)),
        ("/attributes/3/values/0/value", json!("true")),
        ("/attributes/3/values/0/count", json!(5)),
    ] {
        let mut body = valid.clone();
        *body.pointer_mut(pointer).unwrap() = replacement;
        let mut client = Client::new(SCOPE, |_, _| {
            Ok::<_, ()>(Response {
                status: 200,
                location: None,
                body: serde_json::to_vec(&body).unwrap(),
            })
        });
        assert!(
            matches!(client.facets(&query()), Err(ClientError::InvalidResponse)),
            "{pointer}"
        );
    }
    let mut client = Client::new(SCOPE, |_, _| {
        Ok::<_, ()>(Response {
            status: 200,
            location: None,
            body: vec![b' '; FACETS_MAX_BYTES + 1],
        })
    });
    assert!(matches!(
        client.facets(&query()),
        Err(ClientError::ResponseTooLarge)
    ));
    let mut denied = Client::new(SCOPE, |_, _| {
        Ok::<_, ()>(Response {
            status: 403,
            location: None,
            body: serde_json::to_vec(valid).unwrap(),
        })
    });
    assert!(matches!(
        denied.facets(&query()),
        Err(ClientError::Owner(OwnerError::Forbidden))
    ));
}
