"""Verify exact supplier quote drafts through both real HTTP owners."""
from concurrent.futures import ThreadPoolExecutor
from copy import deepcopy
import json
import os
from pathlib import Path
from uuid import uuid4

from identity_fixture import EXTERNAL_ORGANIZATION, ORGANIZATION, OTHER_ORGANIZATION, OTHER_TENANT, TENANT, token
from smoke import request, wait_until_ready


def exercise(origin, manage):
    if os.getenv("COMPOSE_PROJECT_NAME") in (None, "", "erp4us", "erp4us-preview"):
        raise RuntimeError("Supplier quote tests require an isolated, named project")

    fixture = json.loads(Path("contracts/examples/procurement/supplier-quote-draft-v1.json").read_text())
    policy_fixture = json.loads(
        Path("contracts/examples/procurement/supplier-quote-policy-versioned.json").read_text()
    )
    buyer = token(subject="synthetic-quote-buyer")
    denied = token(subject="synthetic-reader")

    def master(path, body=None, **kwargs):
        return request(path, json.dumps(body).encode() if body is not None else None, **kwargs)

    def article():
        status, _, created = master("/v1/articles:register", {
            "sku": f"PACK-{uuid4().hex[:16].upper()}", "name": "Quote pack fixture",
        })
        assert status == 201
        return created["id"]

    article_id = article()
    rule_path = f"/v1/articles/{article_id}/purchase-pack-rule"
    rule_input = fixture["revise_pack_rule"]
    assert master(rule_path, bearer=buyer)[0] == 404
    assert master(rule_path, bearer=denied)[0] == 403
    assert master(rule_path, rule_input, bearer=buyer)[0] == 403
    for unit in ("EA", "CASE"):
        assert master("/v1/units:register", {"code": unit})[0] in (201, 409)
    status, _, rule = master(rule_path, rule_input)
    assert status == 201
    assert master(rule_path, rule_input)[0] == 409
    assert master(rule_path, {**rule_input, "expected_revision": 1,
                              "stock_per_purchase": {"value": "0.5", "unit": "EA"}})[0] == 422
    assert master(rule_path, {**rule_input, "expected_revision": 1,
                              "purchase_unit": f"Z{uuid4().hex[:10].upper()}"})[0] == 422
    assert master(rule_path)[2] == rule
    for scope in ((TENANT, OTHER_ORGANIZATION), (OTHER_TENANT, EXTERNAL_ORGANIZATION)):
        assert master(rule_path, bearer=buyer, scope=scope)[0] == 404

    status, _, supplier = master("/v1/partners:register", {
        "code": f"QUOTE-{uuid4().hex[:12].upper()}", "name": "Fixture Supplier", "roles": ["supplier"],
    })
    assert status == 201
    status, _, foreign_supplier = master("/v1/partners:register", {
        "code": f"QUOTE-{uuid4().hex[:12].upper()}", "name": "Foreign Supplier", "roles": ["supplier"],
    }, bearer=token(subject="synthetic-foreign-supplier-writer"), scope=(TENANT, OTHER_ORGANIZATION))
    assert status == 201
    command = fixture["save_draft"]
    command["terms"].update(article_id=article_id, supplier_id=supplier["id"])
    command.update(rule_id=rule["rule_id"], rule_revision=rule["revision"])
    draft_id = str(uuid4())
    prefix = "/v1/procurement/supplier-quote-drafts/"
    path = prefix + draft_id
    preview_path = "/v1/procurement/supplier-quote-draft-preview"
    policy_preview = preview_path + "/policy-versioned"

    def call(body=None, *, target=path, bearer=buyer, **kwargs):
        return request(target, json.dumps(body).encode() if body is not None else None,
                       bearer=bearer, origin=origin, timeout=11, **kwargs)

    def reject(expected, change):
        invalid = deepcopy(command)
        change(invalid["terms"])
        target = prefix + str(uuid4())
        assert call(invalid, target=target)[0] == expected
        assert call(target=target)[0] == 404

    assert call()[0] == 404
    assert call(command, bearer=None)[0] == 401
    assert call(command, bearer=denied)[0] == 403
    no_rule = article()
    reject(404, lambda terms: terms.update(article_id=no_rule))
    reject(422, lambda terms: terms.update(supplier_id=foreign_supplier["id"]))
    for value in ("0", "0.5", "999999999999999999"):
        reject(422, lambda terms: terms["quantity"].update(value=value))
    reject(422, lambda terms: terms["unit_price"]["per"].update(unit="KG"))
    reject(422, lambda terms: terms["unit_price"]["per"].update(value="0"))
    reject(422, lambda terms: terms["unit_price"]["per"].update(value="0.5"))
    reject(422, lambda terms: terms["unit_price"].update(
        amount="999999999999999999", per={"value": "1", "unit": "EA"},
    ))
    reject(400, lambda terms: terms.update(quantity=["2", "CASE"]))
    reject(400, lambda terms: terms.update(tenant_id=OTHER_TENANT))
    assert call()[0] == 404

    expected = fixture["saved_draft"]
    expected["draft_id"] = draft_id
    expected["calculation"].update(
        terms=command["terms"], pack_rule=rule,
        supplier={key: supplier[key] for key in ("id", "code", "name")},
    )
    status, headers, preview = call(command["terms"], target=preview_path)
    assert (status, headers["Cache-Control"], preview) == (200, "no-store", expected["calculation"])
    assert call()[0] == 404

    def save_with_retry(_):
        result = call(command)
        return call(command) if result[0] == 503 else result

    with ThreadPoolExecutor(max_workers=2) as pool:
        responses = list(pool.map(save_with_retry, (None, None)))
    assert sorted(response[0] for response in responses) == [200, 201]
    assert all(response[2] == expected for response in responses)
    assert call(command, bearer=token())[0] == 409
    assert call({**command, "terms": {**command["terms"], "quote_reference": "different"}})[0] == 409
    for scope in ((TENANT, OTHER_ORGANIZATION), (OTHER_TENANT, EXTERNAL_ORGANIZATION)):
        assert call(scope=scope)[0] == call(command, scope=scope)[0] == 404

    historical = policy_fixture["historical_half_even_draft"]
    half_up = policy_fixture["half_up_reader_example"]["calculation"]
    for calculation in (historical["calculation"], half_up):
        calculation["terms"].update(article_id=article_id, supplier_id=supplier["id"])
        calculation.update(pack_rule=rule, supplier=expected["calculation"]["supplier"])
    historical["draft_id"] = str(uuid4())
    tie_path = prefix + historical["draft_id"]
    policy_read = tie_path + "/policy-versioned"
    tie_terms = historical["calculation"]["terms"]
    tie_command = {**command, "terms": tie_terms}
    assert call(tie_terms, target=preview_path)[0::2] == (200, historical["calculation"])
    status, headers, preview = call(tie_terms, target=policy_preview)
    assert (status, headers["Cache-Control"], preview) == (200, "no-store", half_up)
    assert call(tie_command, target=policy_read)[0] == 405
    assert call(target=tie_path)[0] == call(target=policy_read)[0] == 404
    assert call({**tie_terms, "rounding": half_up["rounding"]}, target=policy_preview)[0] == 400
    assert call({**tie_command, "rounding": half_up["rounding"]}, target=tie_path)[0] == 400
    for bearer, expected_status in ((None, 401), (denied, 403)):
        assert call(tie_terms, target=policy_preview, bearer=bearer)[0] == expected_status
        assert call(target=policy_read, bearer=bearer)[0] == expected_status

    nonterminating_terms = {
        **tie_terms, "quantity": {"value": "1", "unit": "CASE"},
        "unit_price": {"amount": "0.044999", "currency": "EUR", "per": {"value": "3", "unit": "CASE"}},
    }
    status, _, nonterminating = call(nonterminating_terms, target=policy_preview)
    assert status == 200 and nonterminating["rounding"] == half_up["rounding"]
    assert nonterminating["unrounded_net"] == {"numerator": "44999", "denominator": "3000000", "decimal": None}
    assert nonterminating["rounded_net"] == {"amount": "0.01", "currency": "EUR"}

    assert call(tie_command, target=tie_path)[0::2] == (201, historical)
    status, headers, saved = call(target=policy_read)
    assert (status, headers["Cache-Control"], saved) == (200, "no-store", historical)
    for scope in ((TENANT, OTHER_ORGANIZATION), (OTHER_TENANT, EXTERNAL_ORGANIZATION)):
        assert call(target=policy_read, scope=scope)[0] == 404
        assert call(tie_terms, target=policy_preview, scope=scope)[0] == 404
    assert call({**tie_terms, "supplier_id": foreign_supplier["id"]}, target=policy_preview)[0] == 422

    status, _, next_rule = master(rule_path, {
        **rule_input, "expected_revision": 1, "stock_per_purchase": {"value": "10", "unit": "EA"},
    })
    assert status == 201 and next_rule["rule_id"] == rule["rule_id"] and next_rule["revision"] == 2
    assert call(command)[0::2] == (200, expected)
    assert call(target=policy_read)[0::2] == call(tie_command, target=tie_path)[0::2] == (200, historical)
    status, _, revised = call(tie_terms, target=policy_preview)
    assert status == 200 and revised["pack_rule"] == next_rule
    assert revised["stock_quantity"] == {"value": "20", "unit": "EA"}
    next_path = prefix + str(uuid4())
    assert call(command, target=next_path)[0] == 409
    assert call(target=next_path)[0] == 404
    status, _, new = call({**command, "rule_revision": 2}, target=next_path)
    assert status == 201
    assert new["calculation"]["stock_quantity"] == {"value": "20", "unit": "EA"}
    assert new["calculation"]["rounded_net"] == {"amount": "0.09", "currency": "EUR"}

    status, _, fractional_rule = master(rule_path, {
        **rule_input, "expected_revision": 2, "purchase_scale": 1,
        "stock_per_purchase": {"value": "10", "unit": "EA"},
    })
    assert status == 201 and fractional_rule["revision"] == 3
    fractional_terms = {
        **command["terms"], "quantity": {"value": "0.5", "unit": "CASE"},
        "unit_price": {"amount": "1.2", "currency": "CHF", "per": {"value": "0.5", "unit": "CASE"}},
    }
    status, _, fractional = call({**command, "rule_revision": 3, "terms": fractional_terms},
                                 target=prefix + str(uuid4()))
    assert status == 201
    assert fractional["calculation"]["terms"] == fractional_terms
    assert fractional["calculation"]["stock_quantity"] == {"value": "5", "unit": "EA"}
    assert fractional["calculation"]["rounded_net"] == {"amount": "1.20", "currency": "CHF"}

    manage("restart", "procurement")
    wait_until_ready(origin)
    manage("stop", "master-data")
    try:
        assert call()[0::2] == call(command)[0::2] == (200, expected)
        assert call(target=policy_read)[0::2] == (200, historical)
        assert call(tie_terms, target=policy_preview)[0] == 503
        unavailable = prefix + str(uuid4())
        assert call(command, target=unavailable)[0] == 503
        assert call(target=unavailable)[0] == 404
    finally:
        manage("start", "master-data")
    wait_until_ready()
    assert (rule["tenant_id"], rule["organization_id"]) == (TENANT, ORGANIZATION)
    assert call(target=f"/v1/procurement/proposals/by-plan/{draft_id}", bearer=token())[0] == 404
    print("Supplier quote draft preserved exact terms, scope and replay after a pack revision, restart and outage")
