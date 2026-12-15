"""Seed two tenants with the synthetic master data tool and check counts, isolation and reruns."""
import json
import os
from pathlib import Path
import subprocess
import sys
import time
from urllib.parse import urlencode

from identity_fixture import ORGANIZATION, OTHER_TENANT, SEED_PRINCIPALS, TENANT, token
from smoke import base, request, wait_until_ready

TOOL = Path(__file__).resolve().parents[2] / "tools/seed/seed_master_data.py"
sys.path.insert(0, str(TOOL.parent))
import seed_master_data  # noqa: E402

A = {"profile": "machine-builder", "subject": "synthetic-seed-machine-builder", "scope": (TENANT, ORGANIZATION)}
B = {"profile": "small-shop", "subject": "synthetic-seed-small-shop", "scope": (OTHER_TENANT, ORGANIZATION)}
for company in (A, B):
    assert SEED_PRINCIPALS[company["subject"]][1:] == company["scope"]
    company["data"] = seed_master_data.generate(company["profile"])


def bearer(company):
    """A cached token per company, renewed well before the fixture's five-minute expiry."""
    if time.monotonic() - company.get("minted", -1e9) > 120:
        company["token"], company["minted"] = token(subject=company["subject"]), time.monotonic()
    return company["token"]


def call(company, path, command=None, **options):
    options.setdefault("bearer", bearer(company))
    options.setdefault("scope", company["scope"])
    return request(path, json.dumps(command).encode() if command is not None else None, **options)


def run_seed(company):
    tenant, organization = company["scope"]
    result = subprocess.run(
        [sys.executable, str(TOOL), "--base-url", base, "--tenant", tenant, "--organization", organization,
         "--profile", company["profile"], "--json"],
        env={**os.environ, "ERP4US_SEED_TOKEN": token(subject=company["subject"])},
        capture_output=True, text=True, timeout=600, check=False,
    )
    assert result.returncode == 0, result.stderr
    assert "ERP4US_SEED_TOKEN" not in result.stdout and "Bearer" not in result.stdout + result.stderr
    return json.loads(result.stdout)


def pages(company, path, **query):
    items, after = [], None
    while True:
        status, _, page = call(company, f"{path}?{urlencode({**query, 'limit': 50, **({'after': after} if after else {})})}")
        assert status == 200, (status, page)
        items += page["items"]
        if not (after := page["next_after"]):
            return items


def state(company):
    """Seeded partners by code and seeded Articles by SKU, as the API returns them."""
    codes = {partner["code"] for partner in company["data"]["partners"]}
    partners = [partner for partner in pages(company, "/v1/partners") if partner["code"] in codes]
    skus = [item["sku"] for prefix in seed_master_data.SKU_PREFIX.values()
            for item in pages(company, "/v1/articles", sku_prefix=f"{prefix}-")]
    assert len(partners) == len({p["code"] for p in partners}) and len(skus) == len(set(skus)), "duplicates"
    articles = {}
    for sku in skus:
        status, _, article = call(company, f"/v1/articles:find-by-sku?sku={sku}")
        assert status == 200, (sku, status, article)
        articles[sku] = article
    return {partner["code"]: partner for partner in partners}, articles


def check_counts(company, partners, articles):
    expected = seed_master_data.counts(company["data"])
    roles = [role for partner in partners.values() for role in partner["roles"]]
    kinds = [article["commercial"]["kind"] for article in articles.values()]
    assert set(articles) == {article["sku"] for article in company["data"]["articles"]}
    assert len(partners) == expected["partners"]
    assert roles.count("customer") == expected["customers"] and roles.count("supplier") == expected["suppliers"]
    assert {kind: kinds.count(kind) for kind in seed_master_data.SKU_PREFIX} == \
        {kind: expected[kind] for kind in seed_master_data.SKU_PREFIX}, kinds
    tenant, organization = company["scope"]
    for item in company["data"]["partners"]:
        partner = partners[item["code"]]
        assert (partner["tenant_id"], partner["organization_id"]) == (tenant, organization)
        assert (partner["name"], partner["roles"], partner["profile"]) == (item["name"], item["roles"], item["profile"])
    for item in company["data"]["articles"]:
        article, commercial = articles[item["sku"]], articles[item["sku"]]["commercial"]
        assert (article["tenant_id"], article["organization_id"]) == (tenant, organization)
        assert article["name"] == item["name"]
        assert {key: commercial[key] for key in ("kind", "sales_price", "purchase_price")} == \
            {key: item[key] for key in ("kind", "sales_price", "purchase_price")}
        if "preferred_supplier" in item:
            supplier = item["preferred_supplier"]
            assert commercial["preferred_supplier"] == {
                "partner_id": partners[supplier["supplier"]]["id"], "lead_time_days": supplier["lead_time_days"]}
        else:
            assert "preferred_supplier" not in commercial


def check_isolation(a_partners, a_articles, b_partners, b_articles):
    # B's token has no grant in A's scope; in its own scope A's records do not exist.
    some_article, some_partner = next(iter(a_articles.values())), next(iter(a_partners.values()))
    assert call(B, f"/v1/articles/{some_article['id']}", scope=A["scope"])[0] == 403
    assert call(B, "/v1/partners", scope=A["scope"])[0] == 403
    for article in a_articles.values():
        assert call(B, f"/v1/articles/{article['id']}")[0] == 404
    for partner in a_partners.values():
        assert call(B, f"/v1/partners/{partner['id']}")[0] == 404
    status, _, problem = call(B, f"/v1/articles/{some_article['id']}/set-commercial",
                              {"expected_revision": some_article["revision"], "kind": "machine"})
    assert status == 404, (status, problem)
    assert not {a["id"] for a in a_articles.values()} & {b["id"] for b in b_articles.values()}
    assert not {p["id"] for p in a_partners.values()} & {p["id"] for p in b_partners.values()}

    # The same SKUs and partner codes exist in both tenants, each with its own record and prices.
    shared_skus = set(a_articles) & set(b_articles)
    shared_codes = set(a_partners) & set(b_partners)
    assert len(shared_skus) >= 20 and len(shared_codes) >= 5, (shared_skus, shared_codes)
    for sku in sorted(shared_skus):
        own_a = call(A, f"/v1/articles:find-by-sku?sku={sku}")[2]
        own_b = call(B, f"/v1/articles:find-by-sku?sku={sku}")[2]
        assert own_a == a_articles[sku] and own_b == b_articles[sku]
        assert own_a["id"] != own_b["id"] and own_a["tenant_id"] == TENANT and own_b["tenant_id"] == OTHER_TENANT
        if "preferred_supplier" in own_b["commercial"]:
            supplier = own_b["commercial"]["preferred_supplier"]["partner_id"]
            assert supplier in {partner["id"] for partner in b_partners.values()}
    assert any(a_articles[sku]["commercial"]["sales_price"] != b_articles[sku]["commercial"]["sales_price"]
               for sku in shared_skus)
    for code in shared_codes:
        assert a_partners[code]["id"] != b_partners[code]["id"]
        assert a_partners[code]["name"] != b_partners[code]["name"]


def main():
    wait_until_ready()
    for company in (A, B):
        summary = run_seed(company)
        assert {key: summary[key] for key in seed_master_data.counts(company["data"])} == \
            seed_master_data.counts(company["data"]), summary
    a_partners, a_articles = state(A)
    b_partners, b_articles = state(B)
    check_counts(A, a_partners, a_articles)
    check_counts(B, b_partners, b_articles)
    print(f"Seeded {len(a_partners)} partners and {len(a_articles)} Articles into tenant A, "
          f"{len(b_partners)} partners and {len(b_articles)} Articles into tenant B")
    check_isolation(a_partners, a_articles, b_partners, b_articles)
    for company in (A, B):
        profile = call(company, "/v1/company-profile")[2]
        assert profile["legal_name"] == company["data"]["company"]["legal_name"], profile
    print("Seeded tenants are isolated; shared SKUs and codes resolve to each tenant's own records")

    # A rerun finds everything and changes nothing.
    for company, before in ((A, (a_partners, a_articles)), (B, (b_partners, b_articles))):
        summary = run_seed(company)
        assert (summary["units_created"], summary["partners_created"], summary["roles_added"],
                summary["articles_created"], summary["commercial_set"],
                summary["company_profile_created"]) == (0, 0, 0, 0, 0, 0), summary
        assert state(company) == before
    print("Master Data seed rerun created no duplicates and changed nothing")


if __name__ == "__main__":
    main()
