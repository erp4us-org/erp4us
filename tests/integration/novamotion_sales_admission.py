"""Verify the Automation priced-product seed and Sales admission on disposable owners."""

import json
import os
import subprocess
from uuid import uuid4

from identity_fixture import ORGANIZATION, TENANT, company_catalog, token
from novamotion_companies import fixture_id
from novamotion_scenario import fixture_id as v1_fixture_id
from smoke import base as MASTER_DATA
from smoke import request, wait_until_ready


MANUFACTURING = f"http://127.0.0.1:{os.getenv('ERP4US_MANUFACTURING_PORT', '8090')}"
SALES = f"http://127.0.0.1:{os.getenv('ERP4US_SALES_PORT', '8092')}"
PRODUCTS = "/v1/manufacturing/products"
BOMS = "/v1/manufacturing/bom-revisions"
ORDERS = "/v1/sales/orders"
SKU = "NM2-AUT-00002"
REVISION = "A"
PRICE = "1290.00"


def call(origin, path, *, bearer, scope, expected=200, body=None):
    data = json.dumps(body).encode() if body is not None else None
    status, _, record = request(path, data, bearer=bearer, scope=scope, origin=origin)
    assert status == expected, (path, scope, expected, status)
    return record


def seed(organization, *, rejection=None):
    result = subprocess.run(
        ["docker", "compose", "run", "--rm", "-T", "--no-deps",
         "-e", f"ERP4US_SEED_ORGANIZATION={organization}", "manufacturing-seed",
         "seed-preview-automation-product"],
        capture_output=True, text=True, timeout=40,
    )
    output = result.stdout + result.stderr
    if rejection is None:
        assert result.returncode == 0, output
    else:
        assert result.returncode != 0 and rejection in output, output


def main():
    if not __debug__ or os.getenv("COMPOSE_PROJECT_NAME") in (None, "", "erp4us", "erp4us-preview"):
        raise SystemExit("Use the disposable Compose test stack with assertions enabled")

    companies = {company["prefix"]: company for company in company_catalog()["companies"]}
    automation = companies["NM2-AUT"]
    scope = (TENANT, automation["organization"])
    timber = (TENANT, companies["NM2-TIM"]["organization"])
    planner = {"bearer": token(subject="synthetic-automation-planner"), "scope": scope}
    seller = {"bearer": token(subject="synthetic-automation-seller"), "scope": scope}
    legacy = {"bearer": token(), "scope": (TENANT, ORGANIZATION)}
    for origin in (MASTER_DATA, MANUFACTURING, SALES):
        wait_until_ready(origin)

    v1_products = call(MANUFACTURING, PRODUCTS, **legacy)
    assert [(item["sku"], item["revision"], item["price_eur"]) for item in v1_products] == [
        ("NM-1000", "A", "2490.00"), ("NM-2000", "A", "890.00"),
    ]
    v1_detail = f"{ORDERS}/{v1_fixture_id('order')}"
    v1_order = call(SALES, v1_detail, **legacy)
    assert v1_order["status"] == "confirmed" and v1_order["total"] == "24900.00"

    seed(timber[1], rejection="requires NovaMotion Automation scope")
    seed(scope[1], rejection="Author the Automation BOM revision")
    command = {"sku": SKU, "revision": REVISION, "components": [
        {"sku": "NM2-AUT-00001", "revision": None, "pieces": 2},
    ]}
    bom = call(MANUFACTURING, BOMS, **planner, body=command, expected=201)
    bom_detail = f"{BOMS}/{SKU}/{REVISION}"
    assert call(MANUFACTURING, PRODUCTS, **seller) == []
    assert call(MANUFACTURING, bom_detail, **planner) == bom
    demand = {"sku": SKU, "revision": REVISION, "pieces": "3"}
    preview = "/v1/manufacturing/requirements:preview"
    plan = call(MANUFACTURING, preview, **planner, body=demand)
    assert [(row["sku"], row["pieces"]) for row in plan["materials"]] == [("NM2-AUT-00001", "6")]

    customer_id = fixture_id(automation, 4, 2)
    customer = call(MASTER_DATA, f"/v1/partners/{customer_id}", **seller)
    assert customer["code"] == "NM2-AUT-CUSTOMER-002"
    draft = {"id": str(uuid4()), "customer_id": customer_id,
             "sku": SKU, "product_revision": REVISION, "pieces": "3"}
    detail = f"{ORDERS}/{draft['id']}"
    call(SALES, ORDERS, **seller, body=draft, expected=422)
    call(SALES, detail, **seller, expected=404)

    seed(scope[1])
    priced = [{"sku": SKU, "revision": REVISION, "name": bom["name"], "price_eur": PRICE}]
    assert call(MANUFACTURING, PRODUCTS, **seller) == priced
    saved = call(SALES, ORDERS, **seller, body=draft, expected=201)
    assert saved["id"] == draft["id"] and saved["status"] == "draft" and saved["revision"] == 1
    assert saved["customer"]["id"] == customer_id and saved["customer"]["profile"] == customer["profile"]
    assert (saved["currency"], saved["total"]) == ("EUR", "3870.00")
    line = saved["line"]
    assert (line["sku"], line["product_revision"], line["name"]) == (SKU, REVISION, bom["name"])
    assert (line["pieces"], line["unit"], line["unit_price"]) == ("3", "EA", PRICE)

    seed(scope[1])
    assert call(MANUFACTURING, PRODUCTS, **seller) == priced
    assert call(MANUFACTURING, bom_detail, **planner) == bom
    assert call(MANUFACTURING, preview, **planner, body=demand) == plan
    assert call(SALES, ORDERS, **seller, body=draft) == saved
    call(SALES, ORDERS, **seller, body={**draft, "pieces": "4"}, expected=409)
    call(SALES, f"{detail}/confirmation", **seller, expected=403,
         body={"command_id": str(uuid4()), "expected_revision": 1})
    assert call(SALES, detail, **seller) == saved

    for missing_pin in ({"sku": "NM2-AUT-00001"}, {"product_revision": "B"}):
        missing = {**draft, **missing_pin, "id": str(uuid4())}
        call(SALES, ORDERS, **seller, body=missing, expected=422)
        call(SALES, f"{ORDERS}/{missing['id']}", **seller, expected=404)
    neighbor = {**seller, "scope": timber}
    call(MANUFACTURING, PRODUCTS, **neighbor, expected=403)
    call(SALES, ORDERS, **neighbor, body=draft, expected=403)
    call(SALES, detail, **neighbor, expected=403)
    assert call(MANUFACTURING, PRODUCTS, **legacy) == v1_products
    assert call(SALES, v1_detail, **legacy) == v1_order
    print("Automation BOM, scoped EUR price, Sales draft/readback, replay and v1 isolation passed")


if __name__ == "__main__":
    main()
