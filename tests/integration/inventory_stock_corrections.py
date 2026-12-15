"""Correct counted stock and set opening stock through scoped HTTP on the Inventory replica set."""
import json
from pathlib import Path
from tempfile import TemporaryDirectory
from uuid import uuid4

import identity_fixture as identity
from inventory_stock_threshold import inventory_http
from inventory_warehouses import request

READ = "inventory.reservation.read"
CORRECT = "inventory.stock-correction.write"


def each(value):
    return {"value": str(value), "unit": "EA"}


def prove_stock_corrections(inventory, env, mongo, db):
    warehouse = str(uuid4())
    scope = dict(tenantId=identity.TENANT, organizationId=identity.ORGANIZATION)
    stock = dict(scope, warehouseId=warehouse, catalogSku="CORR-1", productRevision="A", unit="EA")
    due_first, due_later = str(uuid4()), str(uuid4())
    first_line, later_line = str(uuid4()), str(uuid4())
    # Seven on hand: two free, three reserved for the order due first, two for the later one,
    # which still waits for two more.
    mongo(db + f"""
        dbi.balances.insertOne({{_id:{json.dumps(stock)}, available:NumberInt(2), expected:NumberInt(0),
                                onHand:NumberInt(7), schemaVersion:NumberInt(1)}});
        for (const [order, line, requested, reserved, date] of {json.dumps([
            [due_first, first_line, 3, 3, "2030-02-01"], [due_later, later_line, 4, 2, "2030-03-01"]])}) {{
            dbi.reservations.insertOne({{_id:{{...{json.dumps(scope)}, orderId:order, lineId:line}},
                stock:{json.dumps(stock)}, requested:NumberInt(requested), reserved:NumberInt(reserved),
                outstanding:NumberInt(requested - reserved), schemaVersion:NumberInt(1), createdAt:new Date(),
                actor:"inventory.sales-order", sourceEventId:"{uuid4()}", salesRevision:NumberInt(1)}});
            dbi.sales_orders.insertOne({{_id:{{...{json.dumps(scope)}, orderId:order}}, deliveryDate:date}});
        }}
    """)

    def state():
        return mongo(db + """print(EJSON.stringify(["balances", "reservations", "stock_corrections"].map(
            name => dbi[name].find().sort({_id:1}).toArray()), {relaxed:false}));""")

    def held(line):
        row = mongo(db + f'print(EJSON.stringify(dbi.reservations.findOne({{"_id.lineId":"{line}"}})))')
        row = json.loads(row)
        return row["reserved"], row["outstanding"]

    with TemporaryDirectory() as directory:
        identity.DIRECTORY = Path(directory) / "identity"
        identity.KEY = identity.DIRECTORY / "issuer-test.key"
        identity.AUDIENCE = "erp4us-inventory-stock-correction-test"
        identity.initialize()
        policy_path = identity.DIRECTORY / "identity-policy.json"
        policy = json.loads(policy_path.read_text())
        for subject, permissions in (("synthetic-writer", [READ, CORRECT]), ("synthetic-reader", [READ])):
            policy["principals"][subject] = {"actor_id": str(uuid4()), "grants": [
                {"tenant_id": identity.TENANT, "organization_id": identity.ORGANIZATION,
                 "permissions": permissions}]}
        policy_path.write_text(json.dumps(policy))
        env = env | {
            "ERP4US_IDENTITY_POLICY": str(policy_path),
            "ERP4US_ISSUER_JWKS": str(identity.DIRECTORY / "issuer-jwks.json"),
            "INVENTORY_TENANT_ID": identity.TENANT,
            "INVENTORY_ORGANIZATION_ID": identity.ORGANIZATION,
            "INVENTORY_WAREHOUSE_ID": warehouse,
        }
        with inventory_http(inventory, env) as port:
            def correct(counted, status, *, expected=None, command_id=None, sku="CORR-1", **options):
                body = {"command_id": command_id or str(uuid4()), "sku": sku, "product_revision": "A",
                        "counted": each(counted), "reason": "Counted on the shelf"}
                if expected is not None:
                    body["expected"] = each(expected)
                return request(port, "/stock-corrections", status, method="POST", body=body, **options)[1]

            before = state()
            # "We only have one left": the preview names the orders that lose reserved pieces,
            # the one due last first. It writes nothing.
            preview = request(port, "/stock-corrections/preview?sku=CORR-1&product_revision=A&counted=1", 200,
                              subject="synthetic-reader")[1]
            assert (preview["expected"], preview["counted"], preview["difference"], preview["available"]) == (
                each(7), each(1), each(-6), each(0)), preview
            assert preview["warehouse_id"] == warehouse and preview["allocations"] == []
            assert [(row["sales_order_id"], row["quantity"], row["delivery_date"]) for row in preview["withdrawals"]] == [
                (due_later, each(2), "2030-03-01"), (due_first, each(2), "2030-02-01")]
            for query in ("sku=CORR-1&counted=-1", "sku=CORR-1&counted=1.5", "sku=bad%20sku&counted=1", "sku=CORR-1"):
                request(port, "/stock-corrections/preview?" + query, 400)
            request(port, "/stock-corrections/preview?sku=CORR-1&counted=1", 401, subject=None)
            correct(5, 401, subject=None)
            correct(5, 403, subject="synthetic-reader")
            correct(5, 403, organization=identity.OTHER_ORGANIZATION)
            # The stock moved since the person looked: refused rather than booked silently.
            correct(5, 409, expected=6)
            assert state() == before, "Previews and refused corrections changed Inventory state"

            # Two pieces broke: free stock covers them; no order loses anything.
            command_id = str(uuid4())
            broken = correct(5, 201, expected=7, command_id=command_id)
            assert (broken["difference"], broken["available"], broken["allocations"], broken["withdrawals"]) == (
                each(-2), each(0), [], []), broken
            assert broken["reason"] == "Counted on the shelf" and broken["sku"] == "CORR-1"
            assert correct(5, 200, expected=7, command_id=command_id) == broken
            correct(4, 409, expected=7, command_id=command_id)
            correct(5, 422)

            # One more is missing: the order due last gives one reserved piece back and waits again.
            lost = correct(4, 201)
            assert [(row["sales_order_id"], row["line_id"], row["quantity"]) for row in lost["withdrawals"]] == [
                (due_later, later_line, each(1))], lost
            assert held(first_line) == (3, 0) and held(later_line) == (1, 3)

            # Five found: the waiting order gets three, two stay free.
            found = correct(9, 201)
            assert (found["expected"], found["difference"], found["available"]) == (each(4), each(5), each(2))
            assert [(row["sales_order_id"], row["quantity"]) for row in found["allocations"]] == [
                (due_later, each(3))], found
            assert held(later_line) == (4, 0)

            # Opening stock: the first count of an article nobody kept yet.
            opening = correct(12, 201, sku="CORR-NEW")
            assert (opening["expected"], opening["difference"], opening["available"]) == (
                each(0), each(12), each(12)), opening
            new_stock = dict(stock, catalogSku="CORR-NEW")
            assert mongo(db + f'print(dbi.balances.findOne({{_id:{json.dumps(new_stock)}}}).onHand)') == "12"

            listed = request(port, "/stock-corrections?sku=CORR-1", 200, subject="synthetic-reader")[1]["items"]
            assert [row["correction_id"] for row in listed] == [
                found["correction_id"], lost["correction_id"], broken["correction_id"]], listed
            # One movement per booked correction, nothing else.
            assert mongo(db + "print(dbi.stock_corrections.countDocuments({}))") == "4"
            assert mongo(db + f'print(dbi.balances.findOne({{_id:{json.dumps(stock)}}}).onHand)') == "9"
    print("Inventory stock corrections: preview, guarded command, reserved pieces and opening stock passed")
