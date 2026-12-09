"""Fixture conformance for #381; no owner, database or broker is started."""

import json
from copy import deepcopy
from fractions import Fraction
from uuid import UUID

from jsonschema import Draft202012Validator, FormatChecker
from referencing import Resource


def fixture_id(number):
    return str(UUID(int=number))


def pack_stock(conversion, purchase, stock_unit):
    source, target = conversion["from"], conversion["to"]
    purchase_step, stock_step = conversion["purchase_increment"], conversion["stock_increment"]
    assert purchase["unit"] == source["unit"] == purchase_step["unit"]
    assert stock_unit == target["unit"] == stock_step["unit"]
    assert source["value"] == "1"
    if conversion["kind"] == "inherited":
        assert source == target and purchase_step == stock_step
    else:
        assert source["unit"] != target["unit"]
    quantity = Fraction(purchase["value"])
    assert quantity % Fraction(purchase_step["value"]) == 0
    converted = quantity * Fraction(target["value"])
    assert converted % Fraction(stock_step["value"]) == 0
    return converted


def check_terms(terms, plan):
    assert plan["planId"] == terms["plan_id"]
    rows = plan["buyRows"]
    row_keys = [(row["sku"], row["revision"] or "") for row in rows]
    assert row_keys == sorted(set(row_keys))
    cents = 0
    for row, line in zip(rows, terms["lines"], strict=True):
        assert (line["sku"], line["revision"]) == (row["sku"], row["revision"])
        conversion = line["conversion"]
        stock, purchase = line["ordered_stock"], line["ordered_purchase"]
        assert stock == row["uncoveredStock"]
        assert conversion["article_id"] == row["articleId"]
        assert conversion["unit_roles_revision"] == row["unitRolesRevision"]
        assert conversion["stock_increment"] == row["stockIncrement"]
        assert pack_stock(conversion, purchase, stock["unit"]) == Fraction(stock["value"])

        price, posted = line["unit_price"], line["line_net"]
        basis = price["per"]
        priced = {purchase["unit"]: purchase["value"], stock["unit"]: stock["value"]}
        assert basis["unit"] in priced
        exact = Fraction(priced[basis["unit"]]) * Fraction(price["amount"]) / Fraction(basis["value"])
        assert line["unrounded_net"] == {"numerator": str(exact.numerator), "denominator": str(exact.denominator)}
        assert price["currency"] == posted["currency"] == terms["document_net"]["currency"]
        rounded = (exact * 100 + Fraction(1, 2)) // 1
        assert Fraction(posted["amount"]) * 100 == rounded
        cents += rounded
    assert Fraction(terms["document_net"]["amount"]) * 100 == cents


def issue_matches_review(command, approval, terms):
    return (
        approval["plan_id"] == terms["plan_id"]
        and command["terms_revision"] == approval["terms_revision"] == terms["terms_revision"]
        and command["policy_id"] == approval["policy_id"]
        and command["policy_revision"] == approval["policy_revision"]
        and approval["document_net"] == terms["document_net"]
        and not approval["remaining_stages"]
    )


def wire_matches(envelope, headers, action):
    expected = f"v1.business.{envelope['tenantId']}.inventory.event.{action}.v2"
    fields = {
        "Protocol-Version": "protocolVersion", "Schema-Version": "schemaVersion",
        "Service-Version": "serviceVersion", "Message-Id": "messageId",
        "Correlation-Id": "correlationId", "Causation-Id": "causationId",
        "Source": "sourceService", "Tenant-Id": "tenantId", "Organization-Id": "organizationId",
    }
    return (
        envelope["messageType"] == expected
        and all(headers.get(f"Erp4us-{header}") == envelope.get(field) for header, field in fields.items())
        and headers["Content-Type"] == "application/json"
        and headers["Nats-Msg-Id"] == envelope["messageId"]
        and len(json.dumps(envelope, separators=(",", ":")).encode()) <= 7 * 1024
    )


def check(root, registry, legacy_wire, legacy_receipt_wire, legacy_source, legacy_batch, legacy_approval):
    proposals = root / "proposals"
    inventory = proposals / "inventory-exact-planned-draft-v2.json"
    procurement = proposals / "procurement-exact-planned-draft-v3.json"
    for path in (inventory, procurement):
        schema = json.loads(path.read_text())
        Draft202012Validator.check_schema(schema)
        registry = registry.with_resource(path.as_uri(), Resource.from_contents(schema))

    def shape(path, name):
        return Draft202012Validator(
            {"$ref": f"{path.as_uri()}#/$defs/{name}"},
            registry=registry, format_checker=FormatChecker(),
        )

    sample = json.loads((proposals / "examples/exact-planned-purchasing.json").read_text())
    netted, headers = (sample["netted"][key] for key in ("envelope", "headers"))
    plan = netted["payload"]
    netted_shape = shape(inventory, "netted")
    netted_shape.validate(netted)
    assert wire_matches(netted, headers, "material-plan.netted")
    assert not wire_matches(netted, {**headers, "Erp4us-Organization-Id": fixture_id(1)}, "material-plan.netted")
    assert not wire_matches(netted, {**headers, "Erp4us-Schema-Version": "1.0.0"}, "material-plan.netted")
    assert not legacy_wire.is_valid(netted)
    legacy_plan = json.loads((root / "examples/nats/inventory-material-plan-netted-v1.json").read_text())
    legacy_wire.validate(legacy_plan)
    assert not netted_shape.is_valid(legacy_plan)
    assert not legacy_wire.is_valid({
        **netted, "messageType": legacy_plan["messageType"], "schemaVersion": "1.0.0",
    })  # Changing the version labels does not create valid v1 buy rows.
    # A legacy source for an actual legacy plan still has its original shape.
    legacy_source.validate({"plan_id": legacy_plan["payload"]["planId"], "lines": [{
        "purchase_order_id": fixture_id(10), "purchase_line_id": fixture_id(11),
        "sku": "NM-ENDPLATE", "revision": None, "unit": "EA", "ordered_pieces": "12",
    }]})

    for index, terms in enumerate(sample["documents"]):
        document_plan = plan
        if index:
            line, = terms["lines"]
            conversion = line["conversion"]
            document_plan = {
                **plan, "planId": terms["plan_id"], "lineId": fixture_id(12), "buyRows": [{
                    "sku": "COUNT-LEAF", "revision": None, "uncoveredStock": {"value": "2", "unit": "EA"},
                    "articleId": conversion["article_id"], "unitRolesRevision": 1,
                    "stockIncrement": {"value": "1", "unit": "EA"},
                }],
            }
            netted_shape.validate({**netted, "messageId": fixture_id(13), "payload": document_plan})
        shape(procurement, "terms").validate(terms)
        check_terms(terms, document_plan)

        first_id = 100 + 10 * index
        selection = {
            "command_id": fixture_id(first_id), "expected_revision": terms["terms_revision"] - 1,
            "quote_draft_ids": [line["quote_draft_id"] for line in terms["lines"]],
        }
        shape(procurement, "selectionCommand").validate(selection)
        issue = {
            "command_id": fixture_id(first_id + 1), "terms_revision": terms["terms_revision"],
            "policy_id": fixture_id(first_id + 2), "policy_revision": 1,
        }
        approval_command = {**issue, "command_id": fixture_id(first_id + 3), "stage_key": "initial-review"}
        shape(procurement, "approveCommand").validate(approval_command)
        issue_shape = shape(procurement, "issueCommand")
        issue_shape.validate(issue)
        assert not issue_shape.is_valid({**issue, "document_net": terms["document_net"]})
        approval = {
            "plan_id": terms["plan_id"], "terms_revision": approval_command["terms_revision"],
            "policy_id": issue["policy_id"], "policy_revision": issue["policy_revision"],
            "document_net": terms["document_net"], "remaining_stages": [],
        }
        shape(procurement, "approval").validate(approval)
        assert issue_matches_review(issue, approval, terms)
        assert not issue_matches_review({**issue, "policy_revision": 2}, approval, terms)
        assert not issue_matches_review(issue, approval, {**terms, "terms_revision": terms["terms_revision"] + 1})
        assert not issue_matches_review(issue, {**approval, "remaining_stages": ["budget-review"]}, terms)
        wrong_currency = "EUR" if terms["document_net"]["currency"] == "USD" else "USD"
        assert not issue_matches_review(issue, {
            **approval, "document_net": {**approval["document_net"], "currency": wrong_currency},
        }, terms)
        batch = {
            "batch_id": fixture_id(first_id + 4), "plan_id": terms["plan_id"],
            "purchase_order_id": fixture_id(first_id + 5), "supplier_id": terms["supplier_id"],
            "approved_terms_revision": approval["terms_revision"], "policy_id": issue["policy_id"],
            "policy_revision": issue["policy_revision"], "issued_at": "2026-11-28T09:00:00Z",
            "rounding": terms["rounding"], "document_net": approval["document_net"],
            "lines": [
                {**line, "purchase_line_id": fixture_id(first_id + 6 + offset)}
                for offset, line in enumerate(terms["lines"])
            ],
        }
        shape(procurement, "issuedBatch").validate(batch)
        assert batch["approved_terms_revision"] == approval["terms_revision"] == terms["terms_revision"]
        assert not legacy_batch.is_valid(batch)
        assert not legacy_approval.is_valid(approval)

        source_fields = ("purchase_line_id", "sku", "revision", "ordered_purchase", "ordered_stock", "conversion")
        source = {
            "plan_id": batch["plan_id"], "purchase_order_id": batch["purchase_order_id"],
            "lines": [{field: line[field] for field in source_fields} for line in batch["lines"]],
        }
        source_shape = shape(procurement, "receiptSource")
        source_shape.validate(source)
        assert not legacy_source.is_valid(source)
        assert not source_shape.is_valid({**source, "supplier_id": batch["supplier_id"]})
        assert not source_shape.is_valid({**source, "lines": [batch["lines"][0]]})
        for field in ("ordered_stock", "conversion"):
            stripped = {key: value for key, value in source["lines"][0].items() if key != field}
            assert not source_shape.is_valid({**source, "lines": [stripped]})

        for offset, line in enumerate(source["lines"]):
            quantity = line["ordered_stock"]
            fake_legacy_line = {
                "purchase_order_id": source["purchase_order_id"], "purchase_line_id": line["purchase_line_id"],
                "sku": line["sku"], "revision": line["revision"], "ordered_pieces": quantity["value"],
                "unit": quantity["unit"],
            }
            # KG fails v1 shape even when relabeled EA; EA shape alone cannot preserve CASE or USD terms.
            legacy_candidate = {"plan_id": source["plan_id"], "lines": [fake_legacy_line]}
            if quantity["unit"] == "KG":
                assert not legacy_source.is_valid(legacy_candidate)
                assert not legacy_source.is_valid({
                    **legacy_candidate, "lines": [{**fake_legacy_line, "unit": "EA"}],
                })
            else:
                legacy_source.validate(legacy_candidate)
                price = batch["lines"][offset]["unit_price"]
                assert price["currency"] != "EUR" or price["per"] != {"value": "1", "unit": "EA"}
                assert (100 * Fraction(price["amount"]) / Fraction(price["per"]["value"])).denominator != 1
                assert not source_shape.is_valid(legacy_candidate)

            lot = sample["lots"][line["sku"]]
            accepted = lot["accepted_purchase"]
            receipt_id = fixture_id(first_id + 100 + offset)
            shape(inventory, "prepareReceipt").validate({
                "accepted_purchase": accepted, "acknowledged_receipt_id": None,
            })
            shape(inventory, "confirmReceipt").validate({"receipt_id": receipt_id, "accepted_purchase": accepted})
            saved = {**lot, "receipt_id": receipt_id, "conversion": line["conversion"], "state": "posted"}
            shape(inventory, "receiptLot").validate(saved)
            expected = Fraction(lot["accepted_stock"]["value"])
            assert lot["accepted_stock"]["unit"] == quantity["unit"]
            assert pack_stock(saved["conversion"], accepted, quantity["unit"]) == expected <= Fraction(quantity["value"])
            if saved["conversion"]["kind"] == "fixed-pack":
                current = deepcopy(saved["conversion"])
                current["rule_revision"] += 1
                current["to"]["value"] = "10"
                assert pack_stock(current, accepted, quantity["unit"]) != expected

            posted = {
                **netted, "messageType": netted["messageType"].replace("material-plan.netted", "purchase-receipt.posted"),
                "messageId": fixture_id(first_id + 200 + offset), "correlationId": fixture_id(first_id + 200 + offset),
                "payload": {
                    "receiptId": receipt_id, "planId": source["plan_id"],
                    "purchaseOrderId": source["purchase_order_id"], "purchaseLineId": line["purchase_line_id"],
                    "sku": line["sku"], "revision": line["revision"], "acceptedStock": lot["accepted_stock"],
                    "receiptSequence": 1,
                },
            }
            del posted["causationId"]
            receipt_shape = shape(inventory, "receiptPosted")
            receipt_shape.validate(posted)
            receipt_headers = {
                **headers, "Erp4us-Message-Id": posted["messageId"],
                "Erp4us-Correlation-Id": posted["correlationId"], "Nats-Msg-Id": posted["messageId"],
            }
            del receipt_headers["Erp4us-Causation-Id"]
            assert wire_matches(posted, receipt_headers, "purchase-receipt.posted")
            assert not receipt_shape.is_valid({**posted, "causationId": posted["messageId"]})
            assert not legacy_receipt_wire.is_valid(posted)
            assert not legacy_receipt_wire.is_valid({
                **posted, "messageType": posted["messageType"][:-1] + "1", "schemaVersion": "1.0.0",
            })

    for invalid in (0.125, "0.1250", "0.0000001", "0", "-0.125"):
        row = {**plan["buyRows"][1], "uncoveredStock": {"value": invalid, "unit": "KG"}}
        assert not netted_shape.is_valid({**netted, "payload": {**plan, "buyRows": [row]}})
