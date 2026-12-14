"""Exercise Documents against real Sales, Procurement and Master Data reads.

Preload synthetic Sales and supplier quotation snapshots so this proof can run
without Compose DNS or a broker. The partner, purchase issuance, document links
and versions go through the running owners' public operations.
"""

from contextlib import contextmanager
import json
import os
from pathlib import Path
from struct import pack
import subprocess
from tempfile import TemporaryDirectory
from uuid import uuid4

import article_pim
from article_pim import Client, eventually
import documents as doc
from fixture_mongo import fixture_replica_databases
from fixture_s3 import fixture_s3, free_port
import identity_fixture as identity


ROOT = Path(os.getenv("CARGO_TARGET_DIR", "target")).resolve() / "debug"
SCOPE = (identity.TENANT, identity.ORGANIZATION)
DATE = "2026-12-14T10:00:00Z"
AUTHOR = doc.WHO["author"]
READER = doc.WHO["reader"]
BLIND_TO_PURCHASE = "synthetic-doc-without-purchase-read"
OWNER_ROUTES = {
    "sales-quotation": ("sales", "/v1/sales/quotations/{id}", ""),
    "sales-order": ("sales", "/v1/sales/orders/{id}", ""),
    "supplier-quotation": (
        "procurement", "/v1/procurement/supplier-quote-drafts/{id}", "/policy-versioned",
    ),
    "configured-supplier-quotation": (
        "procurement", "/v1/procurement/supplier-quote-drafts/{id}/configured-units", "",
    ),
    "purchase-order": ("procurement", "/v1/procurement/purchase-orders/{id}", ""),
    "partner": ("master-data", "/v1/partners/{id}", ""),
}
OWNER_READS = (
    "sales.quotation.read", "sales.order.read", "procurement.supplier-quote-draft.read",
    "master-data.partner.read",
)


def fixture_policy():
    path = identity.DIRECTORY / "identity-policy.json"
    policy = json.loads(path.read_text())
    principals = policy["principals"]
    for grant in principals[AUTHOR]["grants"]:
        grant["permissions"] += [
            *OWNER_READS, identity.PURCHASE_READ, identity.PURCHASE_ISSUE,
            "sales.quotation.draft.write", "sales.order.draft.create",
            "procurement.supplier-quote-draft.write", "master-data.partner.details.write",
        ]
    reader = principals[READER]["grants"][0]
    reader["permissions"] += [*OWNER_READS, identity.PURCHASE_READ, "documents.upload"]
    principals[BLIND_TO_PURCHASE] = {
        "actor_id": str(uuid4()),
        "grants": [{
            **reader,
            "permissions": [grant for grant in reader["permissions"] if grant != identity.PURCHASE_READ],
        }],
    }
    path.write_text(json.dumps(policy))


@contextmanager
def owner(name, directory, variables, *args):
    port = free_port()
    env = {
        "PATH": os.environ["PATH"], **variables, "ERP4US_BIND": f"127.0.0.1:{port}",
        "ERP4US_IDENTITY_POLICY": str(identity.DIRECTORY / "identity-policy.json"),
        "ERP4US_ISSUER_JWKS": str(identity.DIRECTORY / "issuer-jwks.json"),
    }
    log = Path(directory) / f"{name}.log"
    client = Client(port)
    with log.open("wb") as stream, subprocess.Popen(
        [ROOT / name, *args], env=env, stdout=stream, stderr=stream,
    ) as proc:
        def ready():
            assert proc.poll() is None, f"{name} exited during startup: {log.read_text()}"
            try:
                return client("GET", "/health/ready", scope=None, bearer=False)[0] == 204
            except ConnectionError:
                return False
        try:
            eventually(ready, f"{name} readiness")
            yield port
        finally:
            if proc.poll() is None:
                proc.terminate()
                try:
                    proc.wait(timeout=10)
                except subprocess.TimeoutExpired:
                    proc.kill()
                    proc.wait(timeout=5)


def seed(mongo, uri, collection, record, dates=()):
    database = "sales" if collection in ("orders", "quotations") else "procurement"
    conversions = " ".join(f"row.{field} = new Date(row.{field});" for field in dates)
    mongo(f"const db = new Mongo({json.dumps(uri)}).getDB({json.dumps(database)}); "
          f"const row = {json.dumps(record)}; {conversions} "
          f"if (!db.getCollection({json.dumps(collection)}).insertOne(row).acknowledged) throw Error('seed failed');")


def seed_sales(mongo, uri, partner):
    scope = dict(tenant_id=SCOPE[0], organization_id=SCOPE[1])
    address = dict(street="Fixture Road 1", postal_code="12345", city="Example", country="DE")
    offer = dict(
        customer=dict(**partner, revision=1, profile=dict(
            contact="Fixture buyer", address=address, delivery_address=address,
            payment_days=30, currency="EUR", language="en",
        )),
        line=dict(id=str(uuid4()), sku="MOTOR", product_revision="A", name="Motor",
                  unit="EA", pieces="1", unit_price="25.00"),
        currency="EUR", total="25.00",
    )
    fields = dict(customer_id=partner["id"], sku="MOTOR", product_revision="A", pieces="1")
    order, quote = str(uuid4()), str(uuid4())
    base = dict(**scope, schema_version=1, created_by=identity.ACTOR)
    seed(mongo, uri, "orders", dict(
        **base, input=dict(id=order, **fields),
        draft=dict(id=order, status="draft", revision=1, created_at=DATE, **offer),
    ))
    seed(mongo, uri, "quotations", dict(
        **base, id=quote, revision=1, created_at=DATE, updated_at=DATE,
        original_input=fields, original_offer=offer, offer=offer,
    ))
    return order, quote


def seed_supplier_quotes(mongo, uri):
    examples = Path("contracts/examples/procurement")
    legacy = json.loads((examples / "supplier-quote-draft-v1.json").read_text())["saved_draft"]
    configured = json.loads((examples / "supplier-quote-configured-units.json").read_text())
    # The examples intentionally share an ID. The owner endpoints must resolve
    # each namespace independently, even in the same scope.
    for collection, draft in (
        ("supplier_quote_drafts", legacy), ("configured_supplier_quote_drafts", configured),
    ):
        seed(mongo, uri, collection, dict(
            tenant_id=SCOPE[0], organization_id=SCOPE[1], actor_id=identity.ACTOR,
            recorded_at=DATE, schema_version=1, draft=draft,
        ), ("recorded_at",))
    return legacy["draft_id"]


def issue_purchase(call, mongo, uri, order, supplier):
    plan, proposal, line = (str(uuid4()) for _ in range(3))
    scope = dict(tenantId=SCOPE[0], organizationId=SCOPE[1])
    row = dict(sku="END-PLATE", revision=None, unit="EA", pieces="2")
    seed(mongo, uri, "material_plan_drafts", dict(
        _id=dict(**scope, planId=plan), proposalId=proposal, status="draft",
        plan=dict(planId=plan, orderId=order, lineId=line, bom=dict(sku="MOTOR", revision="A"), buyRows=[row]),
        sourceEventId=str(uuid4()), origin=dict(
            actorId=identity.ACTOR, actorKind="user", correlationId=str(uuid4()),
            causationId=str(uuid4()), timestamp=DATE, serviceVersion="0.1.0",
        ), createdAt=DATE, schemaVersion=1,
    ), ("createdAt",))
    seed(mongo, uri, "purchase_terms_revisions", dict(
        **scope, commandId=str(uuid4()), expectedRevision=0, actorId=identity.ACTOR,
        savedAt=DATE, schemaVersion=1, terms=dict(
            plan_id=plan, proposal_id=proposal, revision=1, status="draft", currency="EUR", total="10.00",
            lines=[dict(**row, supplier=supplier, unit_price="5.00", line_total="10.00")],
        ),
    ), ("savedAt",))
    root = f"/v1/procurement/proposals/by-plan/{plan}"
    pending = call.ok(200, "GET", root + "/approval", subject="synthetic-writer")
    intent = {key: pending[key] for key in ("terms_revision", "policy_id", "policy_revision")}
    call.ok(201, "POST", root + "/approval",
            {**intent, "command_id": str(uuid4()), "stage_key": "department"},
            subject="synthetic-department-approver")
    batch = call.ok(201, "POST", root + "/purchase-orders",
                    {**intent, "command_id": str(uuid4())}, subject=AUTHOR)
    return batch["purchase_orders"][0]["purchase_order_id"]


def msg_fixture():
    """Minimal synthetic MS-CFB v3 message, with two mini-streams in one sector."""
    free, end, fat_id = 0xFFFFFFFF, 0xFFFFFFFE, 0xFFFFFFFD
    signature = bytes.fromhex("D0CF11E0A1B11AE1")
    header = signature + bytes(16) + pack("<5H", 0x3E, 3, 0xFFFE, 9, 6) + bytes(6)
    header += pack("<10I", 0, 1, 1, 0, 4096, 2, 1, end, 0, 0) + pack("<108I", *[free] * 108)
    fat = pack("<128I", fat_id, end, end, end, *[free] * 124)
    mini_fat = pack("<128I", end, end, *[free] * 126)

    def entry(name, object_type, color, left, child, sector, size):
        encoded = (name + "\0").encode("utf-16le")
        return (encoded.ljust(64, b"\0") + pack("<HBB3I", len(encoded), object_type, color, left, free, child)
                + bytes(36) + pack("<IQ", sector, size))

    message_class = ("IPM.Note\0").encode("utf-16le")
    properties = bytes(32) + pack("<4I", 0x001A001F, 2, len(message_class), 0)
    directory = (
        entry("Root Entry", 5, 1, free, 1, 3, 128)
        + entry("__properties_version1.0", 2, 1, 2, free, 0, len(properties))
        + entry("__substg1.0_001A001F", 2, 0, free, free, 1, len(message_class))
    )
    # CFB sorts siblings by UTF-16 name length before name. The shorter
    # class stream is a red left child of the black properties stream.
    empty_entry = bytes(67) + b"\x01" + pack("<3I", free, free, free) + bytes(48)
    stream = properties.ljust(64, b"\0") + message_class.ljust(64, b"\0")
    return header + fat + directory + empty_entry + mini_fat + stream.ljust(512, b"\0")


def exercise(call, s3, ids):
    refs = [{"kind": kind, "id": entity_id} for kind, entity_id in ids.items()]
    eml = (b"From: buyer@example.invalid\r\nDate: Mon, 14 Dec 2026 10:00:00 +0000\r\n"
           b"Content-Type: text/html\r\nSubject: Quote confirmation\r\n\r\n"
           b"<img src=\"https://example.invalid/untrusted\">")
    document = {"title": "Original correspondence", "references": refs}
    declaration = dict(command_id=uuid4().hex, file_name="quote.eml", media_type="message/rfc822",
                       size_bytes=len(eml), sha256=doc.digest(eml), document=document)
    call.fails(404, "POST", "/v1/documents/uploads", declaration, who="reader")
    foreign = (identity.TENANT, identity.OTHER_ORGANIZATION)
    call.fails(404, "POST", "/v1/documents/uploads", declaration, scope=foreign)
    missing = {**refs[0], "id": str(uuid4())}
    call.fails(404, "POST", "/v1/documents/uploads",
               {**declaration, "document": {**document, "references": [*refs[1:], missing]}})
    before = set(s3.keys())
    for media, name, invalid in (
        ("message/rfc822", "empty.eml", b"From: buyer@example.invalid\r\n\r\n"),
        ("application/vnd.ms-outlook", "fake.msg", bytes.fromhex("D0CF11E0A1B11AE1")),
    ):
        staged, _ = call.upload(invalid, document=document, media=media, name=name, put=False, finalize=False)
        call.fails(422, "PUT", staged["content_path"], invalid, content_type=media)
        call.fails(409, "POST", f"/v1/documents/uploads/{staged['upload_id']}/finalize")
    assert set(s3.keys()) == before

    staged, released = call.upload(eml, document=document, media="message/rfc822", name="quote.eml")
    doc_id = released["document"]["document_id"]
    replay = call.ok(200, "POST", f"/v1/documents/uploads/{staged['upload_id']}/finalize")
    assert replay == released
    msg = msg_fixture()
    call.upload(msg, document_id=doc_id, expected_version=1,
                media="application/vnd.ms-outlook", name="quote.msg")
    assert len(set(s3.keys()) - before) == 2
    for version, (data, media) in enumerate(((eml, "message/rfc822"), (msg, "application/vnd.ms-outlook")), 1):
        _, status, headers, body = call.download(doc_id, version, who="reader")
        assert (status, body, headers["content-type"]) == (200, data, media)
        assert headers["x-document-sha256"] == doc.digest(data)
        assert headers["content-disposition"].startswith("attachment; ")
        assert headers["x-content-type-options"] == "nosniff" and headers["cache-control"] == "no-store"
    for ref in refs:
        query = f"/v1/documents?entity_kind={ref['kind']}&entity_id={ref['id']}"
        assert [row["document_id"] for row in call.ok(200, "GET", query, who="reader")["items"]] == [doc_id]
    path = f"/v1/documents/{doc_id}"
    call.fails(404, "GET", path, who=BLIND_TO_PURCHASE)
    call.fails(404, "POST", path + "/versions/1/download-grants", who=BLIND_TO_PURCHASE)
    quote = ids["sales-quotation"]
    query = f"/v1/documents?entity_kind=sales-quotation&entity_id={quote}"
    assert call.ok(200, "GET", query, who=BLIND_TO_PURCHASE)["items"] == []


def main():
    databases = {name: name for name in ("master_data", "documents", "sales", "procurement")}
    with TemporaryDirectory() as directory, fixture_s3("documents") as s3, \
            fixture_replica_databases(databases) as (uris, mongo, internal):
        identity.DIRECTORY = Path(directory) / "identity"
        identity.KEY = identity.DIRECTORY / "issuer-test.key"
        identity.initialize()
        fixture_policy()
        article_pim.BINARY = ROOT / "master-data"
        doc.BINARY = ROOT / "documents"
        policy = Path("contracts/examples/procurement/budget-policy-v1.json").resolve()
        with article_pim.master_data(uris["master_data"], directory) as md_port, \
                owner("sales", directory, {"SALES_MONGODB_URI": uris["sales"]}) as sales, \
                owner("procurement", directory, {
                    "PROCUREMENT_MONGO_URI": uris["procurement"], "ERP4US_PROCUREMENT_BUDGET_POLICY": str(policy),
                }, "serve") as buying:
            partner = Client(md_port).ok(201, "POST", "/v1/partners:register",
                {"code": "DOC-PARTNER", "name": "Fixture Partner", "roles": ["customer", "supplier"]},
                subject="synthetic-writer")
            partner_key = {key: partner[key] for key in ("id", "code", "name")}
            order, quote = seed_sales(mongo, internal["sales"], partner_key)
            supplier_quote = seed_supplier_quotes(mongo, internal["procurement"])
            purchase = issue_purchase(Client(buying), mongo, internal["procurement"], order, partner_key)
            ids = dict(zip(OWNER_ROUTES, (quote, order, supplier_quote, supplier_quote, purchase, partner["id"]), strict=True))
            ports = {"master-data": md_port, "sales": sales, "procurement": buying}
            config = {}
            for kind, (service, path, read_suffix) in OWNER_ROUTES.items():
                port = ports[service]
                config[kind] = {"host": "127.0.0.1", "port": port, "path": path + read_suffix,
                                "attach_path": path + "/document-attach-check"}
                client = Client(port)
                read = config[kind]["path"].replace("{id}", ids[kind])
                check = config[kind]["attach_path"].replace("{id}", ids[kind])
                record = client.ok(200, "GET", read, subject=READER)
                if kind == "purchase-order":
                    assert record["order"]["purchase_order_id"] == purchase
                    assert record["order"]["total"] == "10.00" and record["state"] == "issued"
                status, headers, body = client("GET", check, subject=AUTHOR)
                assert (status, headers["cache-control"], body) == (204, "no-store", b"")
                client.ok(403, "GET", check, subject=READER)
                for foreign in ((SCOPE[0], identity.OTHER_ORGANIZATION), (identity.OTHER_TENANT, SCOPE[1])):
                    client.ok(404, "GET", read, subject=AUTHOR, scope=foreign)
                    client.ok(404, "GET", check, subject=AUTHOR, scope=foreign)
            with doc.documents(uris["documents"], directory, s3, config, log="documents-business.log") as port:
                exercise(doc.Docs(port), s3, ids)
    print("Sales, Procurement, partner and native mail document integration passed")


if __name__ == "__main__":
    main()
