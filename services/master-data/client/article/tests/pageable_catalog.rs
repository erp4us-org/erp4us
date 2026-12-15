use erp4us_article_catalog::{
    ArticleDetail, ClassRevision, ClassifiedSearch, ClassifiedSearchPage, OwnerError,
    RegisterArticle, RenameArticle, SearchPage, SearchPageRequest, SearchSort, ValidationError,
    article_path,
};
use serde_json::{from_value, json, to_value};
use uuid::Uuid;

const ID: &str = "93ab6547-59f9-4372-9abb-d43515ef0304";

#[test]
fn pageable_search_replays_the_same_position_for_every_server_sort() {
    let position = json!({"sku":"ZZ-MOTOR","name":"Servo motor"});
    let page: SearchPage = from_value(json!({
        "items":[{"id":ID,"sku":"ZZ-MOTOR","name":"Servo motor","revision":1}],
        "next_after":position,"truncated":false
    }))
    .unwrap();
    let last: SearchPage = from_value(json!({
        "items":[{"id":ID,"sku":"AA-MOTOR","name":"Another name","revision":1}],
        "next_after":null,"truncated":false
    }))
    .unwrap();
    for (sort, wire) in [
        (SearchSort::Relevance, "relevance"),
        (SearchSort::Name, "name"),
        (SearchSort::Sku, "sku"),
    ] {
        let first = SearchPageRequest::new("zz-motor".into(), sort, Some(1)).unwrap();
        assert_eq!(
            to_value(&first).unwrap(),
            json!({"query":"zz-motor","sort":wire,"limit":1})
        );
        let next = first.next(&page).unwrap().unwrap();
        assert_eq!(
            to_value(&next).unwrap(),
            json!({"query":"zz-motor","sort":wire,"limit":1,"after":position})
        );
        assert!(matches!(next.next(&page), Err(ValidationError::Position)));
        // An exact SKU can lead a lexically earlier hit. Use the owner's order.
        assert!(next.next(&last).unwrap().is_none());
    }
}

#[test]
fn complete_empty_invalid_and_unavailable_are_distinct() {
    let first = SearchPageRequest::new("motor".into(), SearchSort::default(), Some(50)).unwrap();
    let empty: SearchPage =
        from_value(json!({"items":[],"next_after":null,"truncated":false})).unwrap();
    assert!(empty.items.is_empty() && first.next(&empty).unwrap().is_none());
    for bad in [
        json!({"items":[],"next_after":null,"truncated":true}),
        json!({"items":[],"truncated":false}),
        json!({"items":[],"next_after":null}),
        json!({"status":503,"detail":"Persistence unavailable"}),
    ] {
        assert!(from_value::<SearchPage>(bad).is_err());
    }
    let missing_last: SearchPage = from_value(json!({
        "items":[],"next_after":{"sku":"ITEM","name":"Motor"},"truncated":false
    }))
    .unwrap();
    assert!(matches!(
        first.next(&missing_last),
        Err(ValidationError::Position)
    ));
    assert!(matches!(
        SearchPageRequest::new("motor".into(), SearchSort::default(), Some(51)),
        Err(ValidationError::Limit)
    ));
    assert_eq!(OwnerError::from_status(400), OwnerError::MalformedRequest);
    assert_eq!(OwnerError::from_status(403), OwnerError::Forbidden);
    assert_eq!(OwnerError::from_status(422), OwnerError::Validation);
    assert_eq!(OwnerError::from_status(503), OwnerError::Unavailable);

    let class = ClassRevision::new(Uuid::from_u128(1), 1).unwrap();
    let request =
        ClassifiedSearch::new(class, "motor".into(), vec![], SearchSort::Name, None).unwrap();
    for truncated in [false, true] {
        let page: ClassifiedSearchPage =
            from_value(json!({"items":[],"next_after":null,"truncated":truncated})).unwrap();
        assert_eq!(page.truncated, truncated);
        assert!(request.next(&page).unwrap().is_none());
    }
}

#[test]
fn rename_uses_the_article_revision_read_from_detail() {
    let mut detail: ArticleDetail = from_value(json!({
        "id": ID, "sku": "CAT-MOTOR", "name": "Motor", "revision": 7,
        "tenant_id": Uuid::from_u128(1), "organization_id": Uuid::from_u128(2),
        "created_by": Uuid::from_u128(3), "schema_version": 1,
        "created_at": "2026-12-12T10:00:00Z"
    }))
    .unwrap();
    assert_eq!(
        to_value(RegisterArticle::new("CAT-MOTOR".into(), "Motor".into()).unwrap()).unwrap(),
        json!({"sku":"CAT-MOTOR","name":"Motor"})
    );
    let rename = RenameArticle::new(&detail, "Conveyor motor".into()).unwrap();
    assert_eq!(
        article_path(detail.article.id),
        format!("/v1/articles/{ID}")
    );
    assert_eq!(rename.path(), format!("/v1/articles/{ID}/rename"));
    assert_eq!(
        to_value(rename).unwrap(),
        json!({"expectedRevision":7,"name":"Conveyor motor"})
    );
    assert_eq!(OwnerError::from_status(409), OwnerError::Conflict);
    for (revision, valid) in [
        (0, false),
        (1, true),
        (u32::MAX - 1, true),
        (u32::MAX, false),
    ] {
        detail.article.revision = revision;
        match RenameArticle::new(&detail, "Conveyor motor".into()) {
            Ok(request) => {
                assert!(valid);
                assert_eq!(to_value(request).unwrap()["expectedRevision"], revision);
            }
            Err(error) => {
                assert!(!valid);
                assert_eq!(error, ValidationError::Revision);
            }
        }
    }
}
