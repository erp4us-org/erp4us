use erp4us_owner_http::ScopedTransport;
use erp4us_partner_catalog::{
    Browse, BrowseOptions, Client, ClientError, Edit, EditPartner, OwnerError, Partner,
    RegisterPartner, Request, Response, Role, Scope, Sort, ValidationError, partner_path,
};
use serde_json::{Value, json};
use std::convert::Infallible;
use uuid::Uuid;

const ID: Uuid = Uuid::from_u128(1);
const SCOPE: Scope = Scope {
    tenant_id: Uuid::from_u128(2),
    organization_id: Uuid::from_u128(3),
};

fn record() -> Value {
    json!({
        "id": ID, "tenant_id": SCOPE.tenant_id, "organization_id": SCOPE.organization_id,
        "created_by": Uuid::from_u128(4), "schema_version": 1, "revision": 1,
        "code": "SDK-02", "name": "  Große Werke  ", "roles": ["supplier"],
    })
}

fn response(status: u16, body: Value) -> Result<Response, Infallible> {
    Ok(Response {
        status,
        location: None,
        body: serde_json::to_vec(&body).unwrap(),
    })
}

#[test]
fn cursor_keeps_exact_owner_name_filters_and_scope() {
    let browse = Browse::new(BrowseOptions {
        role: Some(Role::Supplier),
        query: Some("große werk".into()),
        sort: Sort::Name,
        limit: Some(1),
    })
    .unwrap();
    let mut client = Client::new(SCOPE, |_, request: Request| {
        assert_eq!(
            request.query.unwrap(),
            json!({
                "role": "supplier", "query": "große werk", "sort": "name", "limit": 1,
            })
        );
        response(200, json!({"items": [record()], "next_after": "SDK-02"}))
    });
    let next = client.browse(&browse).unwrap().next.unwrap();
    assert_eq!(
        serde_json::to_value(&next).unwrap(),
        json!({
            "role": "supplier", "query": "große werk", "sort": "name", "limit": 1,
            "after": "SDK-02", "after_name": "  Große Werke  ",
        })
    );

    let mut repeated = Client::new(SCOPE, |_, _| {
        response(200, json!({"items": [record()], "next_after": "SDK-02"}))
    });
    assert!(matches!(
        repeated.browse(&next),
        Err(ClientError::InvalidPosition)
    ));

    let mut foreign = ScopedTransport::new(
        Scope {
            organization_id: Uuid::from_u128(5),
            ..SCOPE
        },
        |_, _| -> Result<Response, Infallible> { panic!("foreign continuation must not be sent") },
    );
    assert!(matches!(
        Client::with_transport(&mut foreign).browse(&next),
        Err(ClientError::ScopeMismatch)
    ));
}

#[test]
fn empty_page_missing_cursor_owner_failures_and_network_error_are_distinct() {
    let browse = Browse::new(BrowseOptions::default()).unwrap();
    let mut empty = Client::new(SCOPE, |_, _| {
        response(200, json!({"items": [], "next_after": null}))
    });
    let page = empty.browse(&browse).unwrap();
    assert!(page.items.is_empty() && page.next.is_none());

    let mut malformed = Client::new(SCOPE, |_, _| response(200, json!({"items": []})));
    assert!(matches!(
        malformed.browse(&browse),
        Err(ClientError::InvalidResponse)
    ));

    for (status, error) in [
        (400, OwnerError::MalformedRequest),
        (401, OwnerError::Unauthorized),
        (403, OwnerError::Forbidden),
        (404, OwnerError::NotFound),
        (409, OwnerError::Conflict),
        (413, OwnerError::PayloadTooLarge),
        (415, OwnerError::UnsupportedMediaType),
        (422, OwnerError::Validation),
        (500, OwnerError::Internal),
        (503, OwnerError::Unavailable),
        (502, OwnerError::UnexpectedStatus(502)),
    ] {
        let mut client = Client::new(SCOPE, |_, _| response(status, Value::Null));
        assert!(
            matches!(client.browse(&browse), Err(ClientError::Owner(actual)) if actual == error)
        );
    }

    let mut disconnected = Client::new(SCOPE, |_, _| Err("synthetic transport detail"));
    let error = disconnected.browse(&browse).unwrap_err();
    assert_eq!(format!("{error:?}"), "partner transport failed");
    assert!(matches!(error, ClientError::Transport(_)));
}

#[test]
fn request_validation_preserves_supported_ranges_and_historical_shape() {
    for limit in [1, 50] {
        assert!(
            Browse::new(BrowseOptions {
                limit: Some(limit),
                ..BrowseOptions::default()
            })
            .is_ok()
        );
    }
    for limit in [0, 51] {
        assert!(matches!(
            Browse::new(BrowseOptions {
                limit: Some(limit),
                ..BrowseOptions::default()
            }),
            Err(ValidationError::Limit)
        ));
    }
    for query in [" ".into(), "\u{0085}".into(), "ß".repeat(121)] {
        assert!(matches!(
            Browse::new(BrowseOptions {
                query: Some(query),
                ..BrowseOptions::default()
            }),
            Err(ValidationError::Query)
        ));
    }
    let name = "ß".repeat(120);
    let command =
        RegisterPartner::new("SDK-02".into(), name.clone(), vec![Role::Supplier], None).unwrap();
    assert_eq!(
        serde_json::to_value(command).unwrap(),
        json!({
            "code": "SDK-02", "name": name, "roles": ["supplier"],
        })
    );
    assert!(matches!(
        RegisterPartner::new("sdk-02".into(), name.clone(), vec![Role::Supplier], None),
        Err(ValidationError::Code)
    ));
    assert!(matches!(
        RegisterPartner::new("SDK-02".into(), name, vec![Role::Supplier; 2], None),
        Err(ValidationError::Roles)
    ));

    let mut historical = record();
    historical["added_field"] = json!("compatible addition");
    let mut partner: Partner = serde_json::from_value(historical).unwrap();
    assert!(
        partner.profile.is_none() && partner.addresses.is_none() && partner.updated_by.is_none()
    );
    let edit = || Edit::Details {
        name: "Changed".into(),
        profile_details: None,
    };
    for revision in [0, u32::MAX] {
        partner.revision = revision;
        assert!(matches!(
            EditPartner::new(&partner, edit()),
            Err(ValidationError::Revision)
        ));
    }
    partner.revision = u32::MAX - 1;
    let command = EditPartner::new(&partner, edit()).unwrap();
    assert_eq!(
        command.path(),
        format!("{}/update-details", partner_path(ID))
    );
    assert_eq!(
        serde_json::to_value(command).unwrap(),
        json!({
            "expected_revision": u32::MAX - 1, "name": "Changed",
        })
    );
}

#[test]
fn client_rejects_mismatched_response_scope_version_or_location() {
    let mut future = record();
    future["schema_version"] = json!(2);
    let mut wrong_id = record();
    wrong_id["id"] = json!(Uuid::from_u128(5));
    for value in [future, wrong_id] {
        let mut client = Client::new(SCOPE, |_, _| response(200, value.clone()));
        assert!(matches!(
            client.detail(ID),
            Err(ClientError::InvalidResponse)
        ));
    }

    let mut wrong_scope = record();
    wrong_scope["tenant_id"] = json!(Uuid::from_u128(5));
    let mut client = Client::new(SCOPE, |_, _| response(200, wrong_scope.clone()));
    assert!(matches!(client.detail(ID), Err(ClientError::ScopeMismatch)));

    let command = RegisterPartner::new(
        "SDK-02".into(),
        "Example".into(),
        vec![Role::Supplier],
        None,
    )
    .unwrap();
    for location in [None, Some("https://example.invalid/partner".into())] {
        let mut client = Client::new(SCOPE, |_, _| {
            Ok::<_, Infallible>(Response {
                status: 201,
                location: location.clone(),
                body: serde_json::to_vec(&record()).unwrap(),
            })
        });
        assert!(matches!(
            client.register(&command),
            Err(ClientError::InvalidResponse)
        ));
    }
}
