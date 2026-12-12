"""Verify and report live v2 catalog identities and counts on a disposable owner."""

import argparse
import hashlib
import json
from urllib.parse import urlencode
from uuid import UUID

from identity_fixture import OTHER_TENANT, company_catalog, company_reader, token
from smoke import request, wait_until_ready


def get(path, bearer, scope, expected=200):
    status, _, body = request(path, bearer=bearer, scope=scope)
    assert status == expected, (path, scope, expected, status)
    return body


def pages(path, bearer, scope, key, *, limit=7, **filters):
    """Bound the walk and verify ordered, advancing cursors."""
    after = None
    by_name = filters.get("sort") == "name"
    for _ in range(250):
        query = {"limit": limit, **filters}
        if after is not None:
            query["after"] = after[-1]
            if by_name:
                query["after_name"] = after[0]
        page = get(f"{path}?{urlencode(query)}", bearer, scope)
        items = page["items"]
        keys = [(item["name"], item[key]) if by_name else (item[key],) for item in items]
        assert keys == sorted(set(keys)) and len(items) <= limit
        assert after is None or all(position > after for position in keys)
        yield from items
        if page["next_after"] is None:
            return
        after = keys[-1]
        assert len(items) == limit and page["next_after"] == after[-1]
    raise AssertionError(f"Too many pages for {path}")


def fixture_id(company, kind, ordinal):
    return str(UUID(f"7d57b066-f12b-8200-9000-{company['slot']:02x}{kind:02x}{ordinal:08x}"))


def company_count(total, companies, index):
    base, extra = divmod(total, len(companies))
    return base + (index < extra)


def search_partners(query, role, bearer, scope, *, limit=10, expected=200):
    status, _, body = request("/v1/partners:search", json.dumps({
        "query": query, "role": role, "limit": limit,
    }).encode(), bearer=bearer, scope=scope)
    assert status == expected, (role, query, expected, status)
    return body


def verify_partner_search(rows, prefix, role, bearer, scope):
    def summary(row):
        return {key: row[key] for key in ("id", "code", "name", "roles")}

    last = rows[-1]
    query = last["code"][:-1].lower()
    expected = [summary(row) for row in rows if row["code"].startswith(query.upper())]
    assert len(rows) > 25 and last["id"] in [row["id"] for row in expected]
    assert search_partners(query, role, bearer, scope) == {
        "matches": expected, "truncated": False,
    }
    assert search_partners(last["code"].lower(), role, bearer, scope, limit=1) == {
        "matches": [summary(last)], "truncated": False,
    }
    assert search_partners(last["name"].upper(), role, bearer, scope, limit=1)["matches"] == [summary(last)]
    other_role = "supplier" if role == "customer" else "customer"
    assert search_partners(last["code"], other_role, bearer, scope) == {
        "matches": [], "truncated": False,
    }
    bounded = {"matches": [summary(row) for row in rows[:3]], "truncated": True}
    for _ in range(2):
        assert search_partners(prefix.lower(), role, bearer, scope, limit=3) == bounded


def verify_partners(profile, company, bearer, scope, customers, suppliers):
    path = "/v1/partners"
    partners = list(pages(path, bearer, scope, "code"))
    assert len(partners) == customers + suppliers
    expected = []
    for role, count, anchor, kind in (("customer", customers, 1, 4), ("supplier", suppliers, 2, 5)):
        rows = list(pages(path, bearer, scope, "code", role=role))
        assert len(rows) == count
        prefix = f"{company['prefix']}-{role.upper()}"
        market = company["market"]
        for ordinal, partner in enumerate(rows, start=1):
            assert partner["roles"] == [role] and partner["revision"] == 1
            assert partner["created_by"] == profile["actor"]
            assert (partner["tenant_id"], partner["organization_id"]) == scope
            if ordinal == 1:
                assert (partner["id"], partner["code"], partner["name"]) == (
                    fixture_id(company, 3, anchor), prefix, company[role],
                )
            else:
                assert (partner["id"], partner["code"]) == (
                    fixture_id(company, kind, ordinal), f"{prefix}-{ordinal:03}",
                )
                assert partner["name"].endswith(f" {company[role + '_trade']} {market['company_suffix']}")
                terms = partner["profile"]
                assert terms["currency"] == market["currency"] and terms["language"] == market["language"]
                assert terms["address"]["country"] == terms["delivery_address"]["country"] == market["country"]
                assert partner["addresses"] == {"billing": terms["address"], "delivery": terms["delivery_address"]}
        for row in (rows[0], rows[-1]):
            assert get(f"{path}/{row['id']}", bearer, scope) == row
        if count > 25:
            verify_partner_search(rows, prefix, role, bearer, scope)
        expected.extend(rows)
    assert partners == expected
    status, _, _ = request(path + ":register", json.dumps({
        "code": f"{company['prefix']}-DENIED", "name": "Denied synthetic partner", "roles": ["customer"],
    }).encode(), bearer=bearer, scope=scope)
    assert status == 403
    return partners


def snapshot(profile, company, bearer, scope, count, customers, suppliers):
    # Unfiltered lists catch leakage even when company prefixes differ.
    prefix = company["prefix"]
    limit = 7 if count <= 20 else 50
    articles = list(pages("/v1/articles", bearer, scope, "sku", limit=limit))
    assert len(articles) == count
    assert list(pages("/v1/articles", bearer, scope, "sku", sort="name", limit=limit)) == sorted(
        articles, key=lambda row: (row["name"], row["sku"]),
    )
    assert [row["sku"] for row in articles] == [
        f"{prefix}-{ordinal:05}" for ordinal in range(1, count + 1)
    ]
    families = company["families"]
    for index, row in enumerate(articles):
        assert row["name"] == f"{families[index % len(families)]} — Series {index // len(families) + 1:03}"
        assert row["revision"] == 1
    last_series = (count - 1) // len(families) + 1
    expected_matches = articles[(last_series - 1) * len(families):]
    status, _, search = request("/v1/articles:search", json.dumps({
        "query": f"sErIeS {last_series:03}", "limit": 10,
    }).encode(), bearer=bearer, scope=scope)
    assert status == 200 and search["matches"] == expected_matches, (company["prefix"], status, search)
    first = articles[0]
    article_path = f"/v1/articles/{first['id']}"
    detail = get(article_path, bearer, scope)
    assert all(detail[key] == value for key, value in first.items())
    assert detail["created_at"] == profile["created_at"]
    assert detail["created_by"] == profile["actor"]
    assert (detail["tenant_id"], detail["organization_id"]) == scope

    partners = verify_partners(profile, company, bearer, scope, customers, suppliers)

    # Units expose a scoped get-by-ID, without a list endpoint.
    unit_id = fixture_id(company, 2, 1)
    unit = get(f"/v1/units/{unit_id}", bearer, scope)
    assert unit["id"] == unit_id and unit["code"] == company["unit"]
    assert (unit["tenant_id"], unit["organization_id"]) == scope
    roles_path = f"{article_path}/unit-roles"
    if company["catalog"] == "service":
        assert unit["code"] == "H"
        get(roles_path, bearer, scope, expected=404)
        roles = None
    else:
        roles = get(roles_path, bearer, scope)
        assert roles["article_id"] == first["id"] and roles["revision"] == 1
        assert (roles["tenant_id"], roles["organization_id"]) == scope
        assert roles["stock"] == {"unit": unit["code"], "increment": "1"}
        inherited = {**roles["stock"], "stock_per_unit": "1"}
        assert roles["sales"] == roles["purchase"] == inherited

    entities = articles + partners + [unit]
    report = {
        "company": company["name"],
        "organization": scope[1],
        "articles": len(articles),
        "customers": sum("customer" in row["roles"] for row in partners),
        "suppliers": sum("supplier" in row["roles"] for row in partners),
        "unit": unit["code"],
        "sample_sku": first["sku"],
        "catalog_digest": hashlib.sha256(json.dumps([entities, roles], sort_keys=True).encode()).hexdigest(),
    }
    paths = (article_path, roles_path, f"/v1/partners/{partners[0]['id']}", f"/v1/units/{unit_id}")
    return report, paths, partners, [row["id"] for row in entities]


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--articles", type=int, default=120, choices=range(6, 10_001),
                        metavar="6..10000")
    parser.add_argument("--customers", type=int, default=24, choices=range(6, 501), metavar="6..500")
    parser.add_argument("--suppliers", type=int, default=24, choices=range(6, 251), metavar="6..250")
    parser.add_argument("--empty", action="store_true", help="verify unseeded company scopes")
    args = parser.parse_args()
    profile = company_catalog()
    companies = profile["companies"]
    readers = [(token(subject=company_reader(company)),
                (profile["tenant"], company["organization"])) for company in companies]
    wait_until_ready()
    report, paths, ids, names = [], [], [], set()
    for index, (company, (bearer, scope)) in enumerate(zip(companies, readers, strict=True)):
        if args.empty:
            for path in ("/v1/articles", "/v1/partners"):
                assert get(path, bearer, scope) == {"items": [], "next_after": None}
            continue
        company_report, detail_paths, partners, entity_ids = snapshot(
            profile, company, bearer, scope, company_count(args.articles, companies, index),
            company_count(args.customers, companies, index), company_count(args.suppliers, companies, index),
        )
        report.append(company_report)
        paths.append(detail_paths)
        ids.extend(entity_ids)
        names.update(row["name"] for row in partners)
    if args.empty:
        return
    assert len(set(ids)) == args.articles + args.customers + args.suppliers + len(companies)
    assert len(names) == args.customers + args.suppliers
    for index, (bearer, own_scope) in enumerate(readers):
        neighbor = (index + 1) % len(readers)
        foreign_scope = readers[neighbor][1]
        for path in ("/v1/articles", "/v1/partners", *paths[neighbor]):
            get(path, bearer, foreign_scope, expected=403)
        for path in paths[neighbor]:
            get(path, bearer, own_scope, expected=404)
        get("/v1/articles", bearer, (OTHER_TENANT, own_scope[1]), expected=403)
        if args.customers > 150 and args.suppliers > 150:
            foreign_code = f"{companies[neighbor]['prefix']}-CUSTOMER"
            assert search_partners(foreign_code, "customer", bearer, own_scope) == {
                "matches": [], "truncated": False,
            }
            search_partners(foreign_code, "customer", bearer, foreign_scope, expected=403)
            search_partners(foreign_code, "customer", bearer, (OTHER_TENANT, own_scope[1]), expected=403)
    print(json.dumps({"profile": "novamotion-v2", "articles": args.articles,
                      "customers": args.customers, "suppliers": args.suppliers,
                      "companies": report}, sort_keys=True))


if __name__ == "__main__":
    main()
