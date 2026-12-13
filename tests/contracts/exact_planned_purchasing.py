"""Fixture conformance for #381; no owner, database or broker is started."""

import json
from copy import deepcopy
from datetime import datetime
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


def unallocated(row, allocations):
    seen = set()
    remaining = Fraction(row["netShortageStock"]["value"])
    increment = row["stockIncrement"]
    for allocation in allocations:
        assert allocation["demand_id"] == row["demandId"]
        assert allocation["allocation_id"] not in seen
        seen.add(allocation["allocation_id"])
        stock = allocation["allocated_stock"]
        quantity = Fraction(stock["value"])
        assert stock["unit"] == row["netShortageStock"]["unit"] == increment["unit"]
        assert 0 < quantity <= remaining and quantity % Fraction(increment["value"]) == 0
        remaining -= quantity
    return remaining


def must_reject(check, *args):
    try:
        check(*args)
    except AssertionError:
        return
    raise AssertionError(f"{check.__name__} accepted invalid fixture")


def selected_tier(offer, quantities, issued_at):
    minimum, increment = offer["minimum_order"], offer["order_increment"]
    assert minimum["unit"] == increment["unit"]
    ordered = quantities[minimum["unit"]]
    if ordered < Fraction(minimum["value"]) or ordered % Fraction(increment["value"]):
        return None

    tiers = offer["tiers"]
    assert len({tier["tier_id"] for tier in tiers}) == len(tiers)
    assert len({tier["threshold"]["unit"] for tier in tiers}) == 1
    assert len({tier["threshold"]["value"] for tier in tiers}) == len(tiers)
    assert len({tier["unit_price"]["currency"] for tier in tiers}) == 1
    now = datetime.fromisoformat(issued_at)
    eligible = []
    for tier in tiers:
        start = datetime.fromisoformat(tier["valid_from"])
        end = datetime.fromisoformat(tier["valid_until"])
        assert start < end
        threshold = tier["threshold"]
        if start <= now < end and quantities[threshold["unit"]] >= Fraction(threshold["value"]):
            eligible.append(tier)
    return max(eligible, key=lambda tier: Fraction(tier["threshold"]["value"]), default=None)


def check_terms(terms, plan, allocations, offers, issued_at):
    assert plan["planId"] == terms["plan_id"]
    rows = {row["demandId"]: row for row in plan["demandRows"]}
    cents = 0
    for line in terms["lines"]:
        allocation = allocations[line["allocation_id"]]
        assert allocation["kind"] == "buy" and allocation["plan_id"] == terms["plan_id"]
        assert line["demand_id"] == allocation["demand_id"]
        row = rows[line["demand_id"]]
        assert (line["sku"], line["revision"]) == (row["sku"], row["revision"])
        conversion = line["conversion"]
        stock, purchase = line["ordered_stock"], line["ordered_purchase"]
        assert stock == allocation["allocated_stock"]
        assert conversion["article_id"] == row["articleId"]
        assert conversion["unit_roles_revision"] == row["unitRolesRevision"]
        assert conversion["stock_increment"] == row["stockIncrement"]
        assert pack_stock(conversion, purchase, stock["unit"]) == Fraction(stock["value"])

        selected = line["selected_offer"]
        offer = offers[selected["offer_id"]]
        assert offer["supplier_id"] == terms["supplier_id"] and offer["article_id"] == row["articleId"]
        assert all(offer[key] == value for key, value in selected.items() if key != "tier")
        assert offer["minimum_order"]["unit"] == purchase["unit"]
        priced = {purchase["unit"]: Fraction(purchase["value"]), stock["unit"]: Fraction(stock["value"])}
        assert selected_tier(offer, priced, issued_at) == selected["tier"]
        price, posted = selected["tier"]["unit_price"], line["line_net"]
        basis = price["per"]
        assert basis["unit"] in priced
        exact = priced[basis["unit"]] * Fraction(price["amount"]) / Fraction(basis["value"])
        assert line["unrounded_net"] == {"numerator": str(exact.numerator), "denominator": str(exact.denominator)}
        assert price["currency"] == posted["currency"] == terms["document_net"]["currency"]
        rounded = (exact * 100 + Fraction(1, 2)) // 1
        assert Fraction(posted["amount"]) * 100 == rounded
        cents += rounded
    assert Fraction(terms["document_net"]["amount"]) * 100 == cents


def issue_matches_review(command, approval, terms):
    return (
        approval["plan_id"] == terms["plan_id"]
        and approval["draft_id"] == terms["draft_id"]
        and command["terms_revision"] == approval["terms_revision"] == terms["terms_revision"]
        and command["policy_id"] == approval["policy_id"]
        and command["policy_revision"] == approval["policy_revision"]
        and approval["document_net"] == terms["document_net"]
        and not approval["remaining_stages"]
    )


def check_bindings(orders):
    drafts, order_ids, line_ids, claims = set(), set(), set(), set()
    for order in orders:
        assert order["draft_id"] not in drafts and order["purchase_order_id"] not in order_ids
        drafts.add(order["draft_id"])
        order_ids.add(order["purchase_order_id"])
        for line in order["lines"]:
            assert line["allocation_id"] not in claims and line["purchase_line_id"] not in line_ids
            claims.add(line["allocation_id"])
            line_ids.add(line["purchase_line_id"])


def posted_by_allocation(orders, facts):
    lines = {
        (order["purchase_order_id"], line["purchase_line_id"]): (order["plan_id"], line)
        for order in orders for line in order["lines"]
    }
    receipts, sequences, totals = {}, {}, {}
    for fact in facts:
        payload = fact["payload"]
        receipt_id = payload["receiptId"]
        if receipt_id in receipts:
            assert receipts[receipt_id] == fact
            continue
        key = (payload["purchaseOrderId"], payload["purchaseLineId"])
        plan_id, line = lines[key]
        allocation_id = line["allocation_id"]
        assert (payload["planId"], payload["demandId"], payload["allocationId"]) == (
            plan_id, line["demand_id"], allocation_id,
        )
        sequences[key] = sequences.get(key, 0) + 1
        assert payload["receiptSequence"] == sequences[key]
        stock, limit = payload["acceptedStock"], line["ordered_stock"]
        assert stock["unit"] == limit["unit"]
        totals[allocation_id] = totals.get(allocation_id, Fraction(0)) + Fraction(stock["value"])
        assert totals[allocation_id] <= Fraction(limit["value"])
        receipts[receipt_id] = fact
    return totals


def check_volume(offer, offer_shape, issued_at):
    offer_shape.validate(offer)
    baselines = [(100, "10", 1000), (999, "10", 9990), (1000, "8", 8000)]
    for ordered, amount, total in baselines:
        tier = selected_tier(offer, {"EA": Fraction(ordered)}, issued_at)
        price = tier["unit_price"]
        assert price["amount"] == amount
        assert ordered * Fraction(price["amount"]) / Fraction(price["per"]["value"]) == total
    for ordered in (49, 99):
        assert selected_tier(offer, {"EA": Fraction(ordered)}, issued_at) is None
    # Independent orders of 500 each do not qualify for the 1,000 tier.
    assert selected_tier(offer, {"EA": Fraction(500)}, issued_at) == offer["tiers"][0]
    assert selected_tier(offer, {"EA": Fraction(1000)}, offer["tiers"][1]["valid_until"]) is None
    off_increment = {**offer, "order_increment": {"value": "5", "unit": "EA"}}
    assert selected_tier(off_increment, {"EA": Fraction(999)}, issued_at) is None

    frozen = deepcopy(selected_tier(offer, {"EA": Fraction(1000)}, issued_at))
    revised = deepcopy(offer)
    revised["offer_revision"] += 1
    revised["tiers"][1]["tier_revision"] += 1
    revised["tiers"][1]["unit_price"]["amount"] = "9"
    offer_shape.validate(revised)
    different_offer = {**offer, "offer_id": fixture_id(999)}
    offer_shape.validate(different_offer)
    assert len({(row["offer_id"], row["offer_revision"]) for row in (offer, revised, different_offer)}) == 3
    assert selected_tier(revised, {"EA": Fraction(1000)}, issued_at)["unit_price"]["amount"] == "9"
    assert frozen == offer["tiers"][1] and frozen["unit_price"]["amount"] == "8"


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

    rows = plan["demandRows"]
    row_keys = [(row["sku"], row["revision"] or "") for row in rows]
    assert row_keys == sorted(set(row_keys))
    assert len({row["demandId"] for row in rows}) == len(rows)
    documents = sample["documents"]
    lots = {
        line["allocation_id"]: sample["lots"][line["sku"]]
        for terms in documents for line in terms["lines"]
    }
    allocations = {
        line["allocation_id"]: {
            "plan_id": plan["planId"], "demand_id": line["demand_id"],
            "allocation_id": line["allocation_id"], "kind": "buy", "allocated_stock": line["ordered_stock"],
        }
        for terms in documents for line in terms["lines"]
    }
    mixed = sample["mixed_sourcing"]
    mixed_row = next(row for row in rows if row["sku"] == mixed["demand_sku"])
    mixed_allocations = []
    issued_at = "2026-11-28T09:00:00Z"
    for index, part in enumerate(mixed["allocations"]):
        allocation_id = part["allocation_id"]
        allocation = {
            "plan_id": plan["planId"], "demand_id": mixed_row["demandId"],
            "allocation_id": allocation_id, "kind": part["kind"], "allocated_stock": part["stock"],
        }
        mixed_allocations.append(allocation)
        allocations[allocation_id] = allocation
        if part["kind"] == "make":
            continue
        terms = deepcopy(documents[1])
        net = {"amount": part["expected_net"], "currency": part["currency"]}
        terms.update(draft_id=fixture_id(600 + index), supplier_id=part["supplier_id"], document_net=net)
        line, = terms["lines"]
        exact = Fraction(net["amount"])
        line.update(
            demand_id=mixed_row["demandId"], allocation_id=allocation_id, sku=mixed_row["sku"],
            quote_draft_id=fixture_id(610 + index), ordered_purchase=part["stock"], ordered_stock=part["stock"],
            unrounded_net={"numerator": str(exact.numerator), "denominator": str(exact.denominator)}, line_net=net,
        )
        line["conversion"]["article_id"] = mixed_row["articleId"]
        offer = line["selected_offer"]
        offer["offer_id"] = fixture_id(620 + index)
        offer["tier"]["tier_id"] = fixture_id(630 + index)
        offer["tier"]["unit_price"].update(amount=part["unit_price"], currency=part["currency"])
        documents.append(terms)
        quantity = {"value": part["received"], "unit": "EA"}
        lots[allocation_id] = {"accepted_purchase": quantity, "accepted_stock": quantity}

    assert unallocated(mixed_row, mixed_allocations[:2]) == 40
    assert unallocated(mixed_row, mixed_allocations) == 0
    extra = {**mixed_allocations[-1], "allocation_id": fixture_id(700)}
    must_reject(unallocated, mixed_row, [*mixed_allocations, extra])
    must_reject(unallocated, mixed_row, [mixed_allocations[0], mixed_allocations[0]])
    for row in rows:
        assigned = [a for a in allocations.values() if a["demand_id"] == row["demandId"]]
        unallocated(row, assigned)
        for allocation in assigned:
            shape(inventory, "allocation").validate(allocation)
            if allocation["kind"] == "buy":
                shape(inventory, "allocateBuy").validate({
                    "command_id": allocation["allocation_id"], "allocated_stock": allocation["allocated_stock"],
                })
        if row["sku"] == "WEIGHT-LEAF":
            assert unallocated(row, assigned) == Fraction("0.075")
            for value, unit in (("0.0751", "KG"), ("0.076", "KG"), ("0.001", "EA")):
                extra = {
                    **assigned[0], "allocation_id": fixture_id(701), "allocated_stock": {"value": value, "unit": unit},
                }
                must_reject(unallocated, row, [*assigned, extra])

    offer_shape = shape(procurement, "offer")
    check_volume(sample["volume_offer"], offer_shape, issued_at)
    offers = {}
    for terms in documents:
        for line in terms["lines"]:
            offer = {key: value for key, value in line["selected_offer"].items() if key != "tier"}
            offer.update(
                supplier_id=terms["supplier_id"], article_id=line["conversion"]["article_id"],
                tiers=[line["selected_offer"]["tier"]],
            )
            offer_shape.validate(offer)
            offers[offer["offer_id"]] = offer

    orders, facts = [], []
    for index, terms in enumerate(documents):
        shape(procurement, "terms").validate(terms)
        check_terms(terms, plan, allocations, offers, issued_at)
        wrong_supplier = {**terms, "supplier_id": fixture_id(2)}
        must_reject(check_terms, wrong_supplier, plan, allocations, offers, issued_at)
        offer_id = terms["lines"][0]["selected_offer"]["offer_id"]
        current_offer = {**offers[offer_id], "offer_revision": offers[offer_id]["offer_revision"] + 1}
        must_reject(check_terms, terms, plan, allocations, {**offers, offer_id: current_offer}, issued_at)

        first_id = 100 + 10 * index
        selection = {
            "command_id": fixture_id(first_id), "expected_revision": terms["terms_revision"] - 1,
            "selections": [{
                "quote_draft_id": line["quote_draft_id"], "allocation_id": line["allocation_id"],
                "offer_id": line["selected_offer"]["offer_id"], "offer_revision": line["selected_offer"]["offer_revision"],
                "tier_id": line["selected_offer"]["tier"]["tier_id"],
                "tier_revision": line["selected_offer"]["tier"]["tier_revision"],
            } for line in terms["lines"]],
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
            "plan_id": terms["plan_id"], "draft_id": terms["draft_id"],
            "terms_revision": approval_command["terms_revision"],
            "policy_id": issue["policy_id"], "policy_revision": issue["policy_revision"],
            "document_net": terms["document_net"], "remaining_stages": [],
        }
        shape(procurement, "approval").validate(approval)
        assert issue_matches_review(issue, approval, terms)
        assert not issue_matches_review({**issue, "policy_revision": 2}, approval, terms)
        assert not issue_matches_review(issue, {**approval, "draft_id": fixture_id(1)}, terms)
        assert not issue_matches_review(issue, approval, {**terms, "terms_revision": terms["terms_revision"] + 1})
        assert not issue_matches_review(issue, {**approval, "remaining_stages": ["budget-review"]}, terms)
        wrong_currency = "EUR" if terms["document_net"]["currency"] == "USD" else "USD"
        assert not issue_matches_review(issue, {
            **approval, "document_net": {**approval["document_net"], "currency": wrong_currency},
        }, terms)
        order = {
            "draft_id": terms["draft_id"], "plan_id": terms["plan_id"],
            "purchase_order_id": fixture_id(first_id + 5), "supplier_id": terms["supplier_id"],
            "approved_terms_revision": approval["terms_revision"], "policy_id": issue["policy_id"],
            "policy_revision": issue["policy_revision"], "issued_at": issued_at,
            "rounding": terms["rounding"], "document_net": approval["document_net"],
            "lines": [
                {**line, "purchase_line_id": fixture_id(first_id + 6 + offset)}
                for offset, line in enumerate(terms["lines"])
            ],
        }
        shape(procurement, "issuedOrder").validate(order)
        orders.append(order)
        assert order["approved_terms_revision"] == approval["terms_revision"] == terms["terms_revision"]
        assert not legacy_batch.is_valid(order)
        assert not legacy_approval.is_valid(approval)

        source_fields = (
            "purchase_line_id", "demand_id", "allocation_id", "sku", "revision",
            "ordered_purchase", "ordered_stock", "conversion",
        )
        source = {
            "plan_id": order["plan_id"], "purchase_order_id": order["purchase_order_id"],
            "lines": [{field: line[field] for field in source_fields} for line in order["lines"]],
        }
        source_shape = shape(procurement, "receiptSource")
        source_shape.validate(source)
        assert not legacy_source.is_valid(source)
        assert not source_shape.is_valid({**source, "supplier_id": order["supplier_id"]})
        assert not source_shape.is_valid({**source, "lines": [order["lines"][0]]})
        for field in ("demand_id", "allocation_id", "ordered_stock", "conversion"):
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
                price = order["lines"][offset]["selected_offer"]["tier"]["unit_price"]
                assert price["currency"] != "EUR" or price["per"] != {"value": "1", "unit": "EA"}
                assert not source_shape.is_valid(legacy_candidate)

            lot = lots[line["allocation_id"]]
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
                    "demandId": line["demand_id"], "allocationId": line["allocation_id"],
                    "purchaseOrderId": source["purchase_order_id"], "purchaseLineId": line["purchase_line_id"],
                    "sku": line["sku"], "revision": line["revision"], "acceptedStock": lot["accepted_stock"],
                    "receiptSequence": 1,
                },
            }
            del posted["causationId"]
            receipt_shape = shape(inventory, "receiptPosted")
            receipt_shape.validate(posted)
            facts.append(posted)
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

    check_bindings(orders)
    duplicate_order = {
        **orders[-1], "draft_id": fixture_id(740), "purchase_order_id": fixture_id(741),
        "lines": [{**orders[-1]["lines"][0], "purchase_line_id": fixture_id(742)}],
    }
    must_reject(check_bindings, [*orders, duplicate_order])
    totals = posted_by_allocation(orders, [*facts, facts[-1]])
    fulfilled = sum(totals.get(a["allocation_id"], 0) for a in mixed_allocations)
    assert fulfilled == 17
    assert Fraction(mixed_row["netShortageStock"]["value"]) - fulfilled == 83
    assert mixed_allocations[0]["allocation_id"] not in totals
    last = facts[-1]
    for changed in (
        {**last["payload"], "receiptSequence": 2},  # changed content under an existing receipt ID
        {
            **last["payload"], "allocationId": mixed_allocations[1]["allocation_id"],
            "receiptId": fixture_id(743), "receiptSequence": 2,
        },
        {**last["payload"], "receiptId": fixture_id(744)},  # reused issued line sequence
        {
            **last["payload"], "receiptId": fixture_id(745), "receiptSequence": 2,
            "acceptedStock": {"value": "36", "unit": "EA"},  # 5 already posted; exceeds the 40 EA allocation
        },
    ):
        receipt_message = fixture_id(746)
        candidate = {**last, "messageId": receipt_message, "correlationId": receipt_message, "payload": changed}
        receipt_shape.validate(candidate)
        must_reject(posted_by_allocation, orders, [*facts, candidate])

    for invalid in (0.125, "0.1250", "0.0000001", "0", "-0.125"):
        row = {**rows[-1], "netShortageStock": {"value": invalid, "unit": "KG"}}
        assert not netted_shape.is_valid({**netted, "payload": {**plan, "demandRows": [row]}})
