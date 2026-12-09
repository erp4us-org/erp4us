"""Use the real planned line and saved owner quotes in the issuance rehearsal."""
from concurrent.futures import ThreadPoolExecutor
from copy import deepcopy
from decimal import Decimal
import json
from uuid import uuid4

from identity_fixture import EXTERNAL_ORGANIZATION, OTHER_ORGANIZATION, OTHER_TENANT, TENANT, token
from smoke import request


def prepare(proposal, call, prices):
    line = next(row for row in proposal["lines"] if row["sku"] == "NM-ENDPLATE")
    assert line["pieces"] == "12"
    buyer = token(subject="synthetic-configured-quote-buyer")

    def master(path, body=None):
        return request(path, json.dumps(body).encode() if body is not None else None)

    def article(sku):
        status, _, record = master("/v1/articles:register", {"sku": sku, "name": "Planned quote fixture"})
        if status == 409:
            status, _, record = master(f"/v1/articles:find-by-sku?sku={sku}")
            assert status == 200
        else:
            assert status == 201
        return record["id"]

    status, _, partners = master("/v1/partners?role=supplier")
    assert status == 200
    supplier = next(row["id"] for row in partners["items"] if row["code"] == "SUP-VECTORDRIVE")
    status, _, other_supplier = master("/v1/partners:register", {
        "code": f"QUOTE-{uuid4().hex[:12].upper()}", "name": "Other quote supplier", "roles": ["supplier"],
    })
    assert status == 201

    item = article(line["sku"])
    other_item = article(f"QUOTE-{uuid4().hex[:12].upper()}")

    def configure(article_id):
        path = f"/v1/articles/{article_id}"
        status, _, _ = master(path + "/purchase-pack-rule", {
            "expected_revision": 0, "purchase_unit": "CASE", "purchase_scale": 0,
            "stock_per_purchase": {"value": "6", "unit": "EA"}, "stock_scale": 0,
        })
        assert status == 201
        roles = {
            "expected_revision": 0, "stock": {"unit": "EA", "increment": "1"},
            "purchase": {"increment": "1", "pack_rule_revision": 1},
        }
        assert master(path + "/unit-roles", roles)[0] == 201
        return roles

    roles = configure(item)
    configure(other_item)
    terms = {
        "article_id": item, "supplier_id": supplier, "quote_reference": "PLANNED-QUOTE",
        "quantity": {"value": "2", "unit": "CASE"},
        "unit_price": {"amount": format(Decimal(prices[line["sku"]]).normalize(), "f"),
                       "currency": "EUR", "per": {"value": "1", "unit": "EA"}},
    }

    def save(quote_terms):
        path = f"/v1/procurement/supplier-quote-drafts/{uuid4()}/configured-units"
        status, _, review = call(quote_terms, target=path + "/preview", bearer=buyer)
        assert status == 200
        status, _, saved = call({"terms": quote_terms, "review_token": review["review_token"]},
                                target=path, bearer=buyer)
        assert status == 201 and saved["calculation"] == review["calculation"]
        return saved

    stale = save(terms)
    roles_path = f"/v1/articles/{item}/unit-roles"
    assert master(roles_path, {**roles, "expected_revision": 1})[0] == 201
    return {
        "line": line, "stale": stale, "compatible": save(terms),
        "supplier": save({**terms, "supplier_id": other_supplier["id"]}),
        "article": save({**terms, "article_id": other_item}),
        "quantity": save({**terms, "quantity": {"value": "1", "unit": "CASE"}}),
        "review_only": save({**terms, "unit_price": {
            "amount": "0.875", "currency": "EUR", "per": {"value": "100", "unit": "EA"},
        }}),
    }


def select(base, terms, pending, quotes, call):
    path = base + "/terms/configured-quote"
    buyer = token()
    scoped_buyer = token(subject="synthetic-configured-quote-buyer")
    observer = token(subject="synthetic-procurement-observer")
    line = quotes["line"]

    def command(key, revision):
        return {"command_id": str(uuid4()), "expected_revision": revision,
                "quote_draft_id": quotes[key]["draft_id"],
                "sku": line["sku"], "revision": line["revision"]}

    def submit(body, **kwargs):
        return call(path, body, bearer=kwargs.pop("bearer", buyer), **kwargs)

    revision = terms["revision"]
    fresh = command("compatible", revision)
    assert submit(fresh, bearer=None)[0] == 401
    assert submit(fresh, bearer=observer)[0] == 403
    for scope in ((TENANT, OTHER_ORGANIZATION), (OTHER_TENANT, EXTERNAL_ORGANIZATION)):
        assert submit(fresh, scope=scope, bearer=scoped_buyer)[0] == 404
    for key in ("stale", "supplier", "article", "quantity"):
        assert submit(command(key, revision))[0] == 409, key
    assert submit({**fresh, "revision": "WRONG"})[0] == 409
    assert submit({**fresh, "quote_draft_id": str(uuid4())})[0] == 404
    assert call(base + "/terms")[2] == terms

    review_only = command("review_only", revision)
    status, _, review = submit(review_only)
    assert status == 201 and not review["compatible_with_issuance"]
    assert review["calculation"] == quotes["review_only"]["calculation"]
    assert review["calculation"]["unrounded_net"]["decimal"] == "0.105"
    assert review["calculation"]["rounded_net"] == {"amount": "0.11", "currency": "EUR"}
    assert call(base + "/approval")[0] == 409
    blocked_issue = {**{key: pending[key] for key in ("policy_id", "policy_revision")},
                     "terms_revision": review["terms_revision"], "command_id": str(uuid4())}
    issuer = token(subject="synthetic-purchase-issuer")
    assert call(base + "/purchase-orders", blocked_issue, bearer=issuer)[0] == 409
    assert call(base + "/purchase-orders", bearer=issuer)[0] == 404
    assert submit(fresh)[0] == 409
    agreed = command("compatible", review["terms_revision"])
    with ThreadPoolExecutor(max_workers=2) as pool:
        responses = list(pool.map(submit, [agreed, deepcopy(agreed)]))
    assert sorted(response[0] for response in responses) == [200, 201]
    evidence = responses[0][2]
    assert responses[1][2] == evidence, "Concurrent selection and replay returned different evidence"
    planned = next(row for row in terms["lines"] if (row["sku"], row["revision"]) == (line["sku"], line["revision"]))
    assert evidence["compatible_with_issuance"], (
        f"Expected an issuance-compatible quote for {line['sku']}: "
        f"planned price {planned['unit_price']} EUR per EA, planned total {planned['line_total']} EUR, "
        f"quote total {evidence['calculation']['rounded_net']}"
    )
    assert evidence["calculation"] == quotes["compatible"]["calculation"]
    assert evidence["calculation"]["stock_quantity"] == {"unit": "EA", "value": "12"}
    assert submit(agreed, bearer=scoped_buyer)[0] == 409

    def verify():
        assert submit(agreed)[0::2] == (200, evidence)
        assert submit(review_only)[0::2] == (200, review)
        for selected in (evidence, review):
            target = f"{path}?terms_revision={selected['terms_revision']}"
            assert call(target, bearer=buyer)[0::2] == (200, [selected])
            assert call(target, bearer=observer)[0] == 403
            assert call(target, bearer=scoped_buyer, scope=(TENANT, OTHER_ORGANIZATION))[0] == 404

    verify()
    assert call(base + "/terms")[2] == {**terms, "revision": evidence["terms_revision"]}
    return evidence, verify
