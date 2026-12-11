"""Seed the opt-in NovaMotion v1 classification example through Master Data HTTP."""

import json
from urllib.parse import urlencode
from uuid import UUID, uuid5

from article_classification import ATTRIBUTES, CATALOG_READER, CLASSES
from identity_fixture import token

NAMESPACE = UUID("febc22d0-6a03-4ee2-bdbd-445bddbfaf47")


def fixture_id(name):
    return str(uuid5(NAMESPACE, name))


def seed(request):
    reader = token(subject=CATALOG_READER)
    steward = token(subject="synthetic-classification-steward")
    assigner = token(subject="synthetic-classification-assigner")
    writer = token()
    thread = fixture_id("thread")
    material = fixture_id("material")
    screws = fixture_id("screw")
    published = f"{CLASSES}/{screws}/revisions/1"

    def call(path, *, bearer=reader, body=None, method=None, statuses=(200,)):
        payload = None if body is None else json.dumps(body).encode()
        status, _, result = request(path, payload, bearer=bearer, method=method)
        assert status in statuses, (path, status, result)
        return status, result

    def ensure_revision(path, body, bearer):
        call(path, bearer=bearer, body=body, method="PUT", statuses=(201, 409))
        assert call(path)[1] == body, (path, "Synthetic revision differs from seed")

    def article(sku, name=None):
        path = f"/v1/articles:find-by-sku?{urlencode({'sku': sku})}"
        if name is not None:
            status, _ = call(path, statuses=(200, 404))
            if status == 404:
                call("/v1/articles:register", bearer=writer, body={"sku": sku, "name": name},
                     method="POST", statuses=(201, 409))
        _, row = call(path)
        assert row["name"] == (name or "Fastening screw") and row["revision"] == 1
        return row

    ensure_revision(f"{ATTRIBUTES}/{thread}", {"name": "NovaMotion thread", "constraint": {"type": "text"}}, steward)
    ensure_revision(f"{ATTRIBUTES}/{material}", {
        "name": "NovaMotion screw material",
        "constraint": {"type": "enum", "allowed_values": ["Stainless steel", "Brass"]},
    }, steward)
    ensure_revision(published, {
        "name": "NovaMotion machine screw",
        "attributes": [{"attribute_id": thread, "required": False}, {"attribute_id": material, "required": True}],
    }, steward)

    catalog = []
    for row, material_name, designation in (
        (article("NM-SCREW"), "Stainless steel", "M8"),
        (article("NM-CLASS-SCREW-BRASS", "Brass machine screw M8"), "Brass", "M8"),
        (article("NM-CLASS-SCREW-UNKNOWN", "Stainless machine screw, thread unconfirmed"), "Stainless steel", None),
    ):
        values = [{"attribute_id": material, "nominal": {"type": "enum", "value": material_name}}]
        if designation is not None:
            values.append({"attribute_id": thread, "nominal": {"type": "text", "value": designation}})
        current = f"/v1/articles/{row['id']}/classification"
        assignment = {"class_id": screws, "class_revision": 1, "values": values}
        ensure_revision(current + "/revisions/1", assignment, assigner)
        assert call(current)[1] == assignment
        assert call(f"/v1/articles/{row['id']}")[1] == row
        catalog.append({**{key: row[key] for key in ("id", "sku", "name", "revision")}, "assignment_revision": 1})

    def verify_filter(key, kind, value, expected):
        expected = sorted(expected, key=lambda row: row["id"])
        query = {"attribute_id": key, "type": kind, "value": value, "limit": 1}
        path = f"{published}/articles"
        assert call(f"{path}?{urlencode(query)}")[1] == {
            "items": expected[:1], "next_after": expected[0]["id"],
        }
        query["after"] = expected[0]["id"]
        assert call(f"{path}?{urlencode(query)}")[1] == {"items": expected[1:]}

    verify_filter(thread, "text", "M8", catalog[:2])
    verify_filter(material, "enum", "Stainless steel", [catalog[0], catalog[2]])
    query = urlencode({"criteria": json.dumps([
        {"attribute_id": thread, "type": "text", "value": "M8"},
        {"attribute_id": material, "type": "enum", "value": "Stainless steel"},
    ]), "limit": 1})
    assert call(f"{published}/articles?{query}")[1] == {"items": [catalog[0]]}
    return {"class_id": screws, "revision": 1, "articles": catalog}
