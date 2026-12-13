use super::*;
use serde_json::{Value, json};

pub(crate) fn orders() -> Vec<Value> {
    let fixture: Value = serde_json::from_str(include_str!(
        "../../../../../contracts/proposals/examples/exact-planned-purchasing.json"
    ))
    .unwrap();
    let mut documents = fixture["documents"].as_array().unwrap().clone();
    let buy_allocations = &fixture["mixed_sourcing"]["allocations"].as_array().unwrap()[1..];
    for allocation in buy_allocations {
        let mut document = documents[1].clone();
        document["draft_id"] = allocation["allocation_id"].clone();
        document["supplier_id"] = allocation["supplier_id"].clone();
        document["document_net"] = json!({
            "currency": allocation["currency"],
            "amount": allocation["expected_net"],
        });
        let line = &mut document["lines"][0];
        line["sku"] = fixture["mixed_sourcing"]["demand_sku"].clone();
        line["demand_id"] =
            fixture["netted"]["envelope"]["payload"]["demandRows"][1]["demandId"].clone();
        line["conversion"]["article_id"] =
            fixture["netted"]["envelope"]["payload"]["demandRows"][1]["articleId"].clone();
        line["allocation_id"] = allocation["allocation_id"].clone();
        line["ordered_purchase"] = allocation["stock"].clone();
        line["ordered_stock"] = allocation["stock"].clone();
        line["selected_offer"]["tier"]["unit_price"]["amount"] = allocation["unit_price"].clone();
        line["selected_offer"]["tier"]["unit_price"]["currency"] = allocation["currency"].clone();
        line["line_net"] = json!({
            "currency": allocation["currency"],
            "amount": allocation["expected_net"],
        });
        line["unrounded_net"] = json!({
            "numerator": allocation["expected_net"].as_str().unwrap().split_once('.').unwrap().0,
            "denominator": "1",
        });
        documents.push(document);
    }
    let mut next = 1000;
    for document in &mut documents {
        document["approved_terms_revision"] = document
            .as_object_mut()
            .unwrap()
            .remove("terms_revision")
            .unwrap();
        document["purchase_order_id"] = json!(Uuid::from_u128(next));
        next += 1;
        document["policy_id"] = json!(Uuid::from_u128(99));
        document["policy_revision"] = json!(1);
        document["issued_at"] = json!("2026-11-28T08:00:00Z");
        for line in document["lines"].as_array_mut().unwrap() {
            line["purchase_line_id"] = json!(Uuid::from_u128(next));
            next += 1;
        }
    }
    documents
}

fn checked(value: Value) -> Result<Order, InvalidEvidence> {
    serde_json::from_value::<Order>(value)
        .map_err(|_| InvalidEvidence)?
        .checked()
}

#[test]
fn preserves_original_purchase_stock_and_currency_and_keeps_allocations_distinct() {
    let values = orders();
    for value in &values {
        let order = checked(value.clone()).unwrap();
        assert_eq!(serde_json::to_value(&order).unwrap(), *value);
        let source = serde_json::to_value(order.receipt_source().unwrap()).unwrap();
        assert_eq!(
            source["lines"][0]["conversion"],
            value["lines"][0]["conversion"]
        );
        assert_eq!(
            source["lines"][0]["ordered_stock"],
            value["lines"][0]["ordered_stock"]
        );
        assert_eq!(
            source["lines"][0]["ordered_purchase"],
            value["lines"][0]["ordered_purchase"]
        );
        assert!(source["lines"][0].get("selected_offer").is_none());
    }
    assert_eq!(
        values[0]["lines"][0]["ordered_purchase"],
        json!({"value": "2", "unit": "CASE"})
    );
    assert_eq!(
        values[0]["lines"][0]["ordered_stock"],
        json!({"value": "24", "unit": "EA"})
    );
    assert_eq!(
        values[0]["lines"][1]["ordered_stock"],
        json!({"value": "0.125", "unit": "KG"})
    );
    assert_eq!(
        values[1]["document_net"],
        json!({"amount": "2.51", "currency": "USD"})
    );
    assert_eq!(
        values[2]["lines"][0]["demand_id"],
        values[3]["lines"][0]["demand_id"]
    );
    assert_ne!(
        values[2]["lines"][0]["allocation_id"],
        values[3]["lines"][0]["allocation_id"]
    );
    assert_ne!(values[2]["supplier_id"], values[3]["supplier_id"]);
}

#[test]
fn rejects_malformed_or_contradictory_evidence_without_defaulting_to_zero() {
    let value = orders().remove(0);
    let mut missing = value.clone();
    missing["lines"][0]
        .as_object_mut()
        .unwrap()
        .remove("revision");
    assert!(checked(missing).is_err());
    let mut wrong_rule = value.clone();
    wrong_rule["lines"][0]["conversion"]["to"]["value"] = json!("10");
    assert!(checked(wrong_rule).is_err());
    let mut wrong_currency = value.clone();
    wrong_currency["lines"][0]["line_net"]["currency"] = json!("USD");
    assert!(checked(wrong_currency).is_err());
    let mut positional = value.clone();
    positional["lines"][0]["ordered_stock"] = json!(["24", "EA"]);
    assert!(checked(positional).is_err());
    let mut invented_money_field = value.clone();
    invented_money_field["document_net"]["exchanged_from"] = json!("USD");
    assert!(checked(invented_money_field).is_err());
    let mut wrong_ratio = value.clone();
    wrong_ratio["lines"][0]["unrounded_net"] = json!({"numerator": "54", "denominator": "500"});
    assert!(checked(wrong_ratio).is_err());
    let mut zero = orders().remove(1);
    zero["lines"][0]["selected_offer"]["tier"]["unit_price"]["amount"] = json!("0");
    zero["lines"][0]["unrounded_net"] = json!({"numerator": "0", "denominator": "1"});
    zero["lines"][0]["line_net"]["amount"] = json!("0.00");
    zero["document_net"]["amount"] = json!("0.00");
    assert!(checked(zero.clone()).is_ok());
    zero["lines"][0]["line_net"]
        .as_object_mut()
        .unwrap()
        .remove("amount");
    assert!(checked(zero).is_err());
}
