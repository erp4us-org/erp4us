"""Verify scoped BOM requirements through the running Manufacturing API."""
from concurrent.futures import ThreadPoolExecutor
import json
import os
from urllib.error import HTTPError
from urllib.request import Request, urlopen

from identity_fixture import EXTERNAL_ORGANIZATION, ORGANIZATION, OTHER_TENANT, TENANT, token
from smoke import request as master_data_request, wait_until_ready


URL = f"http://127.0.0.1:{os.getenv('ERP4US_MANUFACTURING_PORT', '8090')}"
PRODUCTS = "/v1/manufacturing/products"
PLAN = "/v1/manufacturing/requirements:preview"
BOMS = "/v1/manufacturing/bom-revisions"


def request(path, *, credential=None, tenant=TENANT, organization=ORGANIZATION, data=None):
    headers = {"X-Erp4us-Tenant": tenant, "X-Erp4us-Organization": organization}
    if credential is not None:
        headers["Authorization"] = f"Bearer {credential}"
    if data is not None:
        headers["Content-Type"] = "application/json"
    try:
        with urlopen(Request(URL + path, headers=headers, data=data), timeout=10) as response:
            return response.status, json.load(response)
    except HTTPError as error:
        return error.status, None


def author_second_company():
    wait_until_ready()
    planner = token(subject="synthetic-bom-planner")
    registrar = token(subject="synthetic-registration")
    company = (OTHER_TENANT, EXTERNAL_ORGANIZATION)
    articles = {}
    for sku, name in (
        ("FIELD-KIT", "Field Repair Kit"), ("FIELD-TRAY", "Tray Assembly"), ("FIELD-CLIP", "Clip"),
    ):
        status, _, article = master_data_request(
            "/v1/articles:register", json.dumps({"sku": sku, "name": name}).encode(),
            bearer=registrar, scope=company,
        )
        assert status == 201
        articles[sku] = article["id"]
    status, _, _ = master_data_request(
        "/v1/articles:register", b'{"sku":"FIELD-FOREIGN","name":"Other company clip"}',
        bearer=token(),
    )
    assert status == 201

    def scoped(path, data=None, credential=planner):
        body = json.dumps(data).encode() if data is not None else None
        return request(path, credential=credential, tenant=company[0], organization=company[1], data=body)

    assert scoped(PRODUCTS)[0] == 404  # No Manufacturing seed in this company.
    clip = {"sku": "FIELD-CLIP", "pieces": 4}
    tray = {"sku": "FIELD-TRAY", "revision": "A", "components": [clip]}
    assert scoped(BOMS, tray, credential=token())[0] == 403
    with ThreadPoolExecutor(max_workers=2) as pool:
        results = list(pool.map(lambda _: scoped(BOMS, tray), range(2)))
    assert sorted(status for status, _ in results) == [201, 409]

    tray_pin = {"sku": "FIELD-TRAY", "revision": "A", "pieces": 2}
    kit = {"sku": "FIELD-KIT", "revision": "A", "components": [tray_pin]}
    for invalid_components in (
        [],
        [dict(tray_pin, pieces=0)],
        [dict(tray_pin, pieces=1.5)],
        [tray_pin, tray_pin],
        [dict(tray_pin, revision="UNKNOWN")],
        [dict(clip, sku="FIELD-FOREIGN")],
        [dict(clip, sku="FIELD-MISSING")],
        [dict(clip, sku="FIELD-KIT")],  # Self-reference even without an assembly pin.
    ):
        status, _ = scoped(BOMS, dict(kit, components=invalid_components))
        assert status == 422, (invalid_components, status)
    path = f"{BOMS}/FIELD-KIT/A"
    assert scoped(path)[0] == 404
    status, created = scoped(BOMS, kit)
    assert status == 201
    # Without a requested release the component accepts any release compatible with the current one.
    requirement = created["components"][0]["requirement"]
    assert requirement["kind"] == "compatible" and requirement["version_id"], requirement
    assert created == {
        "sku": "FIELD-KIT", "revision": "A", "article_id": articles["FIELD-KIT"], "name": "Field Repair Kit",
        "components": [tray_pin | {"article_id": articles["FIELD-TRAY"], "name": "Tray Assembly",
                                   "requirement": requirement}],
    }
    assert scoped(path) == (200, created)
    assert request(path, credential=planner)[0] == 404
    assert request(path, credential=planner, organization=company[1])[0] == 403
    assert scoped(BOMS, dict(kit, revision=".."))[0] == 422
    assert scoped(BOMS, dict(tray, revision="B", components=[
        {"sku": "FIELD-KIT", "revision": "A", "pieces": 1},
    ]))[0] == 422  # Tray/B -> Kit/A -> Tray/A repeats an assembly SKU.
    assert scoped(f"{BOMS}/FIELD-TRAY/B")[0] == 404

    assert scoped(BOMS, dict(kit, components=[clip]))[0] == 409
    assert scoped(BOMS, dict(kit, revision="B", components=[clip]))[0] == 201
    assert scoped(path) == (200, created)
    for revision, expected in (("A", "24"), ("B", "12")):
        status, preview = scoped(PLAN, {"sku": "FIELD-KIT", "revision": revision, "pieces": "3"})
        assert status == 200
        materials = preview["materials"]
        for material in materials:  # Totals keep the component's release requirement.
            material.pop("requirement", None)
        assert materials == [{"sku": "FIELD-CLIP", "name": "Clip", "pieces": expected, "unit": "EA"}], preview
    assert scoped(PRODUCTS) == (200, [])  # Authored revisions do not set Sales prices.
    assert request(BOMS, credential=planner, data=json.dumps(
        dict(kit, sku="NM-1100"),
    ).encode())[0] == 409  # The seeded subassembly is protected even off the product list.


def main():
    wait_until_ready(URL)
    writer = token()
    assert request(PRODUCTS)[0] == 401
    assert request(PRODUCTS, credential=token(subject="synthetic-reader"))[0] == 403
    assert request(PRODUCTS, credential=writer, tenant=OTHER_TENANT, organization=EXTERNAL_ORGANIZATION)[0] == 403
    status, products = request(PRODUCTS, credential=writer)
    assert status == 200
    assert [(product["sku"], product["price_eur"]) for product in products] == [
        ("NM-1000", "2490.00"), ("NM-2000", "890.00"),
    ]
    command = {"sku": "NM-1000", "revision": "A", "pieces": "10"}
    status, result = request(PLAN, credential=writer, data=json.dumps(command).encode())
    assert status == 200
    assert {part["sku"]: part["pieces"] for part in result["materials"]} == {
        "NM-CABLE": "10", "NM-COUPLING": "10", "NM-ENDPLATE": "20",
        "NM-MOTOR": "10", "NM-PACK": "10", "NM-PROFILE": "20",
        "NM-RAIL": "20", "NM-SCREW": "120", "NM-SENSOR": "20", "NM-SPINDLE": "10",
    }
    assert [row["sku"] for row in result["tree"] if row["children"]] == ["NM-1100", "NM-1200"]
    assert request(PLAN, credential=writer, data=json.dumps(command | {"revision": "B"}).encode())[0] == 404
    assert request(PLAN, credential=writer, data=json.dumps(command | {"pieces": "1.5"}).encode())[0] == 422
    author_second_company()
    assert request(PLAN, credential=writer, data=json.dumps(command).encode()) == (200, result)
    print("Scoped BOM authoring without seed, denials, immutable revisions and exact requirements passed")


if __name__ == "__main__":
    main()
