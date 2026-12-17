//! Typed reads through the real gateway: discovery, exact questions, follow-ups and
//! model-selected tools (#725).
use super::support::{Mock, Reply, get, owner, serve};
use super::{BEARER, Gateway, ORGANIZATION, Setup, TENANT, done, scripted, tool};
use serde_json::{Value, json};
use uuid::Uuid;

const SESSION: &str = "00000000-0000-4000-8000-0000000000e1";
const PERMISSIONS: [&str; 4] = [
    "master-data.article.read",
    "master-data.partner.read",
    "manufacturing.plan.read",
    "inventory.warehouse-stock.directory.read",
];

fn param(name: &str, kind: &str, required: bool) -> Value {
    json!({"name": name, "description": format!("The {name}."), "type": kind, "required": required})
}

fn column(key: &str, kind: &str) -> Value {
    json!({"key": key, "label": key, "type": kind})
}

fn spec(name: &str, kind: &str, parameters: Vec<Value>, columns: Vec<Value>) -> Value {
    json!({"name": name, "description": format!("Synthetic {name}."), "permission": "synthetic.read",
           "kind": kind, "parameters": parameters, "columns": columns})
}

fn specs() -> Vec<Value> {
    let articles = || {
        vec![
            column("sku", "text"),
            column("name", "text"),
            column("sales_price", "money"),
        ]
    };
    vec![
        spec(
            "bin_usage",
            "bin",
            vec![param("limit", "integer", false)],
            vec![
                column("used", "quantity"),
                column("capacity", "quantity"),
                column("status", "text"),
            ],
        ),
        spec(
            "bom_where_used",
            "articles",
            vec![param("sku", "text", true)],
            articles(),
        ),
        spec(
            "article_search",
            "articles",
            vec![
                param("skus", "texts", false),
                json!({"name": "sort", "description": "Order.", "type": "choice",
                       "choices": ["sku", "sales_price", "purchase_price"]}),
                param("limit", "integer", false),
            ],
            articles(),
        ),
        spec(
            "article_stock",
            "stock",
            vec![
                param("skus", "texts", true),
                param("in_stock", "boolean", false),
            ],
            vec![
                column("sku", "text"),
                column("on_hand", "quantity"),
                column("available", "quantity"),
            ],
        ),
        spec(
            "article_prices",
            "prices",
            vec![param("sku", "text", false)],
            vec![
                column("sku", "text"),
                column("name", "text"),
                column("purchase_price", "money"),
                column("supplier", "text"),
                column("supplier_article_number", "text"),
                column("lead_time_days", "number"),
            ],
        ),
    ]
}

fn eur(amount: &str) -> Value {
    json!({"amount": amount, "currency": "EUR", "per": {"value": "1", "unit": "EA"}})
}

fn each(value: &str) -> Value {
    json!({"value": value, "unit": "EA"})
}

fn article(sku: &str, name: &str, price: &str) -> Value {
    json!({"sku": sku, "name": name, "sales_price": eur(price)})
}

fn table(tool: &str, arguments: &Value, rows: Vec<Value>) -> Value {
    let spec = specs()
        .into_iter()
        .find(|spec| spec["name"] == tool)
        .unwrap();
    json!({"kind": spec["kind"], "columns": spec["columns"], "total": rows.len(), "rows": rows,
           "query": {"tool": tool, "arguments": arguments}})
}

async fn owners() -> Mock {
    serve(|seen| {
        if seen.path == "/v1/assistant/tools" {
            return Reply::json(200, &json!({"tools": specs()}));
        }
        let Some(tool) = seen.path.strip_prefix("/v1/assistant/tools/") else {
            return Reply::json(
                404,
                &json!({"type": "about:blank", "title": "Not Found", "status": 404}),
            );
        };
        let arguments: Value = serde_json::from_str(&seen.body).unwrap();
        let rows = match tool {
            "bin_usage" => vec![
                json!({"used": each("12"), "capacity": each("10")}),
                json!({"used": each("5"), "capacity": each("10")}),
                json!({"status": "No capacity set"}),
            ],
            "bom_where_used" => vec![
                article("NM-1000", "Machine NM", "1500.00"),
                article("NM-2000", "Machine NM2", "1200.00"),
                article("NM-3000", "Machine NM3", "1800.00"),
            ],
            "article_search" => {
                assert_eq!(arguments["sort"], "sales_price");
                assert_eq!(arguments["skus"], json!(["NM-1000", "NM-2000", "NM-3000"]));
                vec![article("NM-2000", "Machine NM2", "1200.00")]
            }
            "article_stock" => {
                assert_eq!(arguments["skus"], json!(["NM-1000", "NM-2000", "NM-3000"]));
                vec![
                    json!({"sku": "NM-1000", "on_hand": each("2"), "available": each("1")}),
                    json!({"sku": "NM-3000", "on_hand": each("5"), "available": each("5")}),
                ]
            }
            "article_prices" => vec![json!({
                "sku": "NM-MOTOR-48", "name": "Motor 48 V", "purchase_price": eur("85.00"),
                "supplier": "Synthetic Motors", "supplier_article_number": "SM-48",
                "lead_time_days": 10})],
            _ => Vec::new(),
        };
        Reply::json(200, &table(tool, &arguments, rows))
    })
    .await
}

fn config(owner: &Mock) -> Value {
    json!({
        "master_data": owner.addr, "inventory": owner.addr, "procurement": owner.addr,
        "sales": owner.addr, "manufacturing": owner.addr
    })
}

async fn ask(gateway: &Gateway, text: &str, session: Option<&str>) -> Value {
    let mut goal = json!({"text": text, "mode": "assistant_v1", "allow_model": false});
    if let Some(session) = session {
        goal["session_id"] = json!(session);
    }
    let (status, body) = gateway.send(TENANT, &goal).await;
    assert_eq!(status, 200, "{body}");
    body
}

const TODAY: &str = "/v1/workspace/attention-today";
const COUNTS: &str = "/v1/procurement/order-purchase-orders/attention-today";
const BUYER: [&str; 1] = ["procurement.purchase-order.read"];

async fn today(gateway: &Gateway, path: &str, tenant: Uuid, organization: Uuid) -> (u16, Value) {
    get(
        gateway.addr,
        path,
        &[
            ("authorization", BEARER),
            ("x-erp4us-tenant", &tenant.to_string()),
            ("x-erp4us-organization", &organization.to_string()),
        ],
    )
    .await
}

#[tokio::test]
async fn attention_today_uses_one_scoped_owner_read_for_each_entry_point() {
    let source = owner(vec![(
        COUNTS,
        200,
        json!({"overdue": 0, "unconfirmed": 501}),
    )])
    .await;
    let gateway = Gateway::start_with_config(&BUYER, config(&source), None).await;
    let (status, body) = today(&gateway, TODAY, TENANT, ORGANIZATION).await;
    assert_eq!(status, 200);
    assert_eq!(
        body,
        json!({"items": [
            {"key": "overdue_purchase_orders", "count": 0, "filter": {"overdue": true}},
            {"key": "unconfirmed_purchase_orders", "count": 501, "filter": {"unconfirmed": true}}
        ]})
    );
    for question in ["What needs my attention today?", "Was steht heute an?"] {
        let answer = ask(&gateway, question, Some(SESSION)).await;
        assert_eq!(answer["source"], "deterministic");
        assert_eq!(answer["result"]["query"]["tool"], "attention_today");
        assert_eq!(answer["result"]["query"]["service"], "registry");
        assert_eq!(
            answer["result"]["rows"],
            json!([{
                "overdue_purchase_orders": 0, "unconfirmed_purchase_orders": 501
            }])
        );
    }
    assert_eq!(source.count(), 3);
    for read in source.requests() {
        assert_eq!(read.method, "GET");
        assert_eq!(read.path, COUNTS);
        assert_eq!(read.headers["authorization"], BEARER);
        assert_eq!(read.headers["x-erp4us-tenant"], TENANT.to_string());
        assert_eq!(
            read.headers["x-erp4us-organization"],
            ORGANIZATION.to_string()
        );
    }
}

#[tokio::test]
async fn attention_today_is_also_a_typed_model_tool() {
    let source = owner(vec![(COUNTS, 200, json!({"overdue": 2, "unconfirmed": 3}))]).await;
    let model = scripted(vec![
        tool("attention_today", &json!({})),
        done("2 purchase orders are overdue.", &[1]),
    ])
    .await;
    let mut config = config(&source);
    config["model"] = Setup::new().model(model.addr);
    let gateway = Gateway::start_with_config(&BUYER, config, None).await;
    let (status, answer) = gateway
        .ask("Which buying tasks should I check first?")
        .await;
    assert_eq!(status, 200, "{answer}");
    assert_eq!(answer["source"], "model", "{answer}");
    assert_eq!(answer["result"]["query"]["tool"], "attention_today");
    assert_eq!(answer["result"]["rows"][0]["overdue_purchase_orders"], 2);
    assert_eq!(source.count(), 1);
    assert_eq!(source.requests()[0].path, COUNTS);
}

#[tokio::test]
async fn attention_today_rejects_foreign_scope_missing_grant_and_query_overrides() {
    let source = owner(Vec::new()).await;
    let denied = Gateway::start_with_config(&PERMISSIONS, config(&source), None).await;
    assert_eq!(today(&denied, TODAY, TENANT, ORGANIZATION).await.0, 403);
    assert_eq!(denied.ask("Was steht heute an?").await.0, 403);
    let gateway = Gateway::start_with_config(&BUYER, config(&source), None).await;
    let other = Uuid::from_u128(77);
    assert_eq!(today(&gateway, TODAY, TENANT, other).await.0, 403);
    assert_eq!(today(&gateway, TODAY, other, ORGANIZATION).await.0, 403);
    let path = format!("{TODAY}?tenant_id={other}");
    assert_eq!(today(&gateway, &path, TENANT, ORGANIZATION).await.0, 400);
    assert_eq!(source.count(), 0);
}

#[tokio::test]
async fn attention_today_requires_a_configured_procurement_owner() {
    let source = owner(Vec::new()).await;
    let mut config = config(&source);
    config["procurement"] = Value::Null;
    let gateway = Gateway::start_with_config(&BUYER, config, None).await;
    assert_eq!(today(&gateway, TODAY, TENANT, ORGANIZATION).await.0, 503);
    assert_eq!(gateway.ask("Was steht heute an?").await.0, 503);
    assert_eq!(source.count(), 0);
}

#[tokio::test]
async fn attention_today_never_turns_denial_or_partial_data_into_counts() {
    for (status, response, expected) in [
        (401, json!({}), 401),
        (403, json!({}), 403),
        (404, json!({}), 503),
        (503, json!({}), 503),
        (200, json!({"overdue": 2}), 503),
        (200, json!({"overdue": 2, "unconfirmed": -1}), 503),
        (
            200,
            json!({"overdue": 2, "unconfirmed": 4, "truncated": true}),
            503,
        ),
    ] {
        let source = owner(vec![(COUNTS, status, response)]).await;
        let gateway = Gateway::start_with_config(&BUYER, config(&source), None).await;
        assert_eq!(
            today(&gateway, TODAY, TENANT, ORGANIZATION).await.0,
            expected
        );
        assert_eq!(
            gateway.ask("What needs my attention today?").await.0,
            expected
        );
    }
}

#[tokio::test]
async fn the_done_when_questions_are_answered_and_followed_up_without_a_model() {
    let owner = owners().await;
    let gateway = Gateway::start_with_config(&PERMISSIONS, config(&owner), None).await;

    let reader = Gateway::start_with_config(
        &[
            "inventory.warehouse.read",
            "inventory.warehouse-stock.directory.read",
        ],
        config(&owner),
        None,
    )
    .await;
    let bins = ask(&reader, "Do we still have room in the warehouse?", None).await;
    assert_eq!(bins["result"]["query"]["tool"], "bin_usage");
    assert_eq!(
        bins["answer"],
        "Bins shown with room left: 1 of 2 with known capacity. No capacity set: 1."
    );

    let used = ask(
        &gateway,
        "Welche Artikel enthalten NM2-AUT-00003?",
        Some(SESSION),
    )
    .await;
    assert_eq!(used["kind"], "assistant_answer", "{used}");
    let answer = &used;
    assert_eq!(
        answer["answer"],
        "3 Artikel enthalten NM2-AUT-00003: NM-1000 Machine NM, NM-2000 Machine NM2, NM-3000 Machine NM3."
    );
    let result = &answer["result"];
    assert_eq!(result["kind"], "articles", "{answer}");
    assert_eq!(result["total"], 3);
    assert_eq!(result["query"]["service"], "master-data");
    assert_eq!(result["query"]["tool"], "bom_where_used");
    assert_eq!(
        result["query"]["arguments"],
        json!({"sku": "NM2-AUT-00003"})
    );

    let cheapest = ask(&gateway, "welcher ist der billigste?", Some(SESSION)).await;
    assert_eq!(
        cheapest["answer"], "Am günstigsten ist NM-2000 Machine NM2 mit 1200.00 EUR/EA.",
        "{cheapest}"
    );

    // "Only those in stock" still narrows the list from the first question.
    let stocked = ask(&gateway, "nur die mit Bestand", Some(SESSION)).await;
    let answer = &stocked;
    assert_eq!(
        answer["answer"],
        "2 davon haben Bestand: NM-1000 Machine NM (2 EA), NM-3000 Machine NM3 (5 EA).",
        "{stocked}"
    );
    let rows = answer["result"]["rows"].as_array().unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[1]["on_hand"], each("5"));
    assert_eq!(rows[1]["sales_price"], eur("1800.00"));

    let prices = ask(
        &gateway,
        "Was kostet NM-MOTOR-48 bei welchem Lieferanten?",
        None,
    )
    .await;
    let answer = &prices;
    assert!(
        answer["answer"]
            .as_str()
            .unwrap()
            .starts_with("NM-MOTOR-48 Motor 48 V kostet bei Synthetic Motors 85.00 EUR/EA"),
        "{prices}"
    );
    assert_eq!(answer["result"]["kind"], "prices");

    // Without a conversation nothing is kept: a follow-up names what the assistant can do.
    let lost = ask(&gateway, "nur die mit Bestand", None).await;
    assert_eq!(lost["kind"], "clarification", "{lost}");
    assert_eq!(lost["reason"], "follow_up");
    assert!(
        lost["examples"]
            .as_array()
            .unwrap()
            .contains(&json!("Welche Artikel enthalten NM-1000?")),
        "{lost}"
    );
}

#[tokio::test]
async fn the_model_runs_an_owner_tool_and_answers_with_its_typed_result() {
    let owner = owners().await;
    let model = scripted(vec![
        tool("bom_where_used", &json!({"sku": "NM2-AUT-00003"})),
        done("Three machines contain NM2-AUT-00003.", &[1]),
    ])
    .await;
    let setup = Setup::new();
    let mut config = config(&owner);
    config["model"] = setup.model(model.addr);
    let gateway = Gateway::start_with_config(&PERMISSIONS, config, None).await;
    let goal = json!({"text": "In which machines do we use the automation part NM2-AUT-00003?",
                      "mode": "assistant_v1", "allow_model": true, "session_id": SESSION});
    let (status, body) = gateway.send(TENANT, &goal).await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["source"], "model", "{body}");
    assert_eq!(body["answer"], "Three machines contain NM2-AUT-00003.");
    assert_eq!(body["result"]["query"]["tool"], "bom_where_used");
    assert_eq!(body["result"]["total"], 3);
    let request: Value = serde_json::from_str(&model.requests()[0].body).unwrap();
    let system = request["messages"][0]["content"].as_str().unwrap();
    // Owner tools are offered next to the built-in reads; a built-in read keeps its name.
    for name in ["bom_where_used", "article_prices", "article_search"] {
        assert!(system.contains(name), "{name}");
    }
    assert!(!system.contains("Synthetic article_search."), "{system}");
    // The model's result is the conversation's last result: the follow-up needs no model.
    let stocked = ask(&gateway, "nur die mit Bestand", Some(SESSION)).await;
    assert_eq!(stocked["source"], "deterministic", "{stocked}");
    assert_eq!(stocked["result"]["total"], 2);
}
