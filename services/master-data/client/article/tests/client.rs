use erp4us_article_catalog::{
    BROWSE_PATH, Browse, BrowseOptions, BrowseSort, ClassRevision, ClassifiedBrowse,
    ClassifiedFilter, ClassifiedSearch, Client, ClientError, Criterion, Method, OwnerError,
    Predicate, REGISTER_PATH, RegisterArticle, RenameArticle, Request, Response, SEARCH_PATH,
    Scope, Search, SearchPageRequest, SearchSort, WriteError, article_path,
};
use serde_json::{Value, json};
use uuid::Uuid;

const SCOPE: Scope = Scope {
    tenant_id: Uuid::from_u128(1),
    organization_id: Uuid::from_u128(2),
};
const ARTICLE_ID: Uuid = Uuid::from_u128(3);
const OTHER_ORGANIZATION: Scope = Scope {
    organization_id: Uuid::from_u128(4),
    ..SCOPE
};
const OTHER_TENANT: Scope = Scope {
    tenant_id: Uuid::from_u128(5),
    ..SCOPE
};

fn reply(status: u16, body: Value) -> Response {
    Response {
        status,
        location: None,
        body: serde_json::to_vec(&body).unwrap(),
    }
}

fn row(name: &str, revision: u32) -> Value {
    json!({"id": ARTICLE_ID, "sku": "PART-1", "name": name, "revision": revision})
}

fn detail(name: &str, revision: u32) -> Value {
    let mut article = row(name, revision);
    article["tenant_id"] = json!(SCOPE.tenant_id);
    article["organization_id"] = json!(SCOPE.organization_id);
    article["created_by"] = json!(Uuid::from_u128(6));
    article["created_at"] = json!("2026-01-01T00:00:00Z");
    article["schema_version"] = json!(1);
    article
}

#[test]
fn continuations_cannot_cross_scope_or_import_a_manual_cursor() {
    let browse = Browse::new(BrowseOptions {
        sort: BrowseSort::Name,
        sku_prefix: Some("PART".into()),
        limit: Some(1),
        ..Default::default()
    })
    .unwrap();
    let mut client = Client::new(SCOPE, |scope, request: Request| {
        assert_eq!(scope, SCOPE);
        assert_eq!(request.http().path, BROWSE_PATH);
        assert_eq!(request.http().method, Method::Get);
        assert_eq!(request.opt_in_header(), None);
        let query = request.http().query.as_ref().unwrap();
        if query.get("after").is_some() {
            assert_eq!(
                query,
                &json!({"sort":"name","sku_prefix":"PART","limit":1,"after":"PART-1","after_name":"A & B"})
            );
            Ok::<_, ()>(reply(200, json!({"items":[], "next_after":null})))
        } else {
            assert_eq!(query, &json!({"sort":"name","sku_prefix":"PART","limit":1}));
            Ok(reply(
                200,
                json!({"items":[row("A & B", 1)], "next_after":"PART-1"}),
            ))
        }
    });
    let first = client.browse(&browse).unwrap();
    let unbound = browse.next(&first.page).unwrap().unwrap();
    let next = first.next.unwrap();
    for selected in [OTHER_TENANT, OTHER_ORGANIZATION] {
        let mut foreign = Client::new(selected, |_, _| -> Result<_, ()> {
            panic!("cross-scope continuation reached the adapter")
        });
        assert!(matches!(
            foreign.browse(&next),
            Err(ClientError::ScopeMismatch)
        ));
    }
    assert!(matches!(
        client.browse(&unbound),
        Err(ClientError::UnboundContinuation)
    ));
    assert!(client.browse(&next).unwrap().next.is_none());
}

#[test]
fn classified_opt_ins_are_per_operation_and_preserved_on_continuation() {
    let id = Uuid::from_u128(7);
    let class = ClassRevision::new(id, 1).unwrap();
    let attribute_id = Uuid::from_u128(8);
    let classified = ClassifiedBrowse::new(
        class,
        ClassifiedFilter::Contains {
            attribute_id,
            choice: "blue".into(),
        },
        Some(1),
    )
    .unwrap();
    let combined = ClassifiedSearch::new(
        class,
        "part".into(),
        vec![Criterion {
            attribute_id,
            predicate: Predicate::Boolean { value: false },
        }],
        SearchSort::Sku,
        Some(1),
    )
    .unwrap();
    let mut assigned = row("Part", 1);
    assigned["assignment_revision"] = json!(7);
    let mut calls = 0;
    let mut client = Client::new(SCOPE, |scope, request: Request| {
        assert_eq!(scope, SCOPE);
        calls += 1;
        let response = match calls {
            1 => {
                assert_eq!(request.http().method, Method::Get);
                assert_eq!(request.http().path, classified.path());
                assert_eq!(
                    request.opt_in_header(),
                    Some(("X-Erp4us-Classification-Multi-Select", "true"))
                );
                assert_eq!(
                    request.http().query,
                    Some(
                        json!({"attribute_id":attribute_id, "type":"multi_select", "value":"blue", "limit":1})
                    )
                );
                json!({"items":[assigned], "next_after":ARTICLE_ID})
            }
            2 => {
                assert_eq!(request.opt_in_header(), classified.opt_in_header());
                assert_eq!(
                    request.http().query.as_ref().unwrap()["after"],
                    json!(ARTICLE_ID)
                );
                json!({"items":[]})
            }
            3 | 4 => {
                assert_eq!(request.http().path, combined.path());
                assert_eq!(request.http().method, Method::Post);
                assert_eq!(
                    request.opt_in_header(),
                    Some(("X-Erp4us-Classification-Types", "boolean"))
                );
                let position = json!({"sku":"PART-1", "name":"Part"});
                let body = request.http().body.as_ref().unwrap();
                assert_eq!(
                    body["criteria"],
                    json!([{"attribute_id":attribute_id,"type":"boolean","value":false}])
                );
                if calls == 3 {
                    assert!(body.get("after").is_none());
                    json!({"items":[assigned], "next_after":position, "truncated":true})
                } else {
                    assert_eq!(body["after"], position);
                    json!({"items":[], "next_after":null, "truncated":true})
                }
            }
            5 => {
                assert_eq!(request.http().path, SEARCH_PATH);
                assert_eq!(request.opt_in_header(), None);
                assert_eq!(
                    request.http().body,
                    Some(json!({"query":"part","exact_sku_first":true}))
                );
                json!({"matches":[row("Part", 1)], "truncated":false})
            }
            _ => panic!("unexpected adapter invocation"),
        };
        Ok::<_, ()>(reply(200, response))
    });
    let mut foreign = Client::new(OTHER_ORGANIZATION, |_, _| -> Result<_, ()> {
        panic!("cross-scope classified continuation reached the adapter")
    });
    let next = client.classified_browse(&classified).unwrap().next.unwrap();
    assert!(matches!(
        foreign.classified_browse(&next),
        Err(ClientError::ScopeMismatch)
    ));
    assert!(client.classified_browse(&next).unwrap().next.is_none());
    let next = client.classified_search(&combined).unwrap().next.unwrap();
    assert!(matches!(
        foreign.classified_search(&next),
        Err(ClientError::ScopeMismatch)
    ));
    let terminal = client.classified_search(&next).unwrap();
    assert!(terminal.page.truncated && terminal.next.is_none());
    assert_eq!(
        client
            .search(&Search::new("part".into(), None, true).unwrap())
            .unwrap()
            .matches[0]
            .id,
        ARTICLE_ID
    );
    assert_eq!(calls, 5);
}

#[test]
fn pageable_search_rejects_bad_cursors_and_checks_status_before_decoding() {
    let search = SearchPageRequest::new("part".into(), SearchSort::Name, Some(1)).unwrap();
    let valid_page = json!({
        "items":[row("Part", 1)], "next_after":{"sku":"PART-1","name":"Part"}, "truncated":false
    });
    let mut client = Client::new(SCOPE, |_, _: Request| {
        Ok::<_, ()>(reply(200, valid_page.clone()))
    });
    let next = client.search_page(&search).unwrap().next.unwrap();
    assert!(matches!(
        client.search_page(&next),
        Err(ClientError::InvalidPosition)
    ));
    let mut foreign = Client::new(OTHER_TENANT, |_, _| -> Result<_, ()> {
        panic!("cross-scope search continuation reached the adapter")
    });
    assert!(matches!(
        foreign.search_page(&next),
        Err(ClientError::ScopeMismatch)
    ));
    for (status, error) in [
        (201, OwnerError::UnexpectedStatus(201)),
        (403, OwnerError::Forbidden),
        (503, OwnerError::Unavailable),
    ] {
        let mut client = Client::new(SCOPE, |_, _| Ok::<_, ()>(reply(status, Value::Null)));
        assert!(
            matches!(client.search_page(&search), Err(ClientError::Owner(actual)) if error == actual)
        );
    }
}

#[test]
fn writes_validate_acknowledgements_and_readback_is_independent() {
    let register = RegisterArticle::new("PART-1".into(), "Before".into()).unwrap();
    let location = article_path(ARTICLE_ID);
    let mut calls = 0;
    let mut client = Client::new(SCOPE, |scope, request: Request| {
        assert_eq!(scope, SCOPE);
        assert_eq!(request.opt_in_header(), None);
        calls += 1;
        match calls {
            1 => {
                assert_eq!(request.http().path, REGISTER_PATH);
                assert_eq!(
                    request.http().body,
                    Some(json!({"sku":"PART-1","name":"Before"}))
                );
                let mut created = reply(201, detail("Before", 1));
                created.location = Some(location.clone());
                Ok::<_, ()>(created)
            }
            2 => {
                assert_eq!(request.http().method, Method::Get);
                assert_eq!(request.http().path, "/v1/articles:find-by-sku");
                assert_eq!(request.http().query, Some(json!({"sku":"PART-1"})));
                Ok(reply(200, detail("Before", 1)))
            }
            3 => {
                assert_eq!(request.http().path, format!("{location}/rename"));
                assert_eq!(
                    request.http().body,
                    Some(json!({"expectedRevision":1,"name":"After"}))
                );
                Ok(reply(200, detail("After", 2)))
            }
            4..=6 => {
                assert_eq!(request.http().method, Method::Get);
                assert_eq!(request.http().path, location);
                Ok(match calls {
                    4 => reply(403, Value::Null),
                    5 => reply(200, detail("Before", 1)),
                    _ => reply(200, detail("Later", 3)),
                })
            }
            _ => panic!("unexpected write or readback"),
        }
    });
    let created = client.register(&register).unwrap();
    assert_eq!(created.location, location);
    assert_eq!(client.find_by_sku("PART-1").unwrap(), created.detail);
    let rename = RenameArticle::new(&created.detail, "After".into()).unwrap();
    let mut foreign = Client::new(OTHER_ORGANIZATION, |_, _| -> Result<_, ()> {
        panic!("cross-scope write or readback reached the adapter")
    });
    assert!(matches!(
        foreign.rename(&rename),
        Err(WriteError::NotSent(ClientError::ScopeMismatch))
    ));
    let updated = client.rename(&rename).unwrap();
    assert!(matches!(
        foreign.readback(&updated),
        Err(ClientError::ScopeMismatch)
    ));
    assert!(matches!(
        client.readback(&updated),
        Err(ClientError::Owner(OwnerError::Forbidden))
    ));
    assert!(matches!(
        client.readback(&updated),
        Err(ClientError::InvalidResponse)
    ));
    assert_eq!(client.readback(&updated).unwrap().article.revision, 3);
    assert_eq!(calls, 6);
}

#[test]
fn uncertain_writes_never_retry_and_diagnostics_are_redacted() {
    let register = RegisterArticle::new("PART-1".into(), "Before".into()).unwrap();
    let mut attempts = 0;
    let mut client = Client::new(SCOPE, |_, request: Request| {
        attempts += 1;
        assert!(!format!("{request:?}").contains("PART-1"));
        Err::<Response, _>("fixture transport credential")
    });
    let error = client.register(&register).unwrap_err();
    assert!(matches!(
        error,
        WriteError::Uncertain(ClientError::Transport(_))
    ));
    assert_eq!(
        format!("{error:?}"),
        "Article write outcome uncertain: Article transport failed"
    );
    assert_eq!(attempts, 1);

    let mut client = Client::new(SCOPE, |_, _| {
        let mut response = reply(201, detail("Before", 1));
        response.location = Some("https://example.invalid/elsewhere".into());
        Ok::<_, ()>(response)
    });
    assert!(matches!(
        client.register(&register),
        Err(WriteError::Uncertain(ClientError::InvalidResponse))
    ));

    let read = serde_json::from_value(detail("Before", 1)).unwrap();
    let rename = RenameArticle::new(&read, "After".into()).unwrap();
    let mut client = Client::new(SCOPE, |_, _| Ok::<_, ()>(reply(200, detail("After", 1))));
    assert!(matches!(
        client.rename(&rename),
        Err(WriteError::Uncertain(ClientError::InvalidResponse))
    ));
    let mut client = Client::new(SCOPE, |_, _| Ok::<_, ()>(reply(409, Value::Null)));
    assert!(matches!(
        client.rename(&rename),
        Err(WriteError::Rejected(OwnerError::Conflict))
    ));
    let mut client = Client::new(SCOPE, |_, _| Ok::<_, ()>(reply(201, detail("After", 2))));
    assert!(matches!(
        client.rename(&rename),
        Err(WriteError::Uncertain(ClientError::Owner(
            OwnerError::UnexpectedStatus(201)
        )))
    ));
}
