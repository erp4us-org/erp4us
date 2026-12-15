"""Verify Article kind, prices, preferred supplier and lead time against the running Master Data owner."""
from concurrent.futures import ThreadPoolExecutor
import json
from uuid import uuid4

from identity_fixture import ACTOR, OTHER_ORGANIZATION, TENANT, token
from smoke import is_problem, request, wait_until_ready


def call(path, command=None, **options):
    payload = json.dumps(command).encode() if command is not None else None
    status, headers, result = request(path, payload, **options)
    return status, headers, result


def price(amount, per="1", unit="EA"):
    return {"amount": amount, "currency": "EUR", "per": {"value": per, "unit": unit}}


def register_article(name, **options):
    status, _, article = call("/v1/articles:register",
                              {"sku": f"MB-{uuid4().hex[:16].upper()}", "name": name}, **options)
    assert status == 201, (status, article)
    return article


def register_partner(roles, **options):
    status, _, partner = call("/v1/partners:register", {
        "code": f"MB-{uuid4().hex[:16].upper()}", "name": "Synthetic Drive Parts", "roles": roles,
    }, **options)
    assert status == 201, (status, partner)
    return partner["id"]


def main():
    wait_until_ready()
    supplier = register_partner(["supplier"])
    customer = register_partner(["customer"])
    part = register_article("Synthetic linear guide")
    location = f"/v1/articles/{part['id']}"
    path = f"{location}/set-commercial"
    assert "commercial" not in part and call(location)[2] == part

    command = {
        "expected_revision": 1, "kind": "bought_in_part",
        "sales_price": price("18.9"), "purchase_price": price("725", per="100"),
        "preferred_supplier": {"partner_id": supplier, "lead_time_days": 14},
    }
    # Deny by default: no token, a reader, and a writer of another company cannot change it.
    assert call(path, command, bearer=None)[0] == 401
    assert call(path, command, bearer=token(subject="synthetic-reader"))[0] == 403
    merchant = token(subject="synthetic-foreign-article-merchant")
    foreign = {"bearer": merchant, "scope": (TENANT, OTHER_ORGANIZATION)}
    assert call(path, command, **foreign)[0] == 404
    assert call(location, **foreign)[0] == 404

    for invalid in (
        {"kind": "tool"}, {"tenant_id": str(uuid4())}, {"expected_revision": 0},
        {"sales_price": {**price("18.9"), "amount": 18.9}},
        {"sales_price": price("18.90")},
        {"sales_price": price("-1")},
        {"purchase_price": price("1", per="0")},
        {"purchase_price": {**price("1"), "currency": "XYZ"}},
        {"preferred_supplier": {"partner_id": supplier, "lead_time_days": 366}},
        {"preferred_supplier": {"partner_id": supplier}},
    ):
        status, headers, problem = call(path, {**command, **invalid})
        assert status in (400, 422), (invalid, status, problem)
        assert headers["Content-Type"] == "application/problem+json", invalid
    # The preferred supplier must be a supplier of this company.
    foreign_supplier = register_partner(["supplier"], **foreign)
    for partner_id in (customer, foreign_supplier, str(uuid4())):
        status, _, problem = call(path, {**command, "preferred_supplier": {
            "partner_id": partner_id, "lead_time_days": 3}})
        assert status == 422, (partner_id, status, problem)
    assert call(location)[2] == part

    # Two writers racing on the same revision cannot both commit.
    with ThreadPoolExecutor(max_workers=2) as pool:
        results = list(pool.map(lambda _: call(path, command), range(2)))
    assert sorted(result[0] for result in results) == [200, 409]
    changed = next(result[2] for result in results if result[0] == 200)
    commercial = changed["commercial"]
    assert changed["revision"] == 2 and commercial["updated_by"] == ACTOR
    assert {key: commercial[key] for key in ("kind", "sales_price", "purchase_price", "preferred_supplier")} \
        == {key: value for key, value in command.items() if key != "expected_revision"}
    assert call(location)[2] == changed
    assert call(f"/v1/articles:find-by-sku?sku={part['sku']}")[2] == changed
    assert call(location, bearer=token(subject="synthetic-reader"))[2] == changed

    # A spare part without a supplier; replacing the facts clears what is omitted.
    status, _, spare = call(path, {"expected_revision": 2, "kind": "spare_part", "sales_price": price("24")})
    assert status == 200, spare
    assert spare["revision"] == 3 and set(spare["commercial"]) == {"kind", "sales_price", "updated_at", "updated_by"}
    assert call(path, command)[0] == 409

    # A minimum stock in whole pieces: kept when a later write omits it, cleared by null, and
    # listed for the reorder proposal.
    status, _, minimum = call(path, {"expected_revision": 3, "kind": "spare_part",
                                     "minimum_stock": {"value": "20", "unit": "EA"}})
    assert status == 200 and minimum["commercial"]["minimum_stock"] == {"value": "20", "unit": "EA"}, minimum
    for wrong in ({"value": "0", "unit": "EA"}, {"value": "2.5", "unit": "EA"}, {"value": "3", "unit": "KG"}):
        status, _, problem = call(path, {"expected_revision": 4, "kind": "spare_part", "minimum_stock": wrong})
        assert status in (400, 422), (wrong, status, problem)
    status, _, kept = call(path, {"expected_revision": 4, "kind": "spare_part", "sales_price": price("24")})
    assert status == 200 and kept["commercial"]["minimum_stock"] == {"value": "20", "unit": "EA"}, kept
    status, _, listed = call(f"/v1/articles?minimum_stock=true&sku_prefix={part['sku']}")
    assert status == 200 and [item["sku"] for item in listed["items"]] == [part["sku"]], listed
    status, _, cleared = call(path, {"expected_revision": 5, "kind": "spare_part", "minimum_stock": None})
    assert status == 200 and "minimum_stock" not in cleared["commercial"], cleared
    assert call(f"/v1/articles?minimum_stock=true&sku_prefix={part['sku']}")[2]["items"] == []

    # A machine without prices; renaming keeps the facts.
    machine = register_article("Synthetic pick-and-place cell")
    machine_path = f"/v1/articles/{machine['id']}"
    status, _, machine = call(f"{machine_path}/set-commercial", {"expected_revision": 1, "kind": "machine"})
    assert status == 200 and machine["commercial"]["kind"] == "machine"
    status, _, renamed = call(f"{machine_path}/rename", {"name": "Synthetic pick cell", "expectedRevision": 2})
    assert status == 200 and renamed["commercial"] == machine["commercial"]

    # A service is sold per hour and never bought.
    service = register_article("Synthetic commissioning")
    service_path = f"/v1/articles/{service['id']}/set-commercial"
    hourly = price("95", unit="H")
    for invalid in ({"sales_price": price("95")},
                    {"sales_price": hourly,
                     "preferred_supplier": {"partner_id": supplier, "lead_time_days": 1}}):
        status, _, problem = call(service_path, {"expected_revision": 1, "kind": "service", **invalid})
        assert status == 422 and is_problem(problem, 422), (status, problem)
    status, _, service = call(service_path, {"expected_revision": 1, "kind": "service", "sales_price": hourly})
    assert status == 200 and service["commercial"]["sales_price"] == hourly, service

    # Each company keeps its own facts for its own Articles and suppliers.
    own = register_article("Synthetic guide carriage", **foreign)
    status, _, own = call(f"/v1/articles/{own['id']}/set-commercial", {
        "expected_revision": 1, "kind": "bought_in_part",
        "preferred_supplier": {"partner_id": foreign_supplier, "lead_time_days": 0}}, **foreign)
    assert status == 200 and own["commercial"]["preferred_supplier"]["lead_time_days"] == 0, own
    assert call(f"/v1/articles/{own['id']}")[0] == 404
    assistant_tools(supplier, foreign)
    print("Master Data Article commercial checks passed")


def assistant_tools(supplier, foreign):
    """The assistant's typed tools answer tables in the caller's own scope."""
    tools = "/v1/assistant/tools"
    status, _, catalog = call(tools)
    assert status == 200, catalog
    assert [tool["name"] for tool in catalog["tools"]] == ["article_search", "article_prices"]
    assert all(tool["permission"] == "master-data.article.read" for tool in catalog["tools"])
    assert call(tools, bearer=None)[0] == 401
    assert call(tools, bearer=token(subject="synthetic-goods-receiver"))[2] == {"tools": []}

    motor, cheaper = (register_article(name) for name in ("Synthetic tool motor", "Synthetic motor"))
    for article, amount in ((motor, "48.5"), (cheaper, "39")):
        status, _, changed = call(f"/v1/articles/{article['id']}/set-commercial", {
            "expected_revision": 1, "kind": "bought_in_part", "sales_price": price(amount),
            "purchase_price": price("31.2"), "preferred_supplier": {
                "partner_id": supplier, "lead_time_days": 9, "supplier_article_number": "SDP-48"}})
        assert status == 200, changed
    skus = [motor["sku"], cheaper["sku"]]

    status, _, table = call(f"{tools}/article_prices", {"sku": motor["sku"].lower()})
    assert status == 200, table
    assert table["kind"] == "article" and table["total"] == 1
    assert table["query"] == {"tool": "article_prices", "arguments": {"sku": motor["sku"].lower()}}
    assert [column["key"] for column in table["columns"]][:2] == ["sku", "name"]
    assert table["rows"] == [{
        "sku": motor["sku"], "name": "Synthetic tool motor", "sales_price": price("48.5"),
        "purchase_price": price("31.2"), "supplier": "Synthetic Drive Parts",
        "supplier_article_number": "SDP-48", "lead_time_days": 9}]

    status, _, table = call(f"{tools}/article_search",
                            {"skus": skus, "sort": "sales_price", "limit": 1})
    assert status == 200 and table["total"] == 2, table
    assert [row["sku"] for row in table["rows"]] == [cheaper["sku"]]
    status, _, table = call(f"{tools}/article_search", {"text": "synthetic tool motor"})
    assert status == 200 and motor["sku"] in [row["sku"] for row in table["rows"]], table

    # Another company sees none of it; wrong arguments and unknown tools are refused.
    status, _, table = call(f"{tools}/article_prices", {"skus": skus}, **foreign)
    assert status == 200 and table["rows"] == [] and table["total"] == 0, table
    for wrong in ({"sku": motor["sku"], "price": 1}, {"skus": []}, {"sku": ""}, ["x"]):
        status, _, problem = call(f"{tools}/article_prices", wrong)
        assert status in (400, 422) and is_problem(problem, status), (wrong, status, problem)
    assert call(f"{tools}/article_prices", {"sku": "X"}, bearer=None)[0] == 401
    assert call(f"{tools}/delete_everything", {})[0] == 404


if __name__ == "__main__":
    main()
