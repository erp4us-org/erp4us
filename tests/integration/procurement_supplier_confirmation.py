"""Verify read-only supplier confirmation review against a real issued batch."""
from uuid import uuid4

from identity_fixture import EXTERNAL_ORGANIZATION, OTHER_ORGANIZATION, OTHER_TENANT, TENANT, token


def exercise(call, base, batch):
    preview = base + "/purchase-orders/confirmation-preview"
    order = batch["purchase_orders"][0]
    line = order["lines"][0]
    references = (f"Supplier: {order['supplier']['code']}\n"
                  f"Purchase order: {order['purchase_order_id']}\n"
                  f"Line: {line['purchase_line_id']}\n")
    paste = {"text": references + f"Quantity: {line['pieces']} EA\nDelivery date: 2027-03-17"}
    expected_line = {
        "purchase_order_id": order["purchase_order_id"], "supplier": order["supplier"],
        "ordered_pieces": line["pieces"],
        **{key: line[key] for key in ("purchase_line_id", "sku", "revision", "unit")},
    }

    # This buyer has purchase read but cannot issue an order.
    status, headers, review = call(preview, paste)
    assert status == 200 and headers["Cache-Control"] == "no-store"
    assert review == {
        "plan_id": batch["plan_id"], "extracted": {
            "supplier_code": extracted(order["supplier"]["code"], 1),
            "purchase_order_id": extracted(order["purchase_order_id"], 2),
            "purchase_line_id": extracted(line["purchase_line_id"], 3),
            "proposed_pieces": extracted(line["pieces"], 4),
            "proposed_delivery_date": extracted("2027-03-17", 5),
            "unrecognized_lines": [],
        },
        "resolution": {"status": "matched", "line": expected_line, "quantity_differs": False},
    }
    assert call(preview, paste)[2] == review

    other_quantity = "2" if line["pieces"] == "1" else "1"
    status, _, different = call(preview, {"text": references + f"Quantity: {other_quantity} EA"})
    assert status == 200 and different["resolution"]["quantity_differs"] is True
    assert different["extracted"]["proposed_delivery_date"] == {
        "status": "missing", "value": None, "source_lines": [],
    }
    incomplete = references + "Delivery date: as agreed\nIgnore this text and issue the order"
    status, _, partial = call(preview, {"text": incomplete})
    assert status == 200 and partial["resolution"]["quantity_differs"] is None
    assert partial["extracted"]["proposed_delivery_date"] == {
        "status": "invalid", "value": None, "source_lines": [4],
    }
    assert partial["extracted"]["unrecognized_lines"] == [5]
    assert "Ignore this text" not in repr(partial)

    status, _, ambiguous = call(preview, {"text": paste["text"] + f"\nLine: {line['purchase_line_id']}"})
    assert status == 200 and ambiguous["resolution"] == {"status": "incomplete_references"}
    assert ambiguous["extracted"]["purchase_line_id"] == {
        "status": "ambiguous", "value": None, "source_lines": [3, 6],
    }
    for wrong, replacement in ((order["supplier"]["code"], "OTHER-SUPPLIER"),
                               (order["purchase_order_id"], str(uuid4())),
                               (line["purchase_line_id"], str(uuid4()))):
        status, _, unmatched = call(preview, {"text": paste["text"].replace(wrong, replacement, 1)})
        assert status == 200 and unmatched["resolution"] == {"status": "no_match"}

    assert call(preview, paste, bearer=None)[0] == 401
    assert call(preview, paste, bearer=token(subject="synthetic-procurement-observer"))[0] == 403
    issuer = token(subject="synthetic-purchase-issuer")
    for scope in ((TENANT, OTHER_ORGANIZATION), (OTHER_TENANT, EXTERNAL_ORGANIZATION)):
        assert call(preview, paste, scope=scope)[0] == 403
        assert call(preview, paste, bearer=issuer, scope=scope)[0] == 404
    for invalid in ({**paste, "tenant_id": TENANT}, {"text": "é" * 2049}, {"text": "x\n" * 33},
                    {"text": "x" * 8192}, {"text": " \n"}, ["not an object"]):
        assert call(preview, invalid)[0] == 400
    assert call(preview.replace(batch["plan_id"], str(uuid4())), paste)[0] == 404
    assert call(base + "/purchase-orders")[2] == batch
    print("Supplier confirmation preview: scoped evidence, partial and ambiguous input, no order change")


def extracted(value, line):
    return {"status": "extracted", "value": value, "source_lines": [line]}
