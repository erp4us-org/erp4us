"""Exercise the Sales quotation lifecycle over HTTP against a Mongo replica set."""
from concurrent.futures import ThreadPoolExecutor
from datetime import datetime, timedelta, timezone
import json
import subprocess
from uuid import uuid4

from delivery import eventually
from identity_fixture import ACTOR, ORGANIZATION, OTHER_ORGANIZATION, OTHER_TENANT, TENANT, token
from sales_confirmation import COMPOSE, mongo_confirmation
from sales_drafts import ORDERS, ORIGIN, directory, post
from smoke import mongo_eval, request, wait_until_ready


QUOTES = "/v1/sales/quotations"


def sales(path, payload=None, **options):
    body = None if payload is None else json.dumps(payload).encode()
    return request(path, body, origin=ORIGIN, **options)


def deadline(seconds):
    return (datetime.now(timezone.utc) + timedelta(seconds=seconds)).isoformat()


def each(value):
    return {"value": value, "unit": "EA"}


def eur(amount):
    return {"amount": amount, "currency": "EUR"}


def new_offer(offer, **options):
    return sales(QUOTES, {"id": str(uuid4()), "offer": offer}, **options)


def change_price(old, new):
    # Fixture-only catalog mutation; Sales reads the actual Manufacturing HTTP API.
    selector = json.dumps({
        "_id": {"tenant": TENANT, "organization": ORGANIZATION},
        "catalog.products": {"$elemMatch": {"sku": "NM-1000", "revision": "A", "price_eur": old}},
    })
    update = json.dumps({"$set": {"catalog.products.$.price_eur": new}})
    assert mongo_eval(COMPOSE, "print(db.getSiblingDB('manufacturing').catalogs.updateOne("
                      f"{selector}, {update}).modifiedCount)") == 1


def lifecycle(offer):
    client_input = {"id": str(uuid4()), "offer": offer}
    path = f"{QUOTES}/{client_input['id']}"
    assert sales(QUOTES, {**client_input, "offer": {**offer, "lines": [offer, offer]}})[0] == 400
    assert sales(QUOTES, {**client_input, "offer": {**offer, "quantity": each("3.5")}})[0] == 422
    assert sales(QUOTES, {**client_input, "offer": {**offer, "quantity": "3"}})[0] == 400
    assert sales(path)[0] == 404
    with ThreadPoolExecutor(max_workers=2) as pool:
        first, second = pool.map(lambda _: sales(QUOTES, client_input), range(2))
    assert sorted((first[0], second[0])) == [200, 201]
    original = first[2]
    assert second[2] == original and first[1]["Cache-Control"] == "no-store"
    assert original["status"] == "draft" and original["revision"] == 1
    assert "quotation_number" not in original
    assert sales(QUOTES, {**client_input, "offer": {**offer, "quantity": each("5")}})[0] == 409
    assert sales(path + "/accept", {"expected_revision": 1})[0] == 409
    assert sales(path + "/issue", {"expected_revision": 1, "valid_until": deadline(-60)})[0] == 422

    def update(revision):
        return sales(path, {"expected_revision": revision, "offer": {**offer, "quantity": each("10")}},
                     method="PUT")

    status, _, revised = update(1)
    assert status == 200 and revised["revision"] == 2 and revised["offer"]["total"] == eur("24900.00")
    assert update(1)[0] == 409
    assert sales(QUOTES, client_input)[2] == original
    assert sales(path + "/issue", {"expected_revision": 1, "valid_until": deadline(120)})[0] == 409
    status, _, issued = sales(path + "/issue", {"expected_revision": 2, "valid_until": deadline(120)})
    assert status == 200 and issued["status"] == "issued" and issued["revision"] == 3
    assert issued["quotation_number"].startswith("SQ-") and issued["issued_by"] == ACTOR
    assert issued["issued_revision"] == 3 and issued["offer"] == revised["offer"]
    assert update(3)[0] == 409
    assert sales(path + "/accept", {"expected_revision": 2})[0] == 409
    return client_input, original, issued


def verify_scope(path, command):
    observer = token(subject="synthetic-quotation-observer")
    operator = token(subject="synthetic-quotation-operator")
    assert sales(path, bearer=None)[0] == 401
    assert sales(path, bearer=token(subject="synthetic-sales-observer"))[0] == 403
    assert sales(path, bearer=observer)[0] == 200
    assert sales(path + "/accept", {"expected_revision": 3}, bearer=observer)[0] == 403
    assert sales(path + "/conversion", command, bearer=observer)[0] == 403
    for foreign in ((TENANT, OTHER_ORGANIZATION), (OTHER_TENANT, ORGANIZATION)):
        assert sales(path, bearer=operator, scope=foreign)[0] == 404
        assert sales(path + "/accept", {"expected_revision": 3}, bearer=operator, scope=foreign)[0] == 404
        assert sales(path + "/conversion", command, bearer=operator, scope=foreign)[0] == 404
        assert sales(QUOTES, bearer=operator, scope=foreign)[2] == {"items": [], "next_after": None}


def verify_terminal_offers(offer, accepted_number):
    declined, expiring = [new_offer(offer)[2] for _ in range(2)]
    declined_path = f"{QUOTES}/{declined['id']}"
    expiring_path = f"{QUOTES}/{expiring['id']}"
    status, _, issued_decline = sales(declined_path + "/issue", {
        "expected_revision": 1, "valid_until": deadline(120),
    })
    assert status == 200 and issued_decline["quotation_number"] != accepted_number
    status, _, declined = sales(declined_path + "/decline", {"expected_revision": 2})
    assert status == 200 and declined["status"] == "declined"
    assert sales(declined_path + "/accept", {"expected_revision": 3})[0] == 409

    status, _, issued_expiry = sales(expiring_path + "/issue", {
        "expected_revision": 1, "valid_until": deadline(5),
    })
    assert status == 200 and issued_expiry["status"] == "issued"
    eventually(lambda: sales(expiring_path)[2]["status"] == "expired", "quotation expiry")
    expired = sales(expiring_path)[2]
    assert expired == {**issued_expiry, "status": "expired"}
    for outcome in ("accept", "decline"):
        assert sales(f"{expiring_path}/{outcome}", {"expected_revision": 2})[0] == 409
    for path, revision in ((declined_path, 3), (expiring_path, 2)):
        assert sales(path + "/conversion", {
            "expected_revision": revision, "command_id": str(uuid4()), "order_id": str(uuid4()),
        })[0] == 409

    first = sales(QUOTES + "?limit=1")[2]
    assert len(first["items"]) == 1 and first["next_after"] == first["items"][0]["id"]
    page = sales(f"{QUOTES}?limit=2&after={first['next_after']}")[2]
    all_quotes = sales(QUOTES)[2]["items"]
    assert first["items"] + page["items"] == all_quotes[:3]
    assert page["next_after"] == page["items"][-1]["id"]
    assert [item["id"] for item in all_quotes] == sorted(item["id"] for item in all_quotes)
    assert sales(QUOTES + "?limit=51")[0] == 400


def convert_and_verify(path, offer, issued, command):
    def convert(payload, **options):
        return sales(path + "/conversion", payload, **options)

    assert convert(command)[0] == 409  # Issued, but no customer acceptance.
    change_price("2490.00", "2500.07")
    try:
        status, _, new_price = new_offer(offer)
        assert status == 201 and new_price["offer"]["line"]["unit_price"] == {
            "amount": "2500.07", "currency": "EUR", "per": each("1")}
        assert new_price["offer"]["line"]["net"] == eur("7500.21")
        status, _, accepted = sales(path + "/accept", {"expected_revision": 3})
        assert status == 200 and accepted["status"] == "accepted" and accepted["revision"] == 4
        assert accepted["offer"] == issued["offer"]
        assert accepted["decision"]["outcome"] == "accepted"
        assert accepted["decision"]["recorded_by"] == ACTOR
        assert convert({**command, "expected_revision": 3})[0] == 409
        occupied = str(uuid4())
        assert post({"id": occupied, **offer})[0] == 201
        assert convert({**command, "order_id": occupied})[0] == 409
        assert sales(path)[2] == accepted  # A duplicate order ID rolls back the quote write.

        alternate = {**command, "command_id": str(uuid4()), "order_id": str(uuid4())}
        with ThreadPoolExecutor(max_workers=3) as pool:
            results = list(pool.map(convert, [command, command, alternate]))
        assert sum(status == 201 for status, _, _ in results) == 1
        winner = next(index for index, result in enumerate(results) if result[0] == 201)
        order = results[winner][2]
        winning_command, losing_command = (alternate, command) if winner == 2 else (command, alternate)
        if winner == 2:
            assert [result[0] for result in results] == [409, 409, 201]
        else:
            assert results[1 - winner][0] == 200 and results[1 - winner][2] == order
            assert results[2][0] == 409
        status, _, replay = convert(winning_command)
        assert status == 200 and replay == order
        assert convert(losing_command)[0] == 409
        assert sales(f"{ORDERS}/{losing_command['order_id']}")[0] == 404
    finally:
        change_price("2500.07", "2490.00")

    operator = token(subject="synthetic-quotation-operator")
    assert convert(winning_command, bearer=operator)[0] == 409
    assert convert({**winning_command, "expected_revision": 5})[0] == 409
    assert order["status"] == "draft" and order["revision"] == 1
    assert order["customer"] == issued["offer"]["customer"]
    assert order["line"] == {**issued["offer"]["line"], "id": order["line"]["id"]}
    assert order["line"]["id"] != issued["offer"]["line"]["id"]
    assert order["total"] == eur("24900.00") and order["currency"] == "EUR"
    assert order["source_quotation"] == {
        "id": issued["id"], "quotation_number": issued["quotation_number"], "accepted_revision": 4,
    }
    assert post({"id": order["id"], **offer, "quantity": each("10")})[0] == 409
    order_path = f"{ORDERS}/{order['id']}"
    assert sales(order_path)[2] == order
    assert mongo_confirmation(order["id"]) is None
    assert directory(order_id=order["id"])[2]["items"] == [{"order_number": None, "order": order}]
    quote = sales(path)[2]
    assert quote["status"] == "accepted" and quote["revision"] == 5
    assert quote["quotation_number"] == issued["quotation_number"]
    assert quote["offer"] == issued["offer"] and quote["decision"] == accepted["decision"]
    assert quote["conversion"]["order_id"] == order["id"]

    confirmation = {"expected_revision": 1, "command_id": str(uuid4())}
    status, headers, confirmed = sales(order_path + "/confirmation", confirmation)
    assert status == 200 and headers["Sales-Order-Number"].startswith("SO-")
    assert confirmed["status"] == "confirmed" and confirmed["source_quotation"] == order["source_quotation"]
    outbox = json.loads(mongo_confirmation(order["id"])["envelope_json"])
    assert outbox["payload"] == {
        "orderId": order["id"], "revision": 2, "lineId": order["line"]["id"],
        "sku": offer["sku"], "productRevision": offer["product_revision"], "unit": "EA", "pieces": "10",
    }

    subprocess.run([*COMPOSE, "restart", "sales"], check=True, timeout=45)
    wait_until_ready(ORIGIN)
    status, _, replay = convert(winning_command)
    assert status == 200 and replay == order
    assert sales(order_path)[2] == confirmed and sales(path)[2] == quote


def main():
    wait_until_ready(ORIGIN)
    status, _, customers = request("/v1/partners?role=customer&after=BZ")
    assert status == 200
    atlas = next(item for item in customers["items"] if item["code"] == "CUS-ATLAS")
    offer = {"customer_id": atlas["id"], "sku": "NM-1000", "product_revision": "A", "quantity": each("3")}
    original_input, original, issued = lifecycle(offer)
    path = f"{QUOTES}/{issued['id']}"
    command = {"expected_revision": 4, "command_id": str(uuid4()), "order_id": str(uuid4())}
    verify_scope(path, command)
    convert_and_verify(path, offer, issued, command)
    assert sales(QUOTES, original_input)[2] == original
    verify_terminal_offers(offer, issued["quotation_number"])
    print("Sales quotation snapshots, permissions, lifecycle, atomic conversion and restart verified")


if __name__ == "__main__":
    main()
