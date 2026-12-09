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
    for _ in range(250):
        query = {"limit": limit, **filters}
        if after is not None:
            query["after"] = after
        page = get(f"{path}?{urlencode(query)}", bearer, scope)
        items = page["items"]
        keys = [item[key] for item in items]
        assert keys == sorted(set(keys)) and len(items) <= limit
        assert after is None or all(key > after for key in keys)
        yield from items
        after = page["next_after"]
        if after is None:
            return
        assert len(items) == limit and after == keys[-1]
    raise AssertionError(f"Too many pages for {path}")


def snapshot(profile, company, bearer, scope, count):
    # Unfiltered lists catch leakage even when company prefixes differ.
    prefix = company["prefix"]
    limit = 7 if count <= 20 else 50
    articles = list(pages("/v1/articles", bearer, scope, "sku", limit=limit))
    assert len(articles) == count
    assert [row["sku"] for row in articles] == [
        f"{prefix}-{ordinal:05}" for ordinal in range(1, count + 1)
    ]
    families = company["families"]
    for index, row in enumerate(articles):
        assert row["name"] == f"{families[index % len(families)]} — Series {index // len(families) + 1:03}"
        assert row["revision"] == 1
    first = articles[0]
    article_path = f"/v1/articles/{first['id']}"
    detail = get(article_path, bearer, scope)
    assert all(detail[key] == value for key, value in first.items())
    assert detail["created_at"] == profile["created_at"]
    assert detail["created_by"] == profile["actor"]
    assert (detail["tenant_id"], detail["organization_id"]) == scope

    partners = list(pages("/v1/partners", bearer, scope, "code", limit=1))
    assert len(partners) == 2
    for role, partner in zip(("customer", "supplier"), partners, strict=True):
        assert partner["roles"] == [role]
        assert partner["name"] == company[role]
        assert partner["code"] == f"{prefix}-{role.upper()}"
        assert partner["revision"] == 1
        assert (partner["tenant_id"], partner["organization_id"]) == scope
        assert list(pages("/v1/partners", bearer, scope, "code", role=role)) == [partner]
        assert get(f"/v1/partners/{partner['id']}", bearer, scope) == partner

    # Units expose a scoped get-by-ID, without a list endpoint.
    unit_id = UUID(f"7d57b066-f12b-8200-9000-{company['slot']:02x}0200000001")
    unit = get(f"/v1/units/{unit_id}", bearer, scope)
    assert unit["id"] == str(unit_id) and unit["code"] == company["unit"]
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
    return report, paths, [row["id"] for row in entities]


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--articles", type=int, default=120, choices=range(6, 10_001),
                        metavar="6..10000")
    parser.add_argument("--empty", action="store_true", help="verify unseeded company scopes")
    args = parser.parse_args()
    profile = company_catalog()
    companies = profile["companies"]
    base, extra = divmod(args.articles, len(companies))
    readers = [(token(subject=company_reader(company)),
                (profile["tenant"], company["organization"])) for company in companies]
    wait_until_ready()
    report, paths, ids = [], [], []
    for index, (company, (bearer, scope)) in enumerate(zip(companies, readers, strict=True)):
        if args.empty:
            for path in ("/v1/articles", "/v1/partners"):
                assert get(path, bearer, scope) == {"items": [], "next_after": None}
            continue
        company_report, detail_paths, entity_ids = snapshot(
            profile, company, bearer, scope, base + (index < extra),
        )
        report.append(company_report)
        paths.append(detail_paths)
        ids.extend(entity_ids)
    if args.empty:
        return
    assert len(set(ids)) == args.articles + 3 * len(companies)
    for index, (bearer, own_scope) in enumerate(readers):
        neighbor = (index + 1) % len(readers)
        foreign_scope = readers[neighbor][1]
        for path in ("/v1/articles", "/v1/partners", *paths[neighbor]):
            get(path, bearer, foreign_scope, expected=403)
        for path in paths[neighbor]:
            get(path, bearer, own_scope, expected=404)
        get("/v1/articles", bearer, (OTHER_TENANT, own_scope[1]), expected=403)
    print(json.dumps({"profile": "novamotion-v2", "articles": args.articles,
                      "companies": report}, sort_keys=True))


if __name__ == "__main__":
    main()
