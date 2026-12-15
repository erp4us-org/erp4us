use erp4us_article_catalog::{
    CatalogClassification, CatalogFilters, CatalogOptions, CatalogRequest, ClassRevision, Client,
    ClientError, Criterion, ImageContentType, ImageDescription, ImageHttp, ImageVariant, Lifecycle,
    LifecycleChange, ManagementHistoryRequest, Method, OwnerError, Predicate, Request, Response,
    Scope, ValidationError, WriteError, article_path,
};
use serde_json::{Value, json};
use std::num::NonZeroUsize;
use uuid::Uuid;

const ARTICLE: Uuid = Uuid::from_u128(3);
const IMAGE: Uuid = Uuid::from_u128(4);
const SCOPE: Scope = Scope {
    tenant_id: Uuid::from_u128(1),
    organization_id: Uuid::from_u128(2),
};
const FOREIGN: Scope = Scope {
    organization_id: Uuid::from_u128(5),
    ..SCOPE
};

fn reply(status: u16, body: Value) -> Response {
    Response {
        status,
        location: None,
        body: serde_json::to_vec(&body).unwrap(),
    }
}

#[test]
fn catalog_retains_exact_filters_and_opt_in_on_scoped_pages() {
    let spec = CatalogRequest::new(CatalogOptions {
        filters: CatalogFilters {
            lifecycle: vec![Lifecycle::Active],
            preferred: Some(false),
            has_image: Some(false),
            ..Default::default()
        },
        classification: Some(
            CatalogClassification::new(
                ClassRevision::new(Uuid::from_u128(6), 7).unwrap(),
                vec![Criterion {
                    attribute_id: Uuid::from_u128(8),
                    predicate: Predicate::Boolean { value: false },
                }],
            )
            .unwrap(),
        ),
        limit: Some(1),
        ..Default::default()
    })
    .unwrap();
    let position = json!({"sku":"SDK-1","name":"Fixture part"});
    let mut client = Client::new(SCOPE, |scope, request: Request| {
        assert_eq!(scope, SCOPE);
        assert_eq!(
            request.opt_in_header(),
            Some(("X-Erp4us-Classification-Types", "boolean"))
        );
        assert_eq!(request.http().path, "/v1/articles:catalog");
        assert_eq!(request.http().method, Method::Post);
        let body = request.http().body.as_ref().unwrap();
        assert_eq!(
            body["filters"],
            json!({"lifecycle":["active"],"preferred":false,"has_image":false})
        );
        assert_eq!(
            body["classification"],
            json!({
                "class_id":Uuid::from_u128(6),"class_revision":7,
                "criteria":[{"attribute_id":Uuid::from_u128(8),"type":"boolean","value":false}]
            })
        );
        let page = if let Some(after) = body.get("after") {
            assert_eq!(after, &position);
            json!({"items":[],"next_after":null,"truncated":false})
        } else {
            json!({"items":[{
                "id": ARTICLE, "sku":"SDK-1","name":"Fixture part","revision":1,
                "primary_image":null,
                "management":{
                    "lifecycle":"active","new_document_use":"allowed","standard_kind":"regular",
                    "standard_references":[],"preferred":false,"has_image":false,
                    "image_count":0,"replacement_count":0
                }
            }],"next_after":position,"truncated":false})
        };
        Ok::<_, ()>(reply(200, page))
    });
    let first = client.catalog(&spec).unwrap();
    assert!(first.page.items[0].primary_image.is_none());
    let next = first.next.unwrap();
    let mut foreign = Client::new(FOREIGN, |_, _| -> Result<_, ()> {
        panic!("cross-company continuation reached the adapter")
    });
    assert!(matches!(
        foreign.catalog(&next),
        Err(ClientError::ScopeMismatch)
    ));
    assert!(client.catalog(&next).unwrap().next.is_none());
}

#[test]
fn history_rejects_nonadvancing_and_mismatched_cursors() {
    let start = ManagementHistoryRequest::new(ARTICLE, Some(1)).unwrap();
    let mut calls = 0;
    let mut client = Client::new(SCOPE, |_, request: Request| {
        calls += 1;
        let query = if calls == 1 {
            json!({"limit":1})
        } else {
            json!({"limit":1,"before_revision":3})
        };
        assert_eq!(request.http().query, Some(query));
        let facts = json!({"lifecycle":"active","standard_kind":"regular","standard_references":[],"preferred":false});
        Ok::<_, ()>(reply(
            200,
            json!({
                "items":[{"kind":"policy","article_revision":3,"before":facts,"after":facts,
                          "preference_cleared":false,"actor":SCOPE.tenant_id,"at":"2026-01-01T00:00:00Z"}],
                "next_before_revision":3
            }),
        ))
    });
    let next = client.management_history(&start).unwrap().next.unwrap();
    assert!(matches!(
        client.management_history(&next),
        Err(ClientError::InvalidPosition)
    ));
    // Test a mismatched last revision independently of the already invalid order.
    let mut other = Client::new(SCOPE, |_, _: Request| {
        Ok::<_, ()>(reply(
            200,
            json!({
                "items":[],"next_before_revision":3
            }),
        ))
    });
    assert!(matches!(
        other.management_history(&start),
        Err(ClientError::InvalidPosition)
    ));
}

#[test]
fn management_never_retargets_or_retries_and_checks_the_acknowledgement() {
    let mut calls = 0;
    let mut client = Client::new(SCOPE, |_, request: Request| {
        calls += 1;
        if calls == 1 {
            return Ok(reply(
                200,
                json!({
                    "article_id":ARTICLE,"article_revision":7,"lifecycle":"active","new_document_use":"allowed",
                    "standard_kind":"regular","standard_references":[],"preferred":false,
                    "image_count":2,"images_revision":42,"replacement_count":0
                }),
            ));
        }
        assert_eq!(
            request.http().path,
            format!("{}/change-lifecycle", article_path(ARTICLE))
        );
        assert_eq!(
            request.http().body,
            Some(json!({
                "expected_revision":7, "lifecycle":"phase_out", "reason":"Fixture planned replacement"
            }))
        );
        match calls {
            2 => Ok(reply(409, json!({"detail":"synthetic conflict"}))),
            3 => Err("fixture adapter detail"),
            4 => Ok(reply(
                200,
                json!({
                    "article_id":ARTICLE,"article_revision":9,"lifecycle":"phase_out","new_document_use":"discouraged",
                    "standard_kind":"regular","standard_references":[],"preferred":false,
                    "image_count":2,"images_revision":42,"replacement_count":0
                }),
            )),
            _ => panic!("unexpected write retry"),
        }
    });
    let original = client.management(ARTICLE).unwrap();
    let change = LifecycleChange {
        lifecycle: Lifecycle::PhaseOut,
        reason: Some("Fixture planned replacement".into()),
    };
    let mut foreign = Client::new(FOREIGN, |_, _| -> Result<_, ()> {
        panic!("cross-company write sent")
    });
    assert!(matches!(
        foreign.change_lifecycle(&original, &change),
        Err(WriteError::NotSent(ClientError::ScopeMismatch))
    ));
    assert!(matches!(
        client.change_lifecycle(&original, &change),
        Err(WriteError::Rejected(OwnerError::Conflict))
    ));
    let lost = client.change_lifecycle(&original, &change).unwrap_err();
    assert!(matches!(
        lost,
        WriteError::Uncertain(ClientError::Transport(_))
    ));
    assert!(!format!("{lost:?}").contains("fixture adapter detail"));
    assert!(matches!(
        client.change_lifecycle(&original, &change),
        Err(WriteError::Uncertain(ClientError::InvalidResponse))
    ));
    assert_eq!(calls, 4);
}

#[test]
fn image_http_is_opt_in_and_checks_owner_status_before_bounded_bytes() {
    let max = NonZeroUsize::new(2).unwrap();
    let mut legacy = Client::new(SCOPE, |_, _| -> Result<_, ()> {
        panic!("legacy adapter received byte operation")
    });
    assert!(matches!(
        legacy.image_bytes(ARTICLE, IMAGE, ImageVariant::Thumbnail, max),
        Err(ClientError::ImageHttpUnsupported)
    ));

    let mut statuses = [404, 502, 503, 302, 200].into_iter();
    let mut client = Client::new(SCOPE, |scope, request: Request| {
        assert_eq!(scope, SCOPE);
        assert_eq!(request.http().path, format!("{}/images/{IMAGE}/thumbnail", article_path(ARTICLE)));
        assert!(matches!(request.image_http(), Some(ImageHttp::Download { variant: ImageVariant::Thumbnail, max_bytes }) if *max_bytes == max));
        Ok::<_, ()>(Response { status: statuses.next().unwrap(), location: None, body: vec![1, 2, 3] })
    }).with_image_http();
    for expected in [
        OwnerError::NotFound,
        OwnerError::InvalidImageContent,
        OwnerError::Unavailable,
        OwnerError::UnexpectedStatus(302),
    ] {
        assert!(
            matches!(client.image_bytes(ARTICLE, IMAGE, ImageVariant::Thumbnail, max), Err(ClientError::Owner(owner)) if owner == expected)
        );
    }
    assert!(matches!(
        client.image_bytes(ARTICLE, IMAGE, ImageVariant::Thumbnail, max),
        Err(ClientError::InvalidResponse)
    ));
}

#[test]
fn upload_uses_the_images_revision_and_refuses_bytes_over_the_advertised_limit() {
    let mut calls = 0;
    let mut client = Client::new(SCOPE, |_, request: Request| {
        calls += 1;
        if calls == 1 {
            return Ok(reply(200, json!({
                "article_id":ARTICLE,"images_revision":0,"primary_image_id":null,"items":[],
                "storage":{"configured":true,"max_image_bytes":2,"max_images_per_article":12,"accepted_content_types":["image/png"]}
            })));
        }
        assert_eq!(request.http().method, Method::Post);
        assert!(request.http().body.is_none());
        assert_eq!(request.http().query, Some(json!({
            "expected_images_revision":0,"alt_text":"A & B","primary":false
        })));
        assert!(matches!(request.image_http(), Some(ImageHttp::Upload { content_type: ImageContentType::Png, bytes }) if bytes == &[1, 2]));
        assert!(!format!("{request:?}").contains("A & B"));
        Ok::<_, ()>(reply(413, Value::Null))
    }).with_image_http();
    let images = client.images(ARTICLE).unwrap();
    let description = ImageDescription {
        alt_text: "A & B".into(),
        description: None,
    };
    assert!(matches!(
        client.upload_image(
            &images,
            &description,
            false,
            ImageContentType::Png,
            vec![1, 2, 3]
        ),
        Err(WriteError::NotSent(ClientError::InvalidRequest(
            ValidationError::ImageSize
        )))
    ));
    assert!(matches!(
        client.upload_image(
            &images,
            &description,
            false,
            ImageContentType::Png,
            vec![1, 2]
        ),
        Err(WriteError::Rejected(OwnerError::PayloadTooLarge))
    ));
    assert_eq!(calls, 2);
}
