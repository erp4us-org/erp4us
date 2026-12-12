"""Exercise article images, policy, lifecycle, substitutions and the combined catalog.

Runs the built Master Data binary against a disposable Mongo replica set and an
in-process S3-compatible mock. Usage, from the repository root:

    cargo build -p master-data && python3 tests/integration/article_pim.py
"""

from concurrent.futures import ThreadPoolExecutor
from contextlib import contextmanager
from http.client import HTTPConnection
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import os
from pathlib import Path
import socket
import struct
import subprocess
import sys
from tempfile import TemporaryDirectory
from threading import Lock, Thread
from time import monotonic, perf_counter, sleep
from urllib.parse import urlencode
from uuid import UUID, uuid4, uuid5, NAMESPACE_URL
import zlib

import identity_fixture as identity
from fixture_mongo import fixture_replica_set

BINARY = Path(os.getenv("MASTER_DATA_BINARY", "target/debug/master-data")).resolve()
SECRET = "synthetic-s3-secret-" + uuid4().hex
TENANT, COMPANY_A, COMPANY_B, OTHER_TENANT = (
    identity.TENANT, identity.ORGANIZATION, identity.OTHER_ORGANIZATION, identity.OTHER_TENANT,
)
BULK = 10_000


def png(width=4, height=3, shade=0):
    def chunk(kind, data):
        return struct.pack(">I", len(data)) + kind + data + struct.pack(">I", zlib.crc32(kind + data))
    rows = b"".join(b"\x00" + bytes([shade] * width) for _ in range(height))
    return (b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", struct.pack(">IIBBBBB", width, height, 8, 0, 0, 0, 0))
            + chunk(b"IDAT", zlib.compress(rows)) + chunk(b"IEND", b""))


def jpeg(width=8, height=6):
    frame = bytes([8]) + struct.pack(">HH", height, width) + bytes([1, 1, 0x11, 0])
    return b"\xff\xd8\xff\xc0" + struct.pack(">H", len(frame) + 2) + frame + b"\xff\xd9"


class MockS3(ThreadingHTTPServer):
    """Path-style S3 subset: PUT, GET and DELETE of whole objects. Signatures are not checked."""

    def __init__(self):
        super().__init__(("127.0.0.1", 0), self.Handler)
        self.objects, self.lock, self.failing, self.requests = {}, Lock(), False, []
        Thread(target=self.serve_forever, daemon=True).start()

    class Handler(BaseHTTPRequestHandler):
        def log_message(self, *_):
            pass

        def handle_any(self):
            server = self.server
            length = int(self.headers.get("Content-Length") or 0)
            body = self.rfile.read(length) if length else b""
            with server.lock:
                server.requests.append((self.command, self.path, self.headers.get("Authorization", "")))
                failing = server.failing
                if failing:
                    status, payload = 500, f"boom credential={SECRET}".encode()
                elif self.command == "PUT":
                    server.objects[self.path] = (body, self.headers.get("Content-Type"))
                    status, payload = 200, b""
                elif self.command == "DELETE":
                    server.objects.pop(self.path, None)
                    status, payload = 204, b""
                elif self.path in server.objects:
                    status, payload = 200, server.objects[self.path][0]
                else:
                    status, payload = 404, b"<Error><Code>NoSuchKey</Code></Error>"
            self.send_response(status)
            self.send_header("Content-Length", str(len(payload)))
            self.end_headers()
            if self.command != "HEAD":
                self.wfile.write(payload)

        do_PUT = do_GET = do_DELETE = handle_any


@contextmanager
def master_data(mongo_uri, directory, s3=None, *, log="server.log"):
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        port = sock.getsockname()[1]
    env = {
        "PATH": os.environ["PATH"], "MASTER_DATA_MONGODB_URI": mongo_uri,
        "ERP4US_IDENTITY_POLICY": str(identity.DIRECTORY / "identity-policy.json"),
        "ERP4US_ISSUER_JWKS": str(identity.DIRECTORY / "issuer-jwks.json"),
        "ERP4US_BIND": f"127.0.0.1:{port}",
    }
    if s3 is not None:
        secret_file = Path(directory) / "s3-secret"
        secret_file.write_text(SECRET)
        env |= {
            "MASTER_DATA_IMAGE_STORAGE_ENDPOINT": f"http://127.0.0.1:{s3.server_address[1]}",
            "MASTER_DATA_IMAGE_STORAGE_BUCKET": "article-images",
            "MASTER_DATA_IMAGE_STORAGE_ACCESS_KEY_ID": "synthetic-access",
            "MASTER_DATA_IMAGE_STORAGE_SECRET_ACCESS_KEY_FILE": str(secret_file),
            "MASTER_DATA_IMAGE_MAX_BYTES": "4096",
        }
    output = Path(directory) / log
    with output.open("wb") as sink, subprocess.Popen(
        [str(BINARY)], env=env, stdout=sink, stderr=sink,
    ) as proc:
        try:
            deadline = monotonic() + 30
            while True:
                try:
                    with socket.create_connection(("127.0.0.1", port), timeout=0.25):
                        break
                except OSError:
                    assert proc.poll() is None and monotonic() < deadline, output.read_text()
                    sleep(0.1)
            yield port
        finally:
            proc.kill()
    assert SECRET not in output.read_text(), "secret leaked into service log"


class Client:
    def __init__(self, port):
        self.port = port

    def __call__(self, method, path, body=None, *, subject="synthetic-article-steward",
                 scope=(TENANT, COMPANY_A), content_type=None, bearer=True):
        headers = {"Accept": "application/json"}
        if bearer:
            headers["Authorization"] = "Bearer " + identity.token(subject=subject)
        if scope:
            headers["X-Erp4us-Tenant"], headers["X-Erp4us-Organization"] = scope
        if isinstance(body, (dict, list)):
            body, content_type = json.dumps(body).encode(), content_type or "application/json"
        if content_type:
            headers["Content-Type"] = content_type
        connection = HTTPConnection("127.0.0.1", self.port, timeout=15)
        try:
            connection.request(method, path, body, headers)
            response = connection.getresponse()
            data = response.read()
            kind = response.getheader("Content-Type", "")
            parsed = json.loads(data) if data and "json" in kind else data
            return response.status, {k.lower(): v for k, v in response.getheaders()}, parsed
        finally:
            connection.close()

    def ok(self, expected, *args, **kwargs):
        status, headers, body = self(*args, **kwargs)
        assert status == expected, (args, status, body)
        return body


def register(call, sku, name, scope=(TENANT, COMPANY_A), **extra):
    return call.ok(201, "POST", "/v1/articles:register", {"sku": sku, "name": name, **extra}, scope=scope)


def management(call, article, **kwargs):
    return call.ok(200, "GET", f"/v1/articles/{article['id']}/management", **kwargs)


def catalog(call, **body):
    scope = body.pop("scope", (TENANT, COMPANY_A))
    return call.ok(200, "POST", "/v1/articles:catalog", body, scope=scope, subject=body.pop("subject", "synthetic-article-steward"))


def catalog_all(call, **body):
    items, after = [], None
    while True:
        page = catalog(call, **body, limit=50, **({"after": after} if after else {}))
        items += page["items"]
        after = page["next_after"]
        if not after:
            return items


def seed_bulk(mongo, uri):
    """Insert 10,000 legacy-shaped articles for company A (most without management facts)."""
    code = f"""
        const dbm = new Mongo({json.dumps(uri)}).getDB("master_data");
        const tenant = {json.dumps(TENANT)}, organization = {json.dumps(COMPANY_A)};
        for (let start = 0; start < {BULK}; start += 500) {{
            const rows = [];
            for (let i = start; i < start + 500; i++) {{
                const id = "00000000-0538-4000-8000-" + i.toString(16).padStart(12, "0");
                const row = {{_id: id, tenant_id: tenant, organization_id: organization,
                    created_by: {json.dumps(identity.ACTOR)}, schema_version: 1, revision: 1,
                    created_at: "2026-01-01T00:00:00Z",
                    sku: "BULK-" + i.toString().padStart(5, "0"),
                    name: i % 10 === 0 ? "Bulk motor" : "Bulk fitting"}};
                if (i % 2 === 0) {{
                    const state = i % 7 === 0 ? "obsolete" : i % 11 === 0 ? "phase_out" : "active";
                    row.management = {{lifecycle: state,
                        standard_kind: i % 3 === 0 ? "standard_part" : "regular",
                        standard_references: i % 3 === 0 ? ["DIN 933"] : [],
                        preferred: state === "active" && i % 20 === 0,
                        image_count: i % 4 === 0 ? 1 : 0, images_revision: 0,
                        replacement_count: state === "obsolete" && i % 14 === 0 ? 1 : 0}};
                }}
                rows.push(row);
            }}
            dbm.articles.insertMany(rows);
        }}
        print(dbm.articles.countDocuments({{}}));
    """
    assert mongo(code).strip() == str(BULK)


def bulk_expectations():
    rows = []
    for i in range(BULK):
        facts = {"lifecycle": "active", "kind": "regular", "preferred": False, "image": False, "replacement": False}
        if i % 2 == 0:
            state = "obsolete" if i % 7 == 0 else "phase_out" if i % 11 == 0 else "active"
            facts = {"lifecycle": state, "kind": "standard_part" if i % 3 == 0 else "regular",
                     "preferred": state == "active" and i % 20 == 0, "image": i % 4 == 0,
                     "replacement": state == "obsolete" and i % 14 == 0}
        rows.append({"sku": f"BULK-{i:05d}", "name": "Bulk motor" if i % 10 == 0 else "Bulk fitting", **facts})
    return rows


def bulk_checks(call):
    rows = bulk_expectations()

    def expect(predicate, **body):
        want = sorted(row["sku"] for row in rows if predicate(row))
        started = perf_counter()
        got = [item["sku"] for item in catalog_all(call, sort="sku", **body)]
        elapsed = perf_counter() - started
        assert got == want, (body, len(got), len(want))
        return len(got), elapsed

    runs = {
        "preferred motors": expect(lambda r: r["preferred"] and r["name"] == "Bulk motor",
                                   query="motor", filters={"preferred": True}),
        "active standard parts": expect(lambda r: r["lifecycle"] == "active" and r["kind"] == "standard_part",
                                        filters={"lifecycle": ["active"], "standard_kind": ["standard_part"]}),
        "obsolete with replacement": expect(lambda r: r["lifecycle"] == "obsolete" and r["replacement"],
                                            filters={"lifecycle": ["obsolete"], "has_replacement": True}),
        "without image": expect(lambda r: not r["image"], filters={"has_image": False}),
        "standard reference": expect(lambda r: r["kind"] == "standard_part",
                                     filters={"standard_reference": "din 933"}),
    }
    assert all(count > 0 for count, _ in runs.values()), runs
    # Name ordering with a SKU tie-break, and a full unfiltered walk across 200 pages.
    by_name = [item["sku"] for item in catalog_all(call, sort="name", filters={"preferred": True})]
    want = [r["sku"] for r in sorted((r for r in rows if r["preferred"]), key=lambda r: (r["name"], r["sku"]))]
    assert by_name == want
    started = perf_counter()
    everything = catalog_all(call, sort="sku")
    walk = perf_counter() - started
    assert [item["sku"] for item in everything][:BULK] == sorted(row["sku"] for row in rows)[:len(everything)]
    assert len({item["id"] for item in everything}) == len(everything) >= BULK
    for item in everything[:200]:
        assert set(item["management"]) >= {"lifecycle", "preferred", "has_image", "standard_kind"}
    legacy = next(item for item in everything if item["sku"] == "BULK-00001")
    assert legacy["management"]["lifecycle"] == "active" and legacy["management"]["preferred"] is False
    print("Bulk catalog workload:", {name: f"{count} hits in {seconds * 1000:.0f} ms" for name, (count, seconds) in runs.items()},
          f"full walk {walk:.1f}s")


def image_checks(call, s3, port_label):
    article = register(call, "IMG-1", "Image article")
    path = f"/v1/articles/{article['id']}/images"
    listing = call.ok(200, "GET", path)
    assert listing["items"] == [] and listing["storage"]["configured"] is True
    assert listing["primary_image_id"] is None
    revision = listing["images_revision"]

    def upload(data, kind="image/png", *, revision, alt="Front view", **extra):
        query = urlencode({"alt_text": alt, "expected_images_revision": revision, **extra})
        return call("POST", f"{path}?{query}", data, content_type=kind)

    # Validation: type, content, size, alt text, stale revision.
    assert upload(b"GIF89a....", "image/gif", revision=revision)[0] == 415
    assert upload(b"<svg/>", "image/png", revision=revision)[0] == 415
    assert upload(png()[:-6], "image/png", revision=revision)[0] == 422
    assert upload(png(), "image/jpeg", revision=revision)[0] == 415
    assert upload(b"\x89PNG\r\n\x1a\n" + b"0" * 5000, "image/png", revision=revision)[0] == 413
    assert upload(png(), revision=revision, alt=" ")[0] == 422
    stale = upload(png(), revision=revision + 1)
    assert stale[0] == 409, stale
    assert not s3.objects, "rejected uploads must not reach storage"

    first = upload(png(4, 3, 10), revision=revision, description="Catalog photo")
    assert first[0] == 201, first
    first = first[2]
    first_id = first["created_image_id"]
    assert first["primary_image_id"] == first_id and first["items"][0]["is_primary"]
    assert first["items"][0]["width"] == 4 and first["items"][0]["height"] == 3
    second = upload(jpeg(), "image/jpeg", revision=first["images_revision"], alt="Side view")[2]
    third = upload(png(5, 5, 20), revision=second["images_revision"], alt="Detail", primary="true")[2]
    ids = [item["id"] for item in third["items"]]
    assert third["primary_image_id"] == third["created_image_id"] == ids[0]
    assert ids[1:] == [first_id, second["created_image_id"]]
    assert len(s3.objects) == 3
    assert all(f"/{TENANT}/{COMPANY_A}/{article['id']}/" in key for key in s3.objects)
    assert management(call, article)["image_count"] == 3

    # Retrieval is authorized, scope bound and served with safe headers.
    status, headers, body = call("GET", f"{path}/{first_id}/content")
    assert (status, body) == (200, png(4, 3, 10))
    assert headers["content-type"] == "image/png" and headers["x-content-type-options"] == "nosniff"
    assert headers["cache-control"] == "no-store"
    assert call("GET", f"{path}/{first_id}/content", subject="synthetic-article-image-reader")[0] == 200
    assert call("GET", f"{path}/{first_id}/content", subject="synthetic-article-catalog-reader")[0] == 403
    assert call("GET", f"{path}/{first_id}/content", bearer=False)[0] == 401
    assert call("GET", f"{path}/{first_id}/content", scope=(TENANT, COMPANY_B))[0] == 404
    assert call("GET", f"{path}/{first_id}/content", scope=(OTHER_TENANT, COMPANY_A))[0] == 403
    assert call("GET", path, scope=(TENANT, COMPANY_B))[0] == 404
    assert call("POST", f"{path}?alt_text=x&expected_images_revision=0", png(), content_type="image/png",
                subject="synthetic-article-image-reader")[0] == 403
    assert call("POST", f"{path}?alt_text=x&expected_images_revision=0", png(), content_type="image/png",
                scope=(TENANT, COMPANY_B))[0] == 404
    assert call("GET", f"{path}/{uuid4()}/content")[0] == 404

    # Describe, reorder, make primary, remove.
    described = call.ok(200, "PUT", f"{path}/{first_id}", {
        "expected_images_revision": third["images_revision"], "alt_text": "Front, updated",
        "description": None})
    assert described["items"][1]["alt_text"] == "Front, updated"
    reordered = call.ok(200, "POST", f"{path}:reorder", {
        "expected_images_revision": described["images_revision"], "image_ids": [ids[2], ids[1], ids[0]]})
    assert [item["id"] for item in reordered["items"]] == [ids[2], ids[1], ids[0]]
    assert reordered["primary_image_id"] == ids[2]
    assert call("POST", f"{path}:reorder", {
        "expected_images_revision": reordered["images_revision"], "image_ids": [ids[2], ids[1]]})[0] == 422
    assert call("POST", f"{path}:reorder", {
        "expected_images_revision": described["images_revision"], "image_ids": ids})[0] == 409
    status, _, primary = call("POST", f"{path}/{ids[0]}/make-primary",
                              {"expected_images_revision": reordered["images_revision"]})
    assert status == 200 and primary["primary_image_id"] == ids[0], (status, primary)
    revision = primary["images_revision"]
    removed = call("DELETE", f"{path}/{ids[0]}?expected_images_revision={revision}")
    assert removed[0] == 200 and removed[2]["primary_image_id"] == ids[2], removed
    assert removed[2]["items"][0]["is_primary"] and len(removed[2]["items"]) == 2
    assert call("DELETE", f"{path}/{ids[1]}?expected_images_revision={revision}")[0] == 409
    assert call("GET", f"{path}/{ids[0]}/content")[0] == 404
    assert len(s3.objects) == 2

    # Concurrent uploads against one revision: exactly one wins.
    revision = removed[2]["images_revision"]
    with ThreadPoolExecutor(6) as pool:
        codes = sorted(pool.map(lambda n: upload(png(3, 3, n), revision=revision, alt=f"Race {n}")[0], range(6)))
    assert codes == [201] + [409] * 5, codes
    assert len(s3.objects) == 3, "losing uploads must not leave storage objects"

    # Storage outage: no half-written metadata, and no secret in the response.
    before = call.ok(200, "GET", path)
    s3.failing = True
    status, _, body = upload(png(), revision=before["images_revision"])
    s3.failing = False
    assert status == 503 and SECRET not in json.dumps(body), (status, body)
    assert call.ok(200, "GET", path)["images_revision"] == before["images_revision"]
    s3.failing = True
    status, _, body = call("GET", f"{path}/{before['items'][0]['id']}/content")
    s3.failing = False
    assert status in (502, 503) and SECRET not in json.dumps(body)

    # An Article without any image still works and is reported as image-less.
    bare = register(call, "IMG-NONE", "No picture")
    assert call.ok(200, "GET", f"/v1/articles/{bare['id']}/images")["items"] == []
    missing = [i["sku"] for i in catalog_all(call, filters={"has_image": False}, query="picture")]
    assert missing == ["IMG-NONE"]
    assert [i["sku"] for i in catalog_all(call, filters={"has_image": True}, query="Image article")] == ["IMG-1"]
    assert any(SECRET in header for _, _, header in s3.requests) is False
    return article, ids[2]


def management_checks(call):
    a = register(call, "MGMT-1", "Management motor")
    assert a["revision"] == 1
    current = management(call, a)
    assert current["lifecycle"] == "active" and current["new_document_use"] == "allowed"
    assert current["standard_kind"] == "regular" and current["preferred"] is False

    draft = register(call, "MGMT-DRAFT", "Draft part", lifecycle="draft")
    assert management(call, draft)["lifecycle"] == "draft"
    assert call("POST", "/v1/articles:register", {"sku": "MGMT-BAD", "name": "x", "lifecycle": "obsolete"})[0] == 422
    assert call("POST", "/v1/articles:register", {"sku": "MGMT-BAD2", "name": "x", "surprise": 1})[0] in (400, 422)
    activated = call.ok(200, "POST", f"/v1/articles/{draft['id']}/change-lifecycle",
                        {"expected_revision": 1, "lifecycle": "active"})
    assert activated["article_revision"] == 2 and activated["lifecycle"] == "active"

    # Policy: a standard part may also be preferred; references are normalized.
    policy_path = f"/v1/articles/{a['id']}/set-policy"
    policy = call.ok(200, "POST", policy_path, {
        "expected_revision": 1, "standard_kind": "standard_part",
        "standard_references": ["din  933", "ISO 4017"], "preferred": True, "reason": "Stock part"})
    assert policy["article_revision"] == 2 and policy["preferred"] is True
    assert policy["standard_references"] == ["DIN 933", "ISO 4017"], policy
    assert call("POST", policy_path, {"expected_revision": 1, "standard_kind": "regular"})[0] == 409
    assert call("POST", policy_path, {"expected_revision": 2, "standard_kind": "regular",
                                      "standard_references": ["DIN 1"]})[0] == 422
    assert call("POST", policy_path, {"expected_revision": 2, "standard_kind": "standard_part"},
                subject="synthetic-article-catalog-reader")[0] == 403
    # The article's identity and name are unchanged by policy and lifecycle changes.
    shown = call.ok(200, "GET", f"/v1/articles/{a['id']}")
    assert (shown["sku"], shown["name"]) == ("MGMT-1", "Management motor")

    # Lifecycle: reason required, terminal state, preferred cleared when leaving active.
    life = f"/v1/articles/{a['id']}/change-lifecycle"
    assert call("POST", life, {"expected_revision": 2, "lifecycle": "phase_out"})[0] == 422
    assert call("POST", life, {"expected_revision": 2, "lifecycle": "draft", "reason": "back"})[0] == 422
    phase = call.ok(200, "POST", life, {"expected_revision": 2, "lifecycle": "phase_out", "reason": "Successor planned"})
    assert phase["preferred"] is False and phase["new_document_use"] == "discouraged"
    assert phase["lifecycle_reason"] == "Successor planned" and phase["lifecycle_changed_at"]
    assert phase["lifecycle_changed_by"] == identity.ARTICLE_STEWARD_ACTOR
    assert call("POST", policy_path, {"expected_revision": 3, "standard_kind": "standard_part",
                                      "standard_references": ["DIN 933"], "preferred": True})[0] == 422
    obsolete = call.ok(200, "POST", life, {"expected_revision": 3, "lifecycle": "obsolete", "reason": "Discontinued"})
    assert obsolete["new_document_use"] == "denied"
    assert call("POST", life, {"expected_revision": 4, "lifecycle": "active"})[0] == 422
    # Obsolete articles remain readable and searchable.
    assert call.ok(200, "GET", f"/v1/articles/{a['id']}")["sku"] == "MGMT-1"
    history = call.ok(200, "GET", f"/v1/articles/{a['id']}/management-history")
    assert [h["article_revision"] for h in history["items"]] == [4, 3, 2], history
    assert history["items"][0]["after"]["lifecycle"] == "obsolete" and history["items"][0]["reason"] == "Discontinued"
    assert history["items"][1]["preference_cleared"] is True
    page = call.ok(200, "GET", f"/v1/articles/{a['id']}/management-history?limit=1&before_revision=4")
    assert [h["article_revision"] for h in page["items"]] == [3] and page["next_before_revision"] == 3
    assert call("GET", f"/v1/articles/{a['id']}/management-history", scope=(TENANT, COMPANY_B))[0] == 404

    # Stale and concurrent writers: one winner.
    racer = register(call, "MGMT-RACE", "Race part")
    with ThreadPoolExecutor(8) as pool:
        codes = sorted(pool.map(lambda _: call("POST", f"/v1/articles/{racer['id']}/change-lifecycle", {
            "expected_revision": 1, "lifecycle": "blocked", "reason": "Quality hold"})[0], range(8)))
    assert codes == [200] + [409] * 7, codes
    assert len(call.ok(200, "GET", f"/v1/articles/{racer['id']}/management-history")["items"]) == 1
    assert call("POST", life, {"expected_revision": 1, "lifecycle": "blocked", "reason": "x"},
                scope=(TENANT, COMPANY_B))[0] == 404
    assert call("POST", life, {"expected_revision": 4, "lifecycle": "blocked", "reason": "x"},
                subject="synthetic-article-catalog-reader")[0] == 403
    return a


def company_policy_checks(call):
    """Two companies hold different preferences for the same shared SKU family."""
    a_sku, b_sku = "M8-SS-A", "M8-SS-B"
    for scope in ((TENANT, COMPANY_A), (TENANT, COMPANY_B)):
        mine = register(call, a_sku, "Screw M8 stainless family A", scope=scope)
        other = register(call, b_sku, "Screw M8 stainless family B", scope=scope)
        chosen = mine if scope[1] == COMPANY_A else other
        call.ok(200, "POST", f"/v1/articles/{chosen['id']}/set-policy", {
            "expected_revision": 1, "standard_kind": "standard_part",
            "standard_references": ["DIN 933"], "preferred": True}, scope=scope)
    for scope, preferred in (((TENANT, COMPANY_A), a_sku), ((TENANT, COMPANY_B), b_sku)):
        found = catalog_all(call, query="screw m8", filters={"preferred": True}, scope=scope)
        assert [item["sku"] for item in found] == [preferred], (scope, found)
        assert {item["sku"] for item in catalog_all(call, query="screw m8", scope=scope)} == {a_sku, b_sku}
    assert call("POST", "/v1/articles:catalog", {"filters": {"preferred": True}},
                scope=(OTHER_TENANT, COMPANY_A))[0] == 403


def substitution_checks(call):
    old = register(call, "SUB-OLD-MOTOR", "Old motor")
    new = register(call, "SUB-NEW-MOTOR", "New motor")
    alt = register(call, "SUB-ALT-MOTOR", "Alternative motor")
    other = register(call, "SUB-OTHER", "Other company article", scope=(TENANT, COMPANY_B))

    def path(a, b):
        return f"/v1/articles/{a['id']}/substitutions/{b['id']}"

    body = {"expected_revision": 0, "status": "approved", "preferred": True,
            "reason": "Same flange, 10% more torque", "applicability": "Only for 48V drives",
            "valid_from": "2020-01-01"}
    assert call("PUT", path(old, old), body)[0] == 422
    assert call("PUT", path(old, other), body)[0] == 422
    assert call("PUT", path(old, new), {**body, "reason": " "})[0] == 422
    assert call("PUT", path(old, new), body, subject="synthetic-article-catalog-reader")[0] == 403
    assert call("PUT", path(old, new), body, scope=(TENANT, COMPANY_B))[0] == 404
    created = call.ok(201, "PUT", path(old, new), body)
    assert created["revision"] == 1 and created["preferred"] is True
    # Directional: the replacement does not replace the original; cycles are refused.
    assert call("PUT", path(new, old), body)[0] == 422, "direct cycle"
    assert call("PUT", path(new, alt), body | {"preferred": False})[0] == 201
    assert call("PUT", path(alt, old), body | {"preferred": False})[0] == 422, "old -> new -> alt -> old is a cycle"
    # A second preferred replacement conflicts; a non-preferred one coexists.
    assert call("PUT", path(old, alt), body)[0] == 409
    assert call.ok(201, "PUT", path(old, alt), body | {"preferred": False})["preferred"] is False
    assert call("PUT", path(old, alt), {**body, "expected_revision": 0})[0] == 409
    view = call.ok(200, "GET", f"/v1/articles/{old['id']}/substitutions")
    assert {r["article"]["sku"] for r in view["replaced_by"]} == {"SUB-ALT-MOTOR", "SUB-NEW-MOTOR"}
    assert view["recommendation"]["sku"] == "SUB-NEW-MOTOR" and view["recommendation"]["basis"] == "preferred"
    assert view["needs_replacement"] is False
    reverse = call.ok(200, "GET", f"/v1/articles/{new['id']}/substitutions")
    assert [r["article"]["sku"] for r in reverse["replaces"]] == ["SUB-OLD-MOTOR"]
    assert call("GET", f"/v1/articles/{old['id']}/substitutions", scope=(TENANT, COMPANY_B))[0] == 404
    assert call("GET", f"/v1/articles/{old['id']}/substitutions", subject="synthetic-article-image-reader")[0] == 403

    # Retiring the old motor flags the need for a replacement and exposes the recommendation.
    call.ok(200, "POST", f"/v1/articles/{old['id']}/change-lifecycle",
            {"expected_revision": 1, "lifecycle": "obsolete", "reason": "End of life"})
    view = call.ok(200, "GET", f"/v1/articles/{old['id']}/substitutions")
    assert view["needs_replacement"] is True and view["recommendation"]["sku"] == "SUB-NEW-MOTOR"
    found = catalog_all(call, filters={"lifecycle": ["obsolete"], "has_replacement": True}, query="SUB-OLD-MOTOR")
    assert [i["sku"] for i in found] == ["SUB-OLD-MOTOR"] and found[0]["management"]["replacement_count"] == 2
    # An obsolete article cannot become a new approved replacement; withdrawing keeps history.
    newer = register(call, "SUB-NEWER", "Newer motor")
    assert call("PUT", path(newer, old), body | {"preferred": False})[0] == 422
    withdrawn = call.ok(200, "PUT", path(old, new), {**body, "expected_revision": 1, "status": "withdrawn", "preferred": False,
                                                      "reason": "Torque mismatch found"})
    assert withdrawn["status"] == "withdrawn" and withdrawn["revision"] == 2
    assert call("PUT", path(old, new), {**body, "expected_revision": 1, "status": "withdrawn", "preferred": False})[0] == 409
    visible = call.ok(200, "GET", f"/v1/articles/{old['id']}/substitutions")
    assert [r["article"]["sku"] for r in visible["replaced_by"]] == ["SUB-ALT-MOTOR"]
    assert len(call.ok(200, "GET", f"/v1/articles/{old['id']}/substitutions?include_withdrawn=true")["replaced_by"]) == 2
    assert call("GET", f"/v1/articles/{old['id']}/substitutions?include_withdrawn=maybe")[0] == 400
    # Nothing was rewritten: the old article is untouched in the owner record.
    assert call.ok(200, "GET", f"/v1/articles/{old['id']}")["sku"] == "SUB-OLD-MOTOR"

    # Concurrent preferred writers: exactly one wins.
    target = register(call, "SUB-RACE-OLD", "Race old")
    candidates = [register(call, f"SUB-RACE-{n}", f"Race candidate {n}") for n in range(5)]
    with ThreadPoolExecutor(5) as pool:
        codes = sorted(pool.map(lambda c: call("PUT", path(target, c), body)[0], candidates))
    assert codes == [201] + [409] * 4, codes
    return old, new


def classified_checks(call):
    steward, assigner = "synthetic-classification-steward", "synthetic-classification-assigner"
    thread, standard = str(uuid4()), str(uuid4())
    class_id = str(uuid4())
    for key, name, constraint in ((thread, "Thread", {"type": "text"}),):
        call.ok(201, "PUT", f"/v1/classification/attributes/{key}", {"name": name, "constraint": constraint}, subject=steward)
    call.ok(201, "PUT", f"/v1/classification/classes/{class_id}/revisions/1",
            {"name": "PIM screws", "attributes": [{"attribute_id": thread, "required": True}]}, subject=steward)

    def screw(sku, size, **policy):
        article = register(call, sku, f"{sku} hexagon screw")
        call.ok(201, "PUT", f"/v1/articles/{article['id']}/classification/revisions/1", {
            "class_id": class_id, "class_revision": 1,
            "values": [{"attribute_id": thread, "nominal": {"type": "text", "value": size}}]}, subject=assigner)
        if policy:
            call.ok(200, "POST", f"/v1/articles/{article['id']}/set-policy",
                    {"expected_revision": 1, **policy})
        return article

    want = screw("PIM-M8-DIN", "M8", standard_kind="standard_part", standard_references=["DIN 933"])
    screw("PIM-M8-REG", "M8")
    screw("PIM-M10-DIN", "M10", standard_kind="standard_part", standard_references=["DIN 933"])
    blocked = screw("PIM-M8-BLOCKED", "M8", standard_kind="standard_part", standard_references=["DIN 933"])
    call.ok(200, "POST", f"/v1/articles/{blocked['id']}/change-lifecycle",
            {"expected_revision": 2, "lifecycle": "blocked", "reason": "Recall"})
    request = {"filters": {"lifecycle": ["active"], "standard_kind": ["standard_part"]},
               "classification": {"class_id": class_id, "class_revision": 1,
                                  "criteria": [{"attribute_id": thread, "type": "text", "value": "M8"}]}}
    assert [i["sku"] for i in catalog_all(call, **request)] == [want["sku"]]
    assert [i["sku"] for i in catalog_all(call, **request, query="hexagon")] == [want["sku"]]
    # Classification search needs its own read permission.
    status, _, _ = call("POST", "/v1/articles:catalog", request, subject="synthetic-article-catalog-reader")
    assert status == 403
    assert call("POST", "/v1/articles:catalog", request, scope=(TENANT, COMPANY_B))[0] in (404, 422)
    return class_id


def request_checks(call):
    for body in ({"limit": 0}, {"limit": 51}, {"filters": {"lifecycle": ["nope"]}}, {"sort": "price"},
                 {"unknown": 1}, {"after": {"sku": "A"}}, {"filters": {"standard_reference": "x" * 200}}):
        status = call("POST", "/v1/articles:catalog", body)[0]
        assert status in (400, 422), (body, status)
    assert call("POST", "/v1/articles:catalog", {}, bearer=False)[0] == 401
    assert call("POST", "/v1/articles:catalog", {}, subject="synthetic-article-image-reader")[0] == 403
    exact = catalog(call, query="MGMT-1")
    assert [item["sku"] for item in exact["items"]][:1] == ["MGMT-1"]


def main():
    assert BINARY.exists(), f"Build {BINARY} first"
    with TemporaryDirectory() as directory, MockS3() as s3, fixture_replica_set("master_data") as (uri, mongo, internal):
        identity.DIRECTORY = Path(directory) / "identity"
        identity.KEY = identity.DIRECTORY / "issuer-test.key"
        identity.initialize()
        seed_bulk(mongo, internal)

        with master_data(uri, directory, s3) as port:
            call = Client(port)
            started = perf_counter()
            assert call.ok(200, "GET", "/v1/articles/" + "00000000-0538-4000-8000-000000000001")["sku"] == "BULK-00001"
            bulk_checks(call)
            image_article, primary = image_checks(call, s3, port)
            management_checks(call)
            company_policy_checks(call)
            old, new = substitution_checks(call)
            classified_checks(call)
            request_checks(call)
            print(f"Primary flow finished in {perf_counter() - started:.1f}s")
            snapshot = {
                "images": call.ok(200, "GET", f"/v1/articles/{image_article['id']}/images"),
                "management": management(call, image_article),
                "subs": call.ok(200, "GET", f"/v1/articles/{old['id']}/substitutions"),
                "history": call.ok(200, "GET", f"/v1/articles/{old['id']}/management-history"),
                "catalog": catalog_all(call, filters={"lifecycle": ["obsolete"]}),
            }
        stored = dict(s3.objects)

        # Restart persistence: metadata, objects, relations and history survive.
        with master_data(uri, directory, s3, log="restart.log") as port:
            call = Client(port)
            assert call.ok(200, "GET", f"/v1/articles/{image_article['id']}/images") == snapshot["images"]
            assert management(call, image_article) == snapshot["management"]
            assert call.ok(200, "GET", f"/v1/articles/{old['id']}/substitutions") == snapshot["subs"]
            assert call.ok(200, "GET", f"/v1/articles/{old['id']}/management-history") == snapshot["history"]
            assert catalog_all(call, filters={"lifecycle": ["obsolete"]}) == snapshot["catalog"]
            status, _, body = call("GET", f"/v1/articles/{image_article['id']}/images/{primary}/content")
            assert status == 200 and body == stored[next(k for k in stored if k.endswith(primary))][0]
            assert [i["sku"] for i in catalog_all(call, query="motor", filters={"preferred": True})][:1] == ["BULK-00020"]

        # Optional storage: everything but image bytes keeps working without S3.
        with master_data(uri, directory, None, log="no-storage.log") as port:
            call = Client(port)
            listing = call.ok(200, "GET", f"/v1/articles/{image_article['id']}/images")
            assert listing["storage"]["configured"] is False and len(listing["items"]) == 3
            assert call("GET", f"/v1/articles/{image_article['id']}/images/{primary}/content")[0] == 503
            assert call("POST", f"/v1/articles/{image_article['id']}/images?alt_text=x&expected_images_revision=0",
                        png(), content_type="image/png")[0] == 503
            fresh = register(call, "NO-STORAGE-1", "Works without storage")
            assert call.ok(200, "POST", f"/v1/articles/{fresh['id']}/change-lifecycle",
                           {"expected_revision": 1, "lifecycle": "blocked", "reason": "Test"})["lifecycle"] == "blocked"
            assert catalog(call, query="without storage")["items"][0]["sku"] == "NO-STORAGE-1"
    print("Master Data article PIM integration passed")


if __name__ == "__main__":
    main()
