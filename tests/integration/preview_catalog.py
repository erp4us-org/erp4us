"""Verify the opt-in catalog fixture and scoped HTTP pages on disposable Compose."""
import json
import os
from pathlib import Path
import subprocess
from urllib.parse import urlencode

import manufacturing
from identity_fixture import token
from smoke import FOREIGN_ARTICLE_SCOPES, mongo_eval, request, wait_until_ready


FIXTURE = Path("services/master-data/src/novamotion-articles-v1.json")
EMPTY = {"items": [], "next_after": None}


def catalog(bearer, **query):
    status, headers, page = request(f"/v1/articles?{urlencode(query)}", bearer=bearer)
    assert status == 200 and headers["Cache-Control"] == "no-store"
    return page


def verify_pages(reader, expected):
    unfiltered = catalog(reader)
    assert 0 < len(unfiltered["items"]) <= 25
    skus = [row["sku"] for row in unfiltered["items"]]
    assert skus == sorted(set(skus))
    matching = [row for row in expected if row["sku"].startswith("NM-")]
    position = None
    for offset in range(0, len(matching), 2):
        query = {"sku_prefix": "NM-", "limit": 2}
        if position is not None:
            query["after"] = position
        items = matching[offset:offset + 2]
        position = items[-1]["sku"] if offset + 2 < len(matching) else None
        assert catalog(reader, **query) == {"items": items, "next_after": position}
    assert catalog(reader, sku_prefix="NM-", limit=50) == {"items": matching, "next_after": None}
    assert catalog(reader, sku_prefix="NM-1", name="Base frame assembly") == {
        "items": [expected[1]], "next_after": None,
    }
    assert catalog(reader, sku_prefix="NM-2", name="Base frame assembly") == EMPTY
    assert catalog(reader, name="base frame assembly") == EMPTY
    assert catalog(reader, sku_prefix="NM-", after="NM-Z") == EMPTY


def verify_isolation(reader):
    register = token(subject="synthetic-registration")
    for scope in FOREIGN_ARTICLE_SCOPES:
        assert request("/v1/articles", bearer=reader, scope=scope)[0] == 403
        for sku in ("NM-1000", "NM-0PRIVATE"):
            status, _, _ = request(
                "/v1/articles:register", json.dumps({"sku": sku, "name": "Private record"}).encode(),
                bearer=register, scope=scope,
            )
            assert status == 201
        status, _, page = request("/v1/articles?sku_prefix=NM-", scope=scope)
        assert status == 200 and [row["sku"] for row in page["items"]] == ["NM-0PRIVATE", "NM-1000"]
    assert catalog(reader, name="Private record") == EMPTY
    assert catalog(reader, sku_prefix="NM-", limit=1)["next_after"] == "NM-1000"
    assert request("/v1/articles", bearer=None)[0] == 401
    assert request("/v1/articles", bearer=register)[0] == 403
    assert request("/v1/articles", bearer=reader, scope=None)[0] == 400
    for query in ("limit=0", "limit=51", "limit=1&limit=2", "sku_prefix=nm",
                  "sku_prefix=", "sku_prefix=NM-&after=X", "after=", "name=%20",
                  "name%5B%24regex%5D=.", "name=x&name=y", "tenant_id=other"):
        assert request("/v1/articles?" + query, bearer=reader)[0] == 400


def verify_manufacturing(expected):
    writer = token()
    status, products = manufacturing.request(manufacturing.PRODUCTS, credential=writer)
    assert status == 200
    assert {(p["sku"], p["revision"]) for p in products} == {("NM-1000", "A"), ("NM-2000", "A")}
    names = {row["sku"]: row["name"] for row in expected}
    covered = set()
    for product in products:
        sku = product["sku"]
        assert names[sku] == product["name"]
        covered.add(sku)
        demand = {"sku": sku, "revision": product["revision"], "pieces": "1"}
        status, plan = manufacturing.request(
            manufacturing.PLAN, credential=writer, data=json.dumps(demand).encode(),
        )
        assert status == 200
        parts = plan["tree"][:]
        while parts:
            part = parts.pop()
            covered.add(part["sku"])
            assert names[part["sku"]] == part["name"]
            parts.extend(part["children"])
    assert set(names) - covered == {"SVC-COMMISSION"}


def verify_unavailable(compose, reader, row):
    identifier = json.dumps(row["id"])
    try:
        assert mongo_eval(
            compose, f'print(db.articles.updateOne({{_id: {identifier}}}, '
            '{$set: {revision: "unreadable"}}).modifiedCount)',
        ) == 1
        status, headers, problem = request("/v1/articles?sku_prefix=NM-", bearer=reader)
        assert status == 503 and problem == {"status": 503, "detail": "Persistence unavailable"}
        assert headers.get_content_type() == "application/problem+json"
        assert headers["Cache-Control"] == "no-store"
    finally:
        assert mongo_eval(
            compose, f"print(db.articles.updateOne({{_id: {identifier}}}, "
            f"{{$set: {{revision: {row['revision']}}}}}).matchedCount)",
        ) == 1


def main():
    if compose_bin := os.getenv("COMPOSE_BIN"):
        compose = [compose_bin]
    else:
        compose = ["docker", "compose", "-f", "compose.yaml", "-f", "compose.manufacturing.yaml"]
        if env_file := os.getenv("ERP4US_TEST_ENV_FILE"):
            compose += ["--env-file", env_file]
    wait_until_ready()
    fixture = json.loads(FIXTURE.read_text())
    expected = sorted(
        ({**row, "revision": 1} for row in fixture["articles"]), key=lambda row: row["sku"],
    )
    reader = token(subject="synthetic-reader")
    assert catalog(reader, sku_prefix="NM-") == EMPTY
    seed = [*compose, "--profile", "disposable-catalog", "run", "--rm", "-T", "--no-deps"]
    denied = subprocess.run(
        [*seed, "-e", "ERP4US_DISPOSABLE_CATALOG_SEED=0", "master-data-catalog-seed"],
        capture_output=True, text=True, timeout=60,
    )
    assert denied.returncode != 0 and "requires the disposable Compose profile" in denied.stderr
    assert catalog(reader, sku_prefix="NM-") == EMPTY

    def apply_seed():
        subprocess.run([*seed, "master-data-catalog-seed"], check=True, timeout=60)

    apply_seed()
    # Other application fixtures may already be present in the CI stack.
    seeded = {"items": [row for row in expected if row["sku"].startswith("NM-")], "next_after": None}
    assert catalog(reader, sku_prefix="NM-") == seeded
    assert catalog(reader, sku_prefix="SVC-")["items"] == expected[-1:]
    for row in expected:
        status, _, article = request(f"/v1/articles/{row['id']}", bearer=reader)
        assert status == 200 and all(article[key] == value for key, value in row.items())
        assert article["created_at"] == fixture["created_at"]
        assert article["schema_version"] == 1
    apply_seed()
    assert catalog(reader, sku_prefix="NM-") == seeded
    ids = json.dumps([row["id"] for row in expected])
    assert mongo_eval(
        compose, f"print(db.outbox.countDocuments({{'payload.articleId': {{$in: {ids}}}}}))",
    ) == len(expected)
    verify_pages(reader, expected)
    verify_manufacturing(expected)
    verify_isolation(reader)
    verify_unavailable(compose, reader, expected[0])
    assert catalog(reader, sku_prefix="NM-") == seeded
    print("Catalog seed replay, scoped pagination, owner BOM links and unavailable evidence passed")


if __name__ == "__main__":
    main()
