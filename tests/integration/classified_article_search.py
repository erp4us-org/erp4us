"""Exercise the combined catalog through the scoped Master Data HTTP owner."""

import json
from urllib.parse import urlencode
from uuid import uuid4

from article_classification import ATTRIBUTES, CATALOG_READER, CLASSES
from identity_fixture import EXTERNAL_ORGANIZATION, ORGANIZATION, OTHER_ORGANIZATION, OTHER_TENANT, TENANT, token


def exercise(request):
    reader = token(subject=CATALOG_READER)
    steward = token(subject="synthetic-classification-steward")
    assigner = token(subject="synthetic-classification-assigner")
    class_id, thread, material, mass = (str(uuid4()) for _ in range(4))
    marker = uuid4().hex[:8].upper()
    class_path = f"{CLASSES}/{class_id}/revisions/1"
    search_path = f"{class_path}/articles:search"
    scope = (TENANT, ORGANIZATION)

    def write(path, body, bearer, method="PUT"):
        status, _, result = request(path, json.dumps(body).encode(), bearer=bearer, method=method)
        assert status == 201, (path, status, result)
        return result

    assert request("/v1/units:register", b'{"code":"G"}', bearer=steward)[0] in (201, 409)
    for key, name, constraint in (
        (thread, "Thread", {"type": "text"}),
        (material, "Material", {"type": "enum", "allowed_values": ["Stainless steel", "Brass"]}),
        (mass, "Nominal mass", {"type": "decimal", "unit": "G"}),
    ):
        write(f"{ATTRIBUTES}/{key}", {"name": name, "constraint": constraint}, steward)
    write(class_path, {"name": "Catalog search fasteners", "attributes": [
        {"attribute_id": key, "required": key != mass} for key in (thread, material, mass)
    ]}, steward)

    def article(suffix, name, *, size="M8", alloy="Stainless steel", grams="9.999999"):
        created = write("/v1/articles:register", {"sku": f"FACET-{marker}-{suffix}", "name": name},
                        token(), "POST")
        values = [
            {"attribute_id": thread, "nominal": {"type": "text", "value": size}},
            {"attribute_id": material, "nominal": {"type": "enum", "value": alloy}},
        ]
        if grams is not None:
            values.append({"attribute_id": mass, "nominal": {"type": "decimal", "value": grams, "unit": "G"}})
        write(f"/v1/articles/{created['id']}/classification/revisions/1",
              {"class_id": class_id, "class_revision": 1, "values": values}, assigner)
        return {**{key: created[key] for key in ("id", "sku", "name", "revision")}, "assignment_revision": 1}

    zeta = article("A", "Zeta stainless bolt")
    alpha = article("B", "Alpha stainless bolt", grams="10")
    twin = article("C", alpha["name"])
    article("M10", alpha["name"], size="M10")
    brass_decoy = article("BRASS", alpha["name"], alloy="Brass")
    article("HIGH", alpha["name"], grams="10.000001")
    article("UNKNOWN", alpha["name"], grams=None)
    non_text = article("NUT", "Stainless nut")
    criteria = [
        {"attribute_id": thread, "type": "text", "value": "M8"},
        {"attribute_id": material, "type": "enum", "value": "Stainless steel"},
        {"attribute_id": mass, "type": "decimal_interval", "min": "9.999999", "max": "10", "unit": "G"},
    ]
    mixed = {"query": "bol", "criteria": criteria}

    def search(body, *, expected=200, bearer=reader, target=search_path, selected_scope=scope):
        status, headers, result = request(target, json.dumps(body).encode(), bearer=bearer, scope=selected_scope)
        assert status == expected, (status, result, body)
        assert headers["Cache-Control"] == "no-store"
        if status != 200:
            assert result["status"] == expected
        return result

    def assert_pages(body, expected, *, truncated=False, limit=1):
        after = None
        for start in range(0, len(expected), limit):
            batch = expected[start:start + limit]
            cursor = ({key: batch[-1][key] for key in ("sku", "name")}
                      if start + limit < len(expected) else None)
            result = search({**body, "limit": limit, "after": after})
            assert result == {
                "items": batch, "next_after": cursor, "truncated": truncated,
            }, (body, start, [row["sku"] for row in result["items"]],
                [row["sku"] for row in batch], result["next_after"], result["truncated"])
            after = cursor

    assert_pages(mixed, [zeta, alpha, twin])
    assert_pages({**mixed, "sort": "sku"}, [zeta, alpha, twin])
    assert_pages({**mixed, "sort": "name"}, [alpha, twin, zeta])
    assert_pages({**mixed, "query": "ALPHA stainless bol"}, [alpha, twin])
    assert search({**mixed, "query": "hydraulic pump"}) == {"items": [], "next_after": None, "truncated": False}
    for change in ({"unit": "KG"}, {"attribute_id": thread}, {"max": "9.999998"}):
        search({**mixed, "criteria": [{**criteria[-1], **change}]}, expected=422)
    search({**mixed, "criteria": [criteria[0], criteria[0]]}, expected=400)
    search({**mixed, "criteria": [{**criteria[-1], "min": 9.999999}]}, expected=400)
    search({**mixed, "after": {"name": alpha["name"]}}, expected=400)
    search({**mixed, "after": {"sku": non_text["sku"], "name": non_text["name"]}}, expected=400)
    search({**mixed, "query": " "}, expected=422)
    for padding, expected in ((4096, 200), (8192, 413)):
        assert request(search_path, json.dumps(mixed).encode() + b" " * padding, bearer=reader)[0] == expected
    search(mixed, bearer=None, expected=401)
    for subject in ("synthetic-reader", "synthetic-classification-reader", "synthetic-classification-assigner"):
        search(mixed, bearer=token(subject=subject), expected=403)
    search(mixed, selected_scope=(TENANT, EXTERNAL_ORGANIZATION), expected=403)
    for foreign in ((TENANT, OTHER_ORGANIZATION), (OTHER_TENANT, ORGANIZATION)):
        search(mixed, selected_scope=foreign, expected=404)
    search(mixed, target=search_path.replace("/revisions/1/", "/revisions/2/"), expected=404)

    # Fill the bounded candidate window. These matches all precede text filtering;
    # the selective mixed query still reaches every stainless result.
    # Repeat the number so different fixture SKUs are never one edit apart.
    seeded = [article(f"SEED-{i:03}-{i:03}", "Standard brass bolt", alloy="Brass") for i in range(129)]
    seeded.sort(key=lambda row: row["id"])
    exact = seeded[-1]  # 128 other brass assignments precede this Article.
    brass = {**criteria[1], "value": "Brass"}
    broad = {"query": "bol", "criteria": [brass]}
    window = sorted([*seeded, brass_decoy], key=lambda row: row["id"])[:128]
    assert_pages(broad, sorted(window, key=lambda row: row["sku"]), truncated=True, limit=50)
    assert_pages({**mixed, "sort": "name"}, [alpha, twin, zeta])
    assert search({**broad, "query": "hydraulic pump"}) == {"items": [], "next_after": None, "truncated": True}

    # A name collision inside the window must not outrank an exact SKU outside it.
    collision = seeded[0]
    status, _, renamed = request(f"/v1/articles/{collision['id']}/rename", json.dumps({
        "expectedRevision": collision["revision"], "name": exact["sku"],
    }).encode())
    assert status == 200
    collision = {**collision, "name": renamed["name"], "revision": renamed["revision"]}
    for sort in ("relevance", "name", "sku"):
        assert_pages({**broad, "query": exact["sku"].lower(), "sort": sort},
                     [exact, collision], truncated=True)
    assert search({**mixed, "query": exact["sku"]}) == {"items": [], "next_after": None, "truncated": False}

    # Existing owner operations retain their independent shapes and defaults.
    status, _, page = request(f"/v1/articles?{urlencode({'name': alpha['name'], 'sort': 'name', 'limit': 1})}",
                              bearer=reader)
    assert status == 200 and page["items"][0]["sku"] == alpha["sku"] and page["next_after"] == alpha["sku"]
    status, _, hits = request("/v1/articles:search", json.dumps({"query": exact["sku"], "limit": 1}).encode(),
                              bearer=reader)
    legacy_first = min((exact, collision), key=lambda row: row["sku"])
    assert status == 200 and hits == {
        "matches": [{key: value for key, value in legacy_first.items() if key != "assignment_revision"}],
        "truncated": True,
    }
    status, _, page = request(f"{class_path}/articles?{urlencode({'criteria': json.dumps(criteria)})}",
                              bearer=reader)
    assert status == 200 and page == {"items": sorted([zeta, alpha, twin, non_text], key=lambda row: row["id"])}
    print("Master Data combined classified Article search, bounds, paging, scope and v1 compatibility passed")
