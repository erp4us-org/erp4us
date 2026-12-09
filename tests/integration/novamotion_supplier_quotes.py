"""Seed or verify the disposable NovaMotion v2 supplier catalog and draft quotes."""

import argparse
from decimal import Decimal
import hashlib
import json
import os
from urllib.parse import urlencode
from uuid import UUID, uuid5

from identity_fixture import OTHER_TENANT, company_buyer, company_catalog, company_reader, token
from novamotion_companies import fixture_id
from smoke import base, request, wait_until_ready


PROCUREMENT = f"http://127.0.0.1:{os.getenv('ERP4US_PROCUREMENT_PORT', '8094')}"
DRAFTS = "/v1/procurement/supplier-quote-drafts"
CATALOG = "/v1/supplier-catalog"
# Per-piece sample prices by company and Article family, in local currency.
UNIT_PRICES = {
    "NM2-AUT": ("248.50", "610.00", "116.75", "480.00"),
    "NM2-TIM": ("6.80", "12.40", "53.20", "195.00"),
    "NM2-TRD": ("11.80", "46.50", "2.90", "28.00"),
    "NM2-USA": ("4.65", "77.25", "38.70", "0.95"),
    "NM2-CHN": ("760.00", "184.50", "315.00", "147.25"),
}


def call(path, bearer, scope, expected, *, body=None, origin=base):
    data = json.dumps(body).encode() if body is not None else None
    status, _, reply = request(path, data, bearer=bearer, scope=scope, origin=origin, timeout=11)
    assert status in expected, (path, scope, expected, status)
    return status, reply


def sample(company, ordinal):
    prefix = company["prefix"]
    variant = f"{ordinal:05}"
    reference = f"{prefix}-Q-{variant}"
    draft_id = str(uuid5(UUID(company["organization"]), reference))
    supplier_id = fixture_id(company, 3, 2) if ordinal == 1 else fixture_id(company, 5, ordinal)
    article_id = fixture_id(company, 1, ordinal)
    binding = {"supplierId": supplier_id, "value": f"{prefix}-SF-{variant}", "articleId": article_id}
    amount = UNIT_PRICES[prefix][(ordinal - 1) % len(company["families"])]
    terms = {
        "article_id": article_id,
        "supplier_id": supplier_id,
        "quote_reference": reference,
        "quantity": {"value": str(8 + 4 * (ordinal % 5)), "unit": "EA"},
        "unit_price": {"amount": amount, "currency": company["market"]["currency"],
                       "per": {"value": "1", "unit": "EA"}},
    }
    return f"{DRAFTS}/{draft_id}/configured-units", binding, terms


def mapping_path(binding):
    reference = {key: binding[key] for key in ("supplierId", "value")}
    return f"{CATALOG}?{urlencode(reference)}"


def prepare_company(profile, company, args):
    scope = (profile["tenant"], company["organization"])
    buyer = token(subject=company_buyer(company))
    reader = token(subject=company_reader(company))
    samples = [sample(company, ordinal) for ordinal in range(1, args.per_company + 1)]
    if args.seed:
        call(CATALOG + ":import", buyer, scope, (204,), body={
            "bindings": [binding for _, binding, _ in samples],
        })

    receipts = []
    for path, binding, terms in samples:
        if args.empty:
            call(mapping_path(binding), buyer, scope, (404,))
            call(path, buyer, scope, (404,), origin=PROCUREMENT)
            continue
        _, mapping = call(mapping_path(binding), buyer, scope, (200,))
        assert mapping == {"articleId": terms["article_id"]}
        _, supplier = call(f"/v1/partners/{terms['supplier_id']}", reader, scope, (200,))
        assert (supplier["tenant_id"], supplier["organization_id"]) == scope
        assert supplier["roles"] == ["supplier"]
        if "profile" in supplier:
            assert supplier["profile"]["currency"] == terms["unit_price"]["currency"]
        article_path = f"/v1/articles/{terms['article_id']}"
        _, article = call(article_path, reader, scope, (200,))
        assert (article["tenant_id"], article["organization_id"]) == scope
        _, roles = call(article_path + "/unit-roles", reader, scope, (200,))
        status, saved = call(path, buyer, scope, (200, 404) if args.seed else (200,), origin=PROCUREMENT)
        if status == 404:
            _, reviewed = call(path + "/preview", buyer, scope, (200,), body=terms, origin=PROCUREMENT)
            command = {"terms": terms, "review_token": reviewed["review_token"]}
            _, saved = call(path, buyer, scope, (200, 201), body=command, origin=PROCUREMENT)
            assert saved["calculation"] == reviewed["calculation"]
            assert call(path, buyer, scope, (200,), origin=PROCUREMENT)[1] == saved

        assert saved["draft_id"] == path.split("/")[-2] and saved["status"] == "draft"
        calculation = saved["calculation"]
        assert calculation["terms"] == terms
        assert calculation["supplier"] == {key: supplier[key] for key in ("id", "code", "name")}
        assert calculation["unit_roles"] == {key: value for key, value in roles.items() if key != "sales"}
        assert calculation["stock_quantity"] == terms["quantity"]
        expected_net = Decimal(terms["unit_price"]["amount"]) * Decimal(terms["quantity"]["value"])
        assert calculation["rounded_net"] == {"amount": f"{expected_net:.2f}",
                                              "currency": terms["unit_price"]["currency"]}
        receipts.append([binding, saved])
    return receipts


def verify_denials(profile, company, neighbor, service):
    scope = (profile["tenant"], company["organization"])
    foreign = (profile["tenant"], neighbor["organization"])
    buyer = token(subject=company_buyer(company))
    neighbor_buyer = token(subject=company_buyer(neighbor))
    reader = token(subject=company_reader(company))
    path, binding, terms = sample(company, 1)
    mapping = mapping_path(binding)
    call(path, reader, scope, (403,), origin=PROCUREMENT)
    call(path + "/preview", reader, scope, (403,), body=terms, origin=PROCUREMENT)
    call(path, reader, scope, (403,), body={"terms": terms, "review_token": "0" * 64}, origin=PROCUREMENT)
    call(CATALOG + ":import", reader, scope, (403,), body={"bindings": [binding]})
    for rejected_scope in (foreign, (OTHER_TENANT, scope[1]), (scope[0], service["organization"])):
        call(path, buyer, rejected_scope, (403,), origin=PROCUREMENT)
        call(mapping, buyer, rejected_scope, (403,))
    call(path, neighbor_buyer, foreign, (404,), origin=PROCUREMENT)
    call(mapping, neighbor_buyer, foreign, (404,))
    for wrong_supplier in (fixture_id(neighbor, 3, 2), fixture_id(company, 3, 1)):
        call(path + "/preview", buyer, scope, (422,),
             body={**terms, "supplier_id": wrong_supplier}, origin=PROCUREMENT)
        call(CATALOG + ":import", buyer, scope, (404,),
             body={"bindings": [{**binding, "supplierId": wrong_supplier}]})
    foreign_article = fixture_id(neighbor, 1, 1)
    call(path + "/preview", buyer, scope, (404,),
         body={**terms, "article_id": foreign_article}, origin=PROCUREMENT)
    call(CATALOG + ":import", buyer, scope, (404,),
         body={"bindings": [{**binding, "articleId": foreign_article}]})


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument("--seed", action="store_true", help="create missing mappings and drafts")
    mode.add_argument("--empty", action="store_true", help="check the sample keys are absent")
    parser.add_argument("--per-company", type=int, default=4, choices=range(1, 21), metavar="1..20")
    args = parser.parse_args()
    if not __debug__:
        parser.error("verification requires Python assertions")
    if args.seed and os.getenv("COMPOSE_PROJECT_NAME") in (None, "", "erp4us", "erp4us-preview"):
        parser.error("--seed requires an isolated, named Compose project")
    profile = company_catalog()
    goods = [company for company in profile["companies"] if company["catalog"] == "goods"]
    service, = (company for company in profile["companies"] if company["catalog"] == "service")
    wait_until_ready()
    wait_until_ready(PROCUREMENT)
    report = []
    for index, company in enumerate(goods):
        receipts = prepare_company(profile, company, args)
        if not args.empty:
            verify_denials(profile, company, goods[(index + 1) % len(goods)], service)
            report.append({"organization": company["organization"], "quote_drafts": len(receipts),
                           "supplier_mappings": len(receipts),
                           "digest": hashlib.sha256(json.dumps(receipts, sort_keys=True).encode()).hexdigest()})
    if not args.empty:
        total = sum(row["quote_drafts"] for row in report)
        print(json.dumps({"quote_drafts": total, "supplier_mappings": total, "companies": report},
                         sort_keys=True))


if __name__ == "__main__":
    main()
