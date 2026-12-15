//! Replays genuine HTTP exchanges from the pinned owner; the default run is offline.

use erp4us_article_catalog::{
    BROWSE_PATH, Browse, BrowseOptions, BrowsePage, BrowseSort, ClassRevision, ClassifiedBrowse,
    ClassifiedFilter, ClassifiedPage, ClassifiedSearch, ClassifiedSearchPage, ClassifiedSort,
    Criterion, Decimal, Predicate, SEARCH_PATH, Search, SearchResults, ValidationError,
};
use serde::Serialize;
use serde_json::{Value, from_value, json, to_value};
use uuid::Uuid;

const HISTORIC: &str = include_str!("fixtures/article-catalog.json");

fn capture() -> Value {
    let captured = match std::env::var_os("ARTICLE_CATALOG_CAPTURE") {
        Some(path) => std::fs::read_to_string(path).unwrap(),
        None => include_str!("fixtures/catalog-v1.json").to_owned(),
    };
    let capture: Value = serde_json::from_str(&captured).unwrap();
    assert_eq!(
        capture["owner_revision"],
        "19d2ab059294a1abd67e6c1fa65ac80789ad0237"
    );
    capture
}

fn id(value: &Value) -> Uuid {
    from_value(value.clone()).unwrap()
}

fn text(value: &Value) -> String {
    value.as_str().unwrap().to_owned()
}

fn decimal(value: &Value) -> Decimal {
    Decimal::new(text(value)).unwrap()
}

fn exact_class(exchange: &Value) -> ClassRevision {
    let path = exchange["path"].as_str().unwrap();
    let path: Vec<_> = path.split('/').collect();
    assert_eq!(path[5], "revisions");
    ClassRevision::new(path[4].parse().unwrap(), path[6].parse().unwrap()).unwrap()
}

fn criteria(value: &Value) -> Vec<Criterion> {
    value
        .as_array()
        .unwrap()
        .iter()
        .map(|wire| Criterion {
            attribute_id: id(&wire["attribute_id"]),
            predicate: match wire["type"].as_str().unwrap() {
                "text" => Predicate::Text {
                    value: text(&wire["value"]),
                },
                "enum" => Predicate::Enum {
                    value: text(&wire["value"]),
                },
                "decimal_interval" => Predicate::DecimalInterval {
                    min: decimal(&wire["min"]),
                    max: decimal(&wire["max"]),
                    unit: text(&wire["unit"]),
                },
                kind => panic!("unexpected captured predicate {kind}"),
            },
        })
        .collect()
}

fn assert_request(path: &str, request: &impl Serialize, exchange: &Value) {
    assert_eq!(path, exchange["path"]);
    assert_eq!(to_value(request).unwrap(), exchange["request"]);
}

#[test]
fn historic_sku_browse_and_unavailable_remain_distinct() {
    let historic: Value = serde_json::from_str(HISTORIC).unwrap();
    let pages = &historic["pages"];
    let query = &pages["first"]["query"];
    let first = Browse::new(BrowseOptions {
        sku_prefix: Some(text(&query["sku_prefix"])),
        limit: Some(from_value(query["limit"].clone()).unwrap()),
        ..BrowseOptions::default()
    })
    .unwrap();
    assert_eq!(to_value(&first).unwrap(), *query);
    let page: BrowsePage = from_value(pages["first"]["body"].clone()).unwrap();
    let next = first.next(&page).unwrap().unwrap();
    assert_eq!(to_value(&next).unwrap(), pages["next"]["query"]);
    assert!(matches!(next.next(&page), Err(ValidationError::Position)));
    let end: BrowsePage = from_value(pages["next"]["body"].clone()).unwrap();
    assert!(next.next(&end).unwrap().is_none());
    assert!(from_value::<BrowsePage>(pages["unavailable"]["body"].clone()).is_err());
}

#[test]
fn owner_name_browse_plain_search_and_uuid_paging() {
    let capture = capture();
    let pages = capture["browse"].as_array().unwrap();
    let first = &pages[0]["request"];
    let mut next = Some(
        Browse::new(BrowseOptions {
            sort: BrowseSort::Name,
            name: Some(text(&first["name"])),
            limit: Some(from_value(first["limit"].clone()).unwrap()),
            ..BrowseOptions::default()
        })
        .unwrap(),
    );
    for exchange in pages {
        let request = next.take().unwrap();
        assert_request(BROWSE_PATH, &request, exchange);
        let page: BrowsePage = from_value(exchange["response"].clone()).unwrap();
        assert!(!page.items.is_empty());
        next = request.next(&page).unwrap();
    }
    assert!(next.is_none());

    let exchange = &capture["search"];
    let search = Search::new(text(&exchange["request"]["query"]), Some(1), false).unwrap();
    assert_request(SEARCH_PATH, &search, exchange);
    let hits: SearchResults = from_value(exchange["response"].clone()).unwrap();
    assert!(hits.truncated);
    assert_eq!(hits.matches.len(), 1);
    let preferred = Search::new("FACET-123".into(), None, true).unwrap();
    assert_eq!(
        to_value(preferred).unwrap(),
        json!({"query":"FACET-123","exact_sku_first":true})
    );

    let pages = capture["classified_browse"].as_array().unwrap();
    let filter: Value =
        serde_json::from_str(pages[0]["request"]["criteria"].as_str().unwrap()).unwrap();
    let class = exact_class(&pages[0]);
    let mut next = Some(
        ClassifiedBrowse::new(
            class,
            ClassifiedFilter::Criteria(criteria(&filter)),
            Some(2),
        )
        .unwrap(),
    );
    let mut ids = Vec::new();
    for exchange in pages {
        let request = next.take().unwrap();
        assert_eq!(request.opt_in_header(), None);
        assert_request(&request.path(), request.query(), exchange);
        let page: ClassifiedPage = from_value(exchange["response"].clone()).unwrap();
        for row in &page.items {
            assert_eq!(row.assignment_revision, 1);
            assert!(!row.article.sku.ends_with("-UNKNOWN"));
            ids.push(row.article.id);
        }
        next = request.next(&page).unwrap();
    }
    assert_eq!(ids.len(), 4);
    assert!(ids.is_sorted());
    assert!(next.is_none());
}

#[test]
fn owner_combined_search_pages_with_truncation_even_when_empty_or_terminal() {
    let capture = capture();
    let pages = capture["classified_search"].as_array().unwrap();
    let mut next = Some(
        ClassifiedSearch::new(
            exact_class(&pages[0]),
            text(&pages[0]["request"]["query"]),
            criteria(&pages[0]["request"]["criteria"]),
            ClassifiedSort::Name,
            Some(1),
        )
        .unwrap(),
    );
    let mut results = Vec::new();
    let mut incomplete = false;
    for exchange in pages {
        let request = next.take().unwrap();
        assert_request(&request.path(), &request, exchange);
        let page: ClassifiedSearchPage = from_value(exchange["response"].clone()).unwrap();
        assert!(page.truncated);
        incomplete |= page.truncated;
        results.extend(page.items.iter().map(|row| row.article.sku.clone()));
        next = request.next(&page).unwrap();
    }
    assert_eq!(results.len(), 2);
    assert_eq!(
        results[0].to_ascii_lowercase(),
        pages[0]["request"]["query"]
    );
    assert!(next.is_none());
    assert!(incomplete);

    for (exchange, truncated) in capture["classified_empty"]
        .as_array()
        .unwrap()
        .iter()
        .zip([false, true])
    {
        let request = ClassifiedSearch::new(
            exact_class(exchange),
            text(&exchange["request"]["query"]),
            criteria(&exchange["request"]["criteria"]),
            ClassifiedSort::Relevance,
            None,
        )
        .unwrap();
        let page: ClassifiedSearchPage = from_value(exchange["response"].clone()).unwrap();
        assert!(page.items.is_empty());
        assert_eq!(page.truncated, truncated);
        assert!(request.next(&page).unwrap().is_none());
    }
}

#[test]
fn rejects_invalid_inputs_and_preserves_false_zero_and_exact_intervals() {
    let key = Uuid::from_u128(1);
    assert!(ClassRevision::new(Uuid::nil(), 1).is_err());
    assert!(ClassRevision::new(key, 0).is_err());
    let class = ClassRevision::new(key, 7).unwrap();
    let boolean = Criterion {
        attribute_id: key,
        predicate: Predicate::Boolean { value: false },
    };
    let exact = |value| Decimal::new(String::from(value)).unwrap();
    let search = |criteria| {
        ClassifiedSearch::new(
            class,
            "bol".into(),
            criteria,
            ClassifiedSort::Relevance,
            None,
        )
    };
    assert!(matches!(
        search(vec![boolean.clone(), boolean.clone()]),
        Err(ValidationError::AttributeId)
    ));
    assert!(matches!(
        search(vec![Criterion {
            attribute_id: key,
            predicate: Predicate::DecimalInterval {
                min: exact("10"),
                max: exact("9.999999"),
                unit: "G".into()
            },
        }]),
        Err(ValidationError::Interval)
    ));
    for invalid in [
        "01",
        "1.0",
        "0.",
        "-1",
        "1e2",
        "0.0000001",
        "1000000000000000000",
    ] {
        assert!(matches!(
            Decimal::new(invalid.into()),
            Err(ValidationError::Decimal)
        ));
    }

    let zero = Criterion {
        attribute_id: Uuid::from_u128(2),
        predicate: Predicate::IntegerInterval { min: 0, max: 0 },
    };
    let request = search(vec![boolean.clone(), zero]).unwrap();
    assert!(request.path().ends_with("/revisions/7/articles:search"));
    assert_eq!(
        request.opt_in_header(),
        Some(("X-Erp4us-Classification-Types", "boolean"))
    );
    let payload = to_value(request).unwrap();
    assert_eq!(payload["criteria"][0]["value"], false);
    assert_eq!(payload["criteria"][1]["min"], 0);
    assert_eq!(payload["criteria"][1]["max"], 0);

    let one_enum = Criterion {
        attribute_id: key,
        predicate: Predicate::Enum {
            value: "Phase-out".into(),
        },
    };
    let list =
        ClassifiedBrowse::new(class, ClassifiedFilter::Criteria(vec![one_enum]), None).unwrap();
    assert_eq!(
        to_value(list.query()).unwrap(),
        json!({"type":"enum","attribute_id":key,"value":"Phase-out"})
    );
    let list = ClassifiedBrowse::new(
        class,
        ClassifiedFilter::Contains {
            attribute_id: key,
            choice: "finish_a".into(),
        },
        None,
    )
    .unwrap();
    assert_eq!(
        list.opt_in_header(),
        Some(("X-Erp4us-Classification-Multi-Select", "true"))
    );
    assert_eq!(
        to_value(list.query()).unwrap(),
        json!({"type":"multi_select","attribute_id":key,"value":"finish_a"})
    );
    let list =
        ClassifiedBrowse::new(class, ClassifiedFilter::Criteria(vec![boolean]), None).unwrap();
    assert_eq!(
        list.opt_in_header(),
        Some(("X-Erp4us-Classification-Types", "boolean"))
    );
    assert_eq!(
        to_value(list.query()).unwrap(),
        json!({"criteria":format!(r#"[{{"attribute_id":"{key}","type":"boolean","value":false}}]"#)})
    );
}

#[test]
fn requires_owner_specific_terminal_fields_and_consistent_cursors() {
    assert!(from_value::<BrowsePage>(json!({"items":[]})).is_err());
    assert!(from_value::<ClassifiedPage>(json!({"items":[],"next_after":null})).is_err());
    assert!(from_value::<ClassifiedSearchPage>(json!({"items":[],"truncated":false})).is_err());
    assert!(from_value::<ClassifiedSearchPage>(json!({"items":[],"next_after":null})).is_err());
    let page: BrowsePage = from_value(json!({"items":[],"next_after":"NM-1000"})).unwrap();
    let request = Browse::new(BrowseOptions::default()).unwrap();
    assert!(matches!(
        request.next(&page),
        Err(ValidationError::Position)
    ));
    assert!(matches!(
        Search::new("motor".into(), Some(21), false),
        Err(ValidationError::Limit)
    ));
    assert!(matches!(
        Search::new("\t".into(), None, false),
        Err(ValidationError::SearchText)
    ));
}
