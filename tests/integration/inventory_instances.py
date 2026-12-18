"""Find delivered units by exact serial number through real HTTP, JWT and MongoDB."""
from http.client import HTTPConnection
import json
from pathlib import Path
from tempfile import TemporaryDirectory
from urllib.parse import urlencode
from uuid import uuid4

import identity_fixture as identity
from inventory_stock_threshold import inventory_http


def find(port, expected, query, *, subject="synthetic-service-technician",
         organization=identity.ORGANIZATION):
    headers = {"X-Erp4us-Tenant": identity.TENANT, "X-Erp4us-Organization": organization,
               "Authorization": "Bearer " + identity.token(subject=subject)}
    conn = HTTPConnection("127.0.0.1", port, timeout=8)
    try:
        conn.request("GET", "/v1/inventory/instances?" + urlencode(query), headers=headers)
        response = conn.getresponse()
        data = response.read()
        assert response.status == expected, (query, response.status, data)
        return json.loads(data) if expected == 200 else None
    finally:
        conn.close()


def prove_instances(inventory, env, mongo, db):
    machine, legacy = str(uuid4()), str(uuid4())
    article, version, customer = str(uuid4()), str(uuid4()), str(uuid4())
    shipment, order = str(uuid4()), str(uuid4())
    cabinet, drive, drive_v1, drive_v2 = (str(uuid4()) for _ in range(4))
    one = {"value": "1", "unit": "EA"}

    def unit(sku, organization=identity.ORGANIZATION, **fields):
        key = dict(tenantId=identity.TENANT, organizationId=organization, sku=sku,
                   serialNumber="SN-2026-001")
        document = dict(_id=key, shipmentId=shipment, salesOrderId=order, lineId=str(uuid4()),
                        shippedBy=str(uuid4())) | fields
        stamp = 'new Date("2026-12-01T10:00:00Z")' if sku == "NM-MACHINE" else 'new Date("2026-11-01T10:00:00Z")'
        mongo(db + f"dbi.shipped_serial_numbers.insertOne(Object.assign({json.dumps(document)},"
                   f"{{shippedAt:{stamp}}}));")

    # The machine holds a numbered cabinet with a drive v1 inside; the spindle holds drive v2 directly.
    unit("NM-MACHINE", instanceId=machine, customerId=customer,
         articleVersion=dict(articleId=article, versionId=version, label="v1.1"),
         components=[dict(article_id=cabinet, version_id=cabinet, quantity=one, serial_number="CAB-1",
                          components=[dict(article_id=drive, version_id=drive_v1, quantity=one,
                                           serial_number="DRV-17")])])
    unit("NM-SPINDLE", instanceId=legacy,
         components=[dict(article_id=drive, version_id=drive_v2, quantity=one)])
    unit("NM-OLD")  # Shipped before delivery records: no unit to show.
    unit("NM-MACHINE", organization=identity.OTHER_ORGANIZATION, instanceId=str(uuid4()))

    with TemporaryDirectory() as directory:
        identity.DIRECTORY = Path(directory) / "identity"
        identity.KEY = identity.DIRECTORY / "issuer-test.key"
        identity.AUDIENCE = "erp4us-inventory-instances-test"
        identity.initialize()
        env = env | {
            "ERP4US_IDENTITY_POLICY": str(identity.DIRECTORY / "identity-policy.json"),
            "ERP4US_ISSUER_JWKS": str(identity.DIRECTORY / "issuer-jwks.json"),
        }
        with inventory_http(inventory, env) as port:
            found = find(port, 200, {"serial_number": "SN-2026-001"})["items"]
            assert found == [
                {"serial_number": "SN-2026-001", "sku": "NM-MACHINE", "instance_id": machine,
                 "shipment_id": shipment, "sales_order_id": order,
                 "shipped_at": "2026-12-01T10:00:00Z", "customer_id": customer,
                 "article_id": article, "version_id": version, "version": "v1.1"},
                {"serial_number": "SN-2026-001", "sku": "NM-SPINDLE", "instance_id": legacy,
                 "shipment_id": shipment, "sales_order_id": order,
                 "shipped_at": "2026-11-01T10:00:00Z"},
            ], found
            only = find(port, 200, {"serial_number": "SN-2026-001", "sku": "NM-SPINDLE"})["items"]
            assert [item["instance_id"] for item in only] == [legacy]
            assert find(port, 200, {"serial_number": "SN-2026-00"})["items"] == []
            for query in ({}, {"serial_number": ""}, {"serial_number": " SN-2026-001"},
                          {"serial_number": "x" * 65}, {"serial_number": "SN", "sku": "lower"},
                          {"serial_number": "SN", "limit": "5"}):
                find(port, 400, query)
            # Where-used: directly and inside a numbered part, by article and by version.
            def used(**query):
                body = find(port, 200, query)
                assert body["total"] == len(body["items"]), body
                return [item["instance_id"] for item in body["items"]]
            assert used(contains_article_id=drive) == [machine, legacy]
            assert used(contains_article_id=drive, contains_version_id=drive_v1) == [machine]
            assert used(contains_version_id=drive_v2, current="true") == [legacy]
            assert used(contains_article_id=cabinet, sku="NM-SPINDLE") == []
            assert used(contains_article_id=str(uuid4())) == []
            for query in ({"serial_number": "SN-2026-001", "contains_article_id": drive},
                          {"serial_number": "SN-2026-001", "current": "true"},
                          {"contains_article_id": drive.upper()}, {"contains_article_id": drive, "current": "1x"}):
                find(port, 400, query)
            find(port, 403, {"serial_number": "SN-2026-001"}, subject="synthetic-planning-reader")
            find(port, 403, {"serial_number": "SN-2026-001"}, organization=identity.OTHER_ORGANIZATION)
    print("Delivered unit lookup by serial number, where-used, SKU, scope and missing evidence passed")
