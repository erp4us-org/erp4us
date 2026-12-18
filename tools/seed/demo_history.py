"""A few months of business for the machine-builder demo, through the owners' public APIs.

seed_master_data.py calls this after the master data and the opening stock when it has the
Sales, Inventory and Procurement URLs. Everything is derived from the profile's fixed data, so
every run produces the same records; dates are relative to the day of the run. The services stamp
their own times, so the history shows in states and dates the commands take (delivery dates,
supplier confirmations, payment dates, validity), not in back-dated records.
"""
from datetime import date, datetime, time as clock, timedelta, timezone
from decimal import ROUND_HALF_UP, Decimal
from hashlib import sha256
import time
from urllib.parse import urlencode
from uuid import NAMESPACE_URL, uuid5
from xml.sax.saxutils import escape

PROFILE = "machine-builder"
EACH = "EA"
# Rising and falling purchase prices, relative to the article's price, for successive orders.
PRICE_STEPS = ([Decimal("0.91"), Decimal("0.95"), Decimal("1"), Decimal("1.06")],
               [Decimal("1.09"), Decimal("1.04"), Decimal("1"), Decimal("0.94")])
SALES_PRICE_CHANGES = (Decimal("1.04"), Decimal("1.035"), Decimal("0.97"), Decimal("1.05"), Decimal("1.02"))


class HistoryError(Exception):
    pass


def each(value):
    return {"value": str(value), "unit": EACH}


def hours(value):
    return {"value": str(value), "unit": "H"}


def cents(value):
    return format(Decimal(value).quantize(Decimal("0.01"), rounding=ROUND_HALF_UP), "f")


def canonical(value):
    """A unit price as canonical decimal text: at most two decimals, no trailing zeros."""
    text = cents(value)
    return text.rstrip("0").rstrip(".") if "." in text else text


def eventually(check, what, timeout=120):
    deadline = time.monotonic() + timeout
    delay = 0.25
    while True:
        result = check()
        if result:
            return result
        if time.monotonic() > deadline:
            raise HistoryError(f"timed out waiting for {what}")
        time.sleep(delay)
        delay = min(delay * 1.5, 2)


def pdf(title, lines):
    """A small, structurally valid synthetic PDF with one page of text."""
    text = " ".join(f"({line}) Tj T*" for line in [title, *lines])
    stream = f"BT /F1 11 Tf 14 TL 56 780 Td {text} ET".encode()
    objects = [b"<< /Type /Catalog /Pages 2 0 R >>",
               b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>",
               b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 595 842] /Contents 4 0 R "
               b"/Resources << /Font << /F1 5 0 R >> >> >>",
               b"<< /Length %d >>\nstream\n" % len(stream) + stream + b"\nendstream",
               b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>"]
    out, offsets = b"%PDF-1.4\n", []
    for number, body in enumerate(objects, start=1):
        offsets.append(len(out))
        out += b"%d 0 obj\n" % number + body + b"\nendobj\n"
    table = len(out)
    out += b"xref\n0 %d\n0000000000 65535 f \n" % (len(objects) + 1)
    out += b"".join(b"%010d 00000 n \n" % offset for offset in offsets)
    out += b"trailer\n<< /Size %d /Root 1 0 R >>\nstartxref\n%d\n%%%%EOF\n" % (len(objects) + 1, table)
    return out


def e_invoice(syntax, number, issued, due, seller, order_number, lines):
    """A small synthetic e-invoice, CII or UBL, with 19% VAT. `lines` are (sku, name, quantity, price, price basis)."""
    nets = [Decimal(cents(Decimal(quantity) * Decimal(price) / Decimal(basis))) for _, _, quantity, price, basis in lines]
    net = sum(nets, Decimal(0))
    vat = Decimal(cents(net * Decimal("0.19")))
    gross = net + vat
    seller = escape(seller)
    if syntax == "cii":
        items = "".join(
            f"<ram:IncludedSupplyChainTradeLineItem><ram:AssociatedDocumentLineDocument><ram:LineID>{n}</ram:LineID>"
            f"</ram:AssociatedDocumentLineDocument><ram:SpecifiedTradeProduct><ram:BuyerAssignedID>{escape(sku)}"
            f"</ram:BuyerAssignedID><ram:Name>{escape(name)}</ram:Name></ram:SpecifiedTradeProduct>"
            f"<ram:SpecifiedLineTradeAgreement><ram:NetPriceProductTradePrice><ram:ChargeAmount>{price}</ram:ChargeAmount>"
            f"<ram:BasisQuantity unitCode=\"H87\">{basis}</ram:BasisQuantity>"
            f"</ram:NetPriceProductTradePrice></ram:SpecifiedLineTradeAgreement><ram:SpecifiedLineTradeDelivery>"
            f"<ram:BilledQuantity unitCode=\"H87\">{quantity}</ram:BilledQuantity></ram:SpecifiedLineTradeDelivery>"
            f"<ram:SpecifiedLineTradeSettlement><ram:ApplicableTradeTax><ram:TypeCode>VAT</ram:TypeCode>"
            f"<ram:CategoryCode>S</ram:CategoryCode><ram:RateApplicablePercent>19</ram:RateApplicablePercent>"
            f"</ram:ApplicableTradeTax><ram:SpecifiedTradeSettlementLineMonetarySummation><ram:LineTotalAmount>"
            f"{line_net}</ram:LineTotalAmount></ram:SpecifiedTradeSettlementLineMonetarySummation>"
            f"</ram:SpecifiedLineTradeSettlement></ram:IncludedSupplyChainTradeLineItem>"
            for n, ((sku, name, quantity, price, basis), line_net) in enumerate(zip(lines, nets), 1))
        day = lambda value: value.replace("-", "")
        return (
            '<?xml version="1.0" encoding="UTF-8"?>'
            '<rsm:CrossIndustryInvoice xmlns:rsm="urn:un:unece:uncefact:data:standard:CrossIndustryInvoice:100" '
            'xmlns:ram="urn:un:unece:uncefact:data:standard:ReusableAggregateBusinessInformationEntity:100" '
            'xmlns:udt="urn:un:unece:uncefact:data:standard:UnqualifiedDataType:100">'
            f"<rsm:ExchangedDocument><ram:ID>{number}</ram:ID><ram:TypeCode>380</ram:TypeCode><ram:IssueDateTime>"
            f'<udt:DateTimeString format="102">{day(issued)}</udt:DateTimeString></ram:IssueDateTime></rsm:ExchangedDocument>'
            f"<rsm:SupplyChainTradeTransaction>{items}<ram:ApplicableHeaderTradeAgreement><ram:SellerTradeParty>"
            f"<ram:Name>{seller}</ram:Name></ram:SellerTradeParty><ram:BuyerOrderReferencedDocument>"
            f"<ram:IssuerAssignedID>{order_number}</ram:IssuerAssignedID></ram:BuyerOrderReferencedDocument>"
            "</ram:ApplicableHeaderTradeAgreement><ram:ApplicableHeaderTradeDelivery/>"
            "<ram:ApplicableHeaderTradeSettlement><ram:InvoiceCurrencyCode>EUR</ram:InvoiceCurrencyCode>"
            f"<ram:ApplicableTradeTax><ram:CalculatedAmount>{vat}</ram:CalculatedAmount><ram:TypeCode>VAT</ram:TypeCode>"
            f"<ram:BasisAmount>{net}</ram:BasisAmount><ram:CategoryCode>S</ram:CategoryCode>"
            "<ram:RateApplicablePercent>19</ram:RateApplicablePercent></ram:ApplicableTradeTax>"
            "<ram:SpecifiedTradePaymentTerms><ram:Description>#SKONTO#TAGE=10#PROZENT=2.00#</ram:Description>"
            f'<ram:DueDateDateTime><udt:DateTimeString format="102">{day(due)}</udt:DateTimeString></ram:DueDateDateTime>'
            "</ram:SpecifiedTradePaymentTerms><ram:SpecifiedTradeSettlementHeaderMonetarySummation>"
            f"<ram:LineTotalAmount>{net}</ram:LineTotalAmount><ram:TaxBasisTotalAmount>{net}</ram:TaxBasisTotalAmount>"
            f'<ram:TaxTotalAmount currencyID="EUR">{vat}</ram:TaxTotalAmount><ram:GrandTotalAmount>{gross}'
            f"</ram:GrandTotalAmount><ram:DuePayableAmount>{gross}</ram:DuePayableAmount>"
            "</ram:SpecifiedTradeSettlementHeaderMonetarySummation></ram:ApplicableHeaderTradeSettlement>"
            "</rsm:SupplyChainTradeTransaction></rsm:CrossIndustryInvoice>").encode()
    amount = lambda value: f'currencyID="EUR">{value}'
    items = "".join(
        f"<cac:InvoiceLine><cbc:ID>{n}</cbc:ID><cbc:InvoicedQuantity unitCode=\"H87\">{quantity}</cbc:InvoicedQuantity>"
        f"<cbc:LineExtensionAmount {amount(line_net)}</cbc:LineExtensionAmount><cac:Item><cbc:Name>{escape(name)}</cbc:Name>"
        f"<cac:BuyersItemIdentification><cbc:ID>{escape(sku)}</cbc:ID></cac:BuyersItemIdentification>"
        "<cac:ClassifiedTaxCategory><cbc:ID>S</cbc:ID><cbc:Percent>19</cbc:Percent><cac:TaxScheme><cbc:ID>VAT</cbc:ID>"
        f"</cac:TaxScheme></cac:ClassifiedTaxCategory></cac:Item><cac:Price><cbc:PriceAmount {amount(price)}"
        f"</cbc:PriceAmount><cbc:BaseQuantity unitCode=\"H87\">{basis}</cbc:BaseQuantity></cac:Price></cac:InvoiceLine>"
        for n, ((sku, name, quantity, price, basis), line_net) in enumerate(zip(lines, nets), 1))
    return (
        '<?xml version="1.0" encoding="UTF-8"?>'
        '<Invoice xmlns="urn:oasis:names:specification:ubl:schema:xsd:Invoice-2" '
        'xmlns:cac="urn:oasis:names:specification:ubl:schema:xsd:CommonAggregateComponents-2" '
        'xmlns:cbc="urn:oasis:names:specification:ubl:schema:xsd:CommonBasicComponents-2">'
        f"<cbc:ID>{number}</cbc:ID><cbc:IssueDate>{issued}</cbc:IssueDate><cbc:DueDate>{due}</cbc:DueDate>"
        "<cbc:InvoiceTypeCode>380</cbc:InvoiceTypeCode><cbc:DocumentCurrencyCode>EUR</cbc:DocumentCurrencyCode>"
        f"<cac:OrderReference><cbc:ID>{order_number}</cbc:ID></cac:OrderReference>"
        f"<cac:AccountingSupplierParty><cac:Party><cac:PartyLegalEntity><cbc:RegistrationName>{seller}"
        "</cbc:RegistrationName></cac:PartyLegalEntity></cac:Party></cac:AccountingSupplierParty>"
        f"<cac:TaxTotal><cbc:TaxAmount {amount(vat)}</cbc:TaxAmount><cac:TaxSubtotal><cbc:TaxableAmount {amount(net)}"
        f"</cbc:TaxableAmount><cbc:TaxAmount {amount(vat)}</cbc:TaxAmount><cac:TaxCategory><cbc:ID>S</cbc:ID>"
        "<cbc:Percent>19</cbc:Percent><cac:TaxScheme><cbc:ID>VAT</cbc:ID></cac:TaxScheme></cac:TaxCategory>"
        "</cac:TaxSubtotal></cac:TaxTotal>"
        f"<cac:LegalMonetaryTotal><cbc:LineExtensionAmount {amount(net)}</cbc:LineExtensionAmount>"
        f"<cbc:TaxExclusiveAmount {amount(net)}</cbc:TaxExclusiveAmount><cbc:TaxInclusiveAmount {amount(gross)}"
        f"</cbc:TaxInclusiveAmount><cbc:PayableAmount {amount(gross)}</cbc:PayableAmount></cac:LegalMonetaryTotal>"
        f"{items}</Invoice>").encode()


def plan(data, stock):
    """Which articles and partners play which part. Pure: the same data gives the same plan."""
    partners = {p["code"]: p for p in data["partners"]}
    eur = lambda code: partners[code]["profile"]["currency"] == "EUR"
    suppliers = sorted(code for code, p in partners.items() if "supplier" in p["roles"] and eur(code))
    customers = sorted(code for code, p in partners.items() if "customer" in p["roles"] and eur(code))

    def usable(kind):
        return [a["sku"] for a in data["articles"] if a["kind"] == kind
                and a["sales_price"]["per"]["value"] == "1"
                and a.get("preferred_supplier", {}).get("supplier") in suppliers]

    spares, parts = usable("spare_part"), usable("bought_in_part")
    machines = [a["sku"] for a in data["articles"] if a["kind"] == "machine"][:6]
    services = [a["sku"] for a in data["articles"] if a["kind"] == "service"]
    if len(spares) < 9 or len(parts) < 22 or len(machines) < 6 or len(customers) < 12 or not suppliers:
        raise HistoryError("the profile has too few articles or partners for the demo history")
    machine_supplier = next((code for code in suppliers if partners[code]["category"] == "structural"),
                            suppliers[0])
    result = {
        "machines": machines, "services": services, "customers": customers,
        "machine_supplier": machine_supplier,
        "order_spares": spares[:6], "order_parts": parts[:4],
        "price_parts": spares[6:9] + parts[4:7],
        "state_parts": parts[7:12],
        "minimum_above": parts[12:17], "minimum_below": parts[17:22],
        "versioned": spares[6],
    }
    # Enough stock for the orders, some for the bins and the versions, little below the minimum.
    extra = {sku: 30 for sku in result["order_spares"]}
    extra.update({sku: 400 for sku in result["order_parts"]})
    extra.update({sku: 80 for sku in result["minimum_above"]})
    extra.update({sku: 3 for sku in result["minimum_below"]})
    extra[result["versioned"]] = 12
    stock.update(extra)
    return result


class History:
    def __init__(self, clients, data, partner_ids, today=None):
        self.master, self.sales = clients["master"], clients["sales"]
        self.inventory, self.procurement = clients["inventory"], clients["procurement"]
        self.documents = clients.get("documents")
        self.data, self.ids = data, partner_ids
        self.articles = {a["sku"]: a for a in data["articles"]}
        self.today = today or datetime.now(timezone.utc).date()
        self.counts = {}

    # -- helpers ---------------------------------------------------------------------------------
    def uuid(self, kind, key):
        return str(uuid5(NAMESPACE_URL, f"https://erp4us.org/seed/{PROFILE}/history/{kind}/{key}"))

    def count(self, key, by=1):
        self.counts[key] = self.counts.get(key, 0) + by

    def day(self, offset):
        return (self.today + timedelta(days=offset)).isoformat()

    def article(self, sku):
        return self.master.call("GET", f"/v1/articles:find-by-sku?{urlencode({'sku': sku})}")[1]

    def set_commercial(self, sku, **changes):
        article = self.article(sku)
        stored = article.get("commercial") or {}
        facts = {key: stored[key] for key in ("kind", "sales_price", "purchase_price", "preferred_supplier",
                                              "minimum_stock", "serial_numbered") if key in stored}
        facts.update(changes)
        self.master.call("POST", f"/v1/articles/{article['id']}/set-commercial",
                         {"expected_revision": article["revision"], **facts})

    def scaled(self, price, factor):
        return {**price, "amount": canonical(Decimal(price["amount"]) * factor)}

    # -- master data -----------------------------------------------------------------------------
    def master_data(self, roles):
        supplier = {"partner_id": self.ids[roles["machine_supplier"]], "lead_time_days": 35}
        for sku in roles["machines"]:
            self.set_commercial(sku, preferred_supplier=supplier, serial_numbered=True)
        for sku in roles["minimum_above"] + roles["minimum_below"]:
            self.set_commercial(sku, minimum_stock=each(20))
        self.count("articles_with_minimum_stock", len(roles["minimum_above"] + roles["minimum_below"]))

    def release_version(self, sku, reason):
        article = self.article(sku)
        versions = f"/v1/articles/{article['id']}/versions"
        _, draft = self.master.call("POST", versions, {"reason": reason}, expect=(201,))
        _, released = self.master.call("POST", f"{versions}/{draft['id']}/release",
                                       {"expected_revision": draft["revision"], "replaces_previous": True})
        self.count("versions_released")
        return released

    def change_sales_prices(self, skus):
        for sku, factor in zip(skus, SALES_PRICE_CHANGES):
            self.set_commercial(sku, sales_price=self.scaled(self.articles[sku]["sales_price"], factor))
            self.count("sales_prices_changed")

    # -- inventory -------------------------------------------------------------------------------
    def stock_versions(self):
        """The imported opening stock becomes v1.0 of each article, so purchases can be received."""
        after = None
        for page in range(100):
            command = {"command_id": self.uuid("stock-versions", page)}
            if after:
                command["after_sku"] = after
            _, outcome = self.inventory.call("POST", "/v1/inventory/stock-versions/migrate", command)
            self.count("stock_versions_assigned", outcome["balances"])
            if outcome["unresolved"]:
                self.count("stock_without_version", len(outcome["unresolved"]))
            after = outcome["next_after_sku"]
            if after is None:
                return

    def bins(self, skus):
        """Six bins in the warehouse and part of the free stock of some articles put away there."""
        warehouse = self.inventory.call("GET", "/v1/inventory/warehouses?limit=1")[1]["rows"][0]
        path = f"/v1/inventory/warehouses/{warehouse['id']}"
        revision = warehouse["revision"]
        locations = []
        for code, name in (("A-01", "Shelf A, level 1"), ("A-02", "Shelf A, level 2"), ("A-03", "Shelf A, level 3"),
                           ("B-01", "Shelf B, level 1"), ("B-02", "Shelf B, level 2"), ("C-01", "Floor space C")):
            _, location = self.inventory.call("POST", f"{path}/locations",
                                              {"expected_revision": revision, "code": code, "name": name},
                                              expect=(201,))
            revision = location["warehouse_revision"]
            locations.append(location["id"])
        for index, (sku, quantity) in enumerate(skus):
            self.inventory.call("POST", f"{path}/stock-placements", {
                "movement_id": self.uuid("placement", sku), "location_id": locations[index % len(locations)],
                "expected_revision": revision, "sku": sku, "direction": "put_away",
                "quantity": str(quantity)}, expect=(200, 201))
        self.count("bins", len(locations))
        self.count("bin_placements", len(skus))

    # -- procurement -----------------------------------------------------------------------------
    def purchase_order(self, purchase_order_id):
        return self.procurement.call("GET", f"/v1/procurement/order-purchase-orders/{purchase_order_id}")[1]

    def stated_order(self, key, supplier, lines):
        _, order = self.procurement.call("POST", "/v1/procurement/order-purchase-orders", {
            "command_id": self.uuid("purchase", key), "supplier_id": self.ids[supplier],
            "lines": lines}, expect=(201,))
        self.count("purchase_orders")
        return order

    def issue(self, order, key):
        _, issued = self.procurement.call(
            "POST", f"/v1/procurement/order-purchase-orders/{order['purchase_order_id']}/issue",
            {"command_id": self.uuid("issue", key), "expected_revision": order["revision"]})
        return issued

    def confirm(self, order, key, days):
        current = self.purchase_order(order["purchase_order_id"])
        _, confirmed = self.procurement.call(
            "POST", f"/v1/procurement/order-purchase-orders/{order['purchase_order_id']}/supplier-confirmation",
            {"command_id": self.uuid("confirm", key), "expected_revision": current["revision"],
             "delivery_date": self.day(days), "supplier_reference": f"AB-{70000 + len(key) * 97 + days * 13}"})
        self.count("purchase_orders_confirmed")
        return confirmed

    def receive(self, order, key, quantities=None):
        """Book goods against an issued order once Inventory knows it; all of every line by default."""
        path = f"/v1/inventory/purchase-orders/{order['purchase_order_id']}/receipts"
        eventually(lambda: self.inventory.call("GET", path, expect=(200, 404))[0] == 200,
                   f"purchase order {order['purchase_order_id']} in Inventory")
        lines = [{"line_id": line["line_id"],
                  "quantity": each((quantities or {}).get(line["sku"], line["quantity"]["value"]))}
                 for line in order["lines"]]
        self.inventory.call("POST", path, {"command_id": self.uuid("receipt", key), "lines": lines},
                            expect=(201,))
        self.count("goods_receipts")

    def price_history(self, roles):
        """Four purchases of each article in turn, some prices rising and some falling. The last
        purchase of the versioned article already orders its new version."""
        by_supplier = {}
        for sku in roles["price_parts"]:
            by_supplier.setdefault(self.articles[sku]["preferred_supplier"]["supplier"], []).append(sku)
        last = {}
        for step in range(len(PRICE_STEPS[0])):
            if step == len(PRICE_STEPS[0]) - 1:
                self.release_version(roles["versioned"], "Hardened shaft, same fit")
            orders = []
            for supplier, skus in sorted(by_supplier.items()):
                lines = []
                for sku in skus:
                    factors = PRICE_STEPS[roles["price_parts"].index(sku) % 2]
                    price = self.scaled(self.articles[sku]["purchase_price"], factors[step])
                    last[sku] = price
                    lines.append({"sku": sku, "quantity": each(10 + 5 * step), "unit_price": price})
                key = f"price-{step}-{supplier}"
                orders.append((key, self.issue(self.stated_order(key, supplier, lines), key)))
            for key, order in orders:
                self.receive(order, key)
        self.last_purchases = [order for _, order in orders]
        for sku, price in last.items():
            self.set_commercial(sku, purchase_price=price)
        self.count("price_history_articles", len(last))

    def purchase_states(self, roles):
        """Stock purchases in each open state: draft, unconfirmed, confirmed, overdue, partly received."""
        states = ("draft", "unconfirmed", "confirmed", "overdue", "partly_received")
        for state, sku in zip(states, roles["state_parts"]):
            supplier = self.articles[sku]["preferred_supplier"]["supplier"]
            key = f"state-{state}"
            order = self.stated_order(key, supplier, [{"sku": sku, "quantity": each(30)}])
            if state == "draft":
                continue
            order = self.issue(order, key)
            if state in ("confirmed", "partly_received"):
                self.confirm(order, key, 12 if state == "confirmed" else 3)
            elif state == "overdue":
                self.confirm(order, key, -4)
            if state == "partly_received":
                self.receive(order, key, {sku: 10})

    # -- sales -----------------------------------------------------------------------------------
    def quotation(self, key, customer, lines, valid_days=30, decision=None):
        quotation_id = self.uuid("quotation", key)
        offer = {"customer_id": self.ids[customer], "lines": lines}
        _, current = self.sales.call("POST", "/v1/sales/quotations", {"id": quotation_id, "offer": offer},
                                     expect=(201,))
        self.count("quotations")
        if decision == "draft":
            return current
        valid_until = datetime.combine(self.today + timedelta(days=valid_days), clock(16), timezone.utc)
        path = f"/v1/sales/quotations/{quotation_id}"
        _, current = self.sales.call("POST", f"{path}/issue", {"expected_revision": current["revision"],
                                                               "valid_until": valid_until.isoformat()})
        if decision in ("accept", "decline"):
            _, current = self.sales.call("POST", f"{path}/{decision}", {"expected_revision": current["revision"]})
        return current

    def order(self, key, customer, lines, delivery_days):
        quotation = self.quotation(key, customer, lines, decision="accept")
        order_id = self.uuid("order", key)
        path = f"/v1/sales/quotations/{quotation['id']}/conversion"
        self.sales.call("POST", path, {"command_id": self.uuid("conversion", key),
                                       "expected_revision": quotation["revision"], "order_id": order_id,
                                       "delivery_date": self.day(delivery_days)}, expect=(201,))
        _, order = self.sales.call("POST", f"/v1/sales/orders/{order_id}/confirmation",
                                   {"command_id": self.uuid("confirmation", key), "expected_revision": 1})
        self.count("sales_orders")
        return order

    def sales_order(self, order_id):
        return self.sales.call("GET", f"/v1/sales/orders/{order_id}")[1]

    def availability(self, order):
        goods = {line["sku"] for line in order["lines"] if line["quantity"]["unit"] == EACH}

        def known():
            status, body = self.procurement.call(
                "GET", f"/v1/procurement/sales-orders/{order['id']}/availability", expect=(200, 404, 409))
            return status == 200 and goods <= {part["sku"] for part in body["parts"]}
        eventually(known, f"stock reserved for order {order['id']}")

    def buy_for(self, order, key):
        _, created = self.procurement.call("POST", f"/v1/procurement/sales-orders/{order['id']}/purchase-orders",
                                           {"command_id": self.uuid("order-purchase", key)}, expect=(201,))
        if created["unresolved"]:
            raise HistoryError(f"order {key}: no supplier for {created['unresolved']}")
        self.count("purchase_orders", len(created["purchase_orders"]))
        return [self.issue(draft, f"{key}-{index}") for index, draft in enumerate(created["purchase_orders"])]

    def shippable(self, order_id):
        return self.inventory.call("GET", f"/v1/inventory/sales-orders/{order_id}/shipments")[1]

    def ship(self, order, key, skus, serials=None, units=None):
        """Ship all of the named articles once they are ready; serial numbers for serial-numbered lines."""
        by_sku = {line["sku"]: line["id"] for line in order["lines"]}
        wanted = {by_sku[sku]: quantity for sku, quantity in skus.items()}

        def ready():
            lines = {line["line_id"]: line for line in self.shippable(order["id"])["lines"]}
            return all(line in lines and int(lines[line]["ready"]["value"]) >= quantity
                       for line, quantity in wanted.items())
        eventually(ready, f"goods ready for order {key}")
        lines = []
        for sku, quantity in skus.items():
            line = {"line_id": by_sku[sku], "quantity": each(quantity)}
            if serials and sku in serials:
                line["serial_numbers"] = serials[sku]
            if units and sku in units:
                line["serials"] = units[sku]
            lines.append(line)
        shipment_id = self.uuid("shipment", key)
        _, shipment = self.inventory.call("POST", f"/v1/inventory/sales-orders/{order['id']}/shipments",
                                          {"command_id": shipment_id, "lines": lines}, expect=(201,))
        self.count("shipments")
        self.count("delivered_units", sum(len(numbers) for numbers in [*(serials or {}).values(),
                                                                       *(units or {}).values()]))
        return shipment_id

    def invoice(self, order, key, shipment_ids, payment_days=30):
        def recorded():
            current = self.sales_order(order["id"])
            done = {s["shipment_id"] for s in (current.get("fulfillment") or {}).get("shipments", [])}
            return current if set(shipment_ids) <= done else None
        current = eventually(recorded, f"shipments of order {key} in Sales")
        billed = set()
        for shipment in current["fulfillment"]["shipments"]:
            if shipment["shipment_id"] in shipment_ids:
                billed.update(line["line_id"] for line in shipment["lines"])
        _, invoice = self.sales.call("POST", f"/v1/sales/orders/{order['id']}/invoices", {
            "command_id": self.uuid("invoice", key), "expected_revision": current["revision"],
            "shipment_ids": shipment_ids, "payment_days": payment_days,
            "vat_rates": [{"line_id": line, "percent": "19"} for line in sorted(billed)]}, expect=(201,))
        self.count("invoices")
        return invoice

    def pay(self, invoice, key, amount, days_ago, reference):
        self.sales.call("POST", f"/v1/sales/invoices/{invoice['id']}/payments", {
            "command_id": self.uuid("payment", key), "amount": {"amount": amount, "currency": "EUR"},
            "payment_date": self.day(-days_ago), "reference": reference})
        self.count("payments")

    def sales_history(self, roles):
        m, sp, pt = roles["machines"], roles["order_spares"], roles["order_parts"]
        srv, customers = roles["services"], roles["customers"]
        # Quotations that did not become orders: two expire within a week, two were lost, one is a draft.
        self.quotation("expiring-1", customers[2], [{"sku": m[3], "quantity": each(1)},
                                                     {"sku": sp[3], "quantity": each(2)}], valid_days=3)
        self.quotation("expiring-2", customers[3], [{"sku": pt[1], "quantity": each(50)},
                                                     {"sku": srv[0], "quantity": hours(4)}], valid_days=6)
        self.quotation("lost-1", customers[4], [{"sku": m[2], "quantity": each(1)}], decision="decline")
        self.quotation("lost-2", customers[5], [{"sku": sp[4], "quantity": each(5)}], decision="decline")
        self.quotation("draft-1", customers[6], [{"sku": pt[2], "quantity": each(100)}], decision="draft")
        self.count("quotations_open", 2)
        self.count("quotations_lost", 2)

        orders = {
            "waiting": (customers[7], [(m[1], 1), (sp[0], 2), (srv[2], hours(6))], 28),
            "overdue-supply": (customers[8], [(m[2], 1)], 10),
            "partly-shipped": (customers[9], [(sp[1], 4), (pt[0], 50), (m[3], 1)], 21),
            "shipped": (customers[10], [(sp[2], 3), (pt[1], 20)], 7),
            "paid": (customers[0], [(m[0], 1), (sp[0], 2), (srv[1], hours(8))], 5),
            "partly-paid": (customers[11], [(m[4], 2), (pt[2], 100)], 12),
            "billed-in-part": (customers[1], [(sp[5], 6), (m[5], 1)], 30),
        }
        created = {}
        for key, (customer, lines, days) in orders.items():
            body = [{"sku": sku, "quantity": quantity if isinstance(quantity, dict) else each(quantity)}
                    for sku, quantity in lines]
            created[key] = self.order(key, customer, body, days)
        for order in created.values():
            self.availability(order)
        bought = {key: self.buy_for(created[key], key)
                  for key in ("waiting", "overdue-supply", "partly-shipped", "paid", "partly-paid", "billed-in-part")}
        self.confirm(bought["overdue-supply"][0], "overdue-supply", -6)
        for key in ("partly-shipped", "billed-in-part"):
            self.confirm(bought[key][0], key, 14)
        for key in ("paid", "partly-paid"):
            for index, order in enumerate(bought[key]):
                self.receive(order, f"{key}-{index}")

        year = self.today.year
        serial = lambda n: f"PS-{year}-{n:04d}"
        self.ship(created["partly-shipped"], "partly-shipped", {sp[1]: 4, pt[0]: 50})
        self.ship(created["shipped"], "shipped", {sp[2]: 3, pt[1]: 20})
        paid = self.ship(created["paid"], "paid", {m[0]: 1, sp[0]: 2}, {m[0]: [serial(1)]})
        # Each of these two machines has a numbered drive cabinet with a numbered drive inside.
        machine = self.article(m[4])["current_version"]["id"]
        units = [{"serial_number": serial(n), "version_id": machine,
                  "components": [self.part(sp[3], f"DC-{year}-{n:04d}", [self.part(sp[4], f"DR-{year}-{n:04d}")])]}
                 for n in (2, 3)]
        partly = self.ship(created["partly-paid"], "partly-paid", {m[4]: 2, pt[2]: 100}, units={m[4]: units})
        first = self.ship(created["billed-in-part"], "billed-in-part", {sp[5]: 6})

        invoice = self.invoice(created["paid"], "paid", [paid], payment_days=14)
        self.pay(invoice, "paid", invoice["total"]["amount"], 2, f"Transfer {invoice['invoice_number']}")
        invoice = self.invoice(created["partly-paid"], "partly-paid", [partly])
        self.pay(invoice, "partly-paid", cents(Decimal(invoice["total"]["amount"]) * Decimal("0.3")), 1,
                 f"Down payment {invoice['invoice_number']}")
        self.invoice(created["billed-in-part"], "billed-in-part", [first])
        self.count("invoices_paid")
        self.count("invoices_partly_paid")
        self.count("invoices_open")

        service = next(line for line in created["paid"]["lines"] if line["sku"] == srv[1])
        self.sales.call("POST", f"/v1/sales/orders/{created['paid']['id']}/service-lines/{service['id']}/done", {})
        self.retrofit(serial(1), sp[0])
        self.service(serial(2), sp[3], sp[4])
        return created

    def retrofit(self, serial_number, sku):
        _, table = self.inventory.call("POST", "/v1/assistant/tools/delivered_instances",
                                       {"serial_number": serial_number})
        if len(table["rows"]) != 1:
            raise HistoryError(f"delivered unit {serial_number} not found")
        instance = table["rows"][0]["instance_id"]
        self.inventory.call("POST", f"/v1/inventory/instances/{instance}/changes", {
            "command_id": self.uuid("service", serial_number), "expected_revision": 0, "kind": "retrofit",
            "reason": "Service visit: second drive belt fitted", "installed": [self.part(sku)]}, expect=(201,))
        self.count("service_entries")

    def part(self, sku, serial_number=None, inside=()):
        article = self.article(sku)
        part = {"article_id": article["id"], "version_id": article["current_version"]["id"], "quantity": each(1)}
        if serial_number:
            part["serial_number"] = serial_number
        if inside:
            part["components"] = list(inside)
        return part

    def service(self, serial_number, cabinet_sku, drive_sku):
        """An inspection, then the drive inside the cabinet is replaced by one with a new number."""
        _, table = self.inventory.call("POST", "/v1/assistant/tools/delivered_instances",
                                       {"serial_number": serial_number})
        changes = f"/v1/inventory/instances/{table['rows'][0]['instance_id']}/changes"
        year = self.today.year
        number = serial_number.rsplit("-", 1)[1]
        cabinet = self.part(cabinet_sku, f"DC-{year}-{number}")
        self.inventory.call("POST", changes, {
            "command_id": self.uuid("service", f"{serial_number}-inspection"), "expected_revision": 0,
            "kind": "inspection", "performed_on": self.day(0), "reason": "Annual inspection, no findings"},
            expect=(201,))
        fresh = {**cabinet, "components": [self.part(drive_sku, f"DR-{year}-9{number[1:]}")]}
        self.inventory.call("POST", changes, {
            "command_id": self.uuid("service", f"{serial_number}-drive"), "expected_revision": 1,
            "kind": "part_replaced", "performed_on": self.day(0),
            "reason": "Drive bearing noise; drive replaced", "removed": [cabinet], "installed": [fresh]},
            expect=(201,))
        self.count("service_entries", 2)

    # -- supplier invoices -----------------------------------------------------------------------
    def supplier_invoices(self):
        """Two suppliers invoice their last, fully received order: one at the ordered prices, one
        with a higher price on its first line, which the check lists as a deviation."""
        for index, purchase in enumerate(self.last_purchases[:2]):
            order = eventually(lambda: (lambda current: current if current["state"] == "received" else None)(
                self.purchase_order(purchase["purchase_order_id"])), "goods receipt in Procurement")
            lines = [(line["sku"], line["name"], line["quantity"]["value"],
                      cents(Decimal(line["unit_price"]["amount"]) * Decimal("1.05") + Decimal("0.01"))
                      if index == 1 and n == 0 else line["unit_price"]["amount"],
                      line["unit_price"]["per"]["value"])
                     for n, line in enumerate(order["lines"])]
            number = f"SI-{self.today.year}-{4711 + index}"
            data = e_invoice("cii" if index == 0 else "ubl", number, self.day(-1), self.day(29),
                             order["supplier"]["name"], order["purchase_order_number"], lines)
            query = urlencode({"file_name": f"{number}.xml"})
            self.procurement.call("POST", f"/v1/procurement/supplier-invoices?{query}", data,
                                  expect=(200, 201), content_type="application/xml")
            self.count("supplier_invoices")

    # -- documents -------------------------------------------------------------------------------
    def upload(self, key, title, name, data, references):
        declaration = {"command_id": self.uuid("document", key).replace("-", ""), "file_name": name,
                       "media_type": "application/pdf", "size_bytes": len(data),
                       "sha256": sha256(data).hexdigest(),
                       "document": {"title": title, "references": references}}
        _, staged = self.documents.call("POST", "/v1/documents/uploads", declaration, expect=(201,))
        self.documents.call("PUT", f"/v1/documents/uploads/{staged['upload_id']}/content", data,
                            content_type="application/pdf")
        self.documents.call("POST", f"/v1/documents/uploads/{staged['upload_id']}/finalize", expect=(201,))
        self.count("documents")

    def files(self, roles):
        for sku in roles["machines"][:3]:
            article = self.article(sku)
            self.upload(f"drawing-{sku}", f"Assembly drawing {sku}", f"{sku}-assembly-drawing.pdf",
                        pdf(f"Assembly drawing {sku}", [article["name"], "Synthetic demo drawing, not to scale"]),
                        [{"kind": "article", "id": article["id"]}])
        supplier = roles["machine_supplier"]
        self.upload(f"quotation-{supplier}", f"Supplier quotation {supplier}", f"{supplier}-quotation.pdf",
                    pdf(f"Quotation for frames and housings ({supplier})",
                        ["Synthetic demo document", "Prices per piece, delivery in 5 weeks"]),
                    [{"kind": "partner", "id": self.ids[supplier]}])

    # -- all -------------------------------------------------------------------------------------
    def marker(self):
        return self.uuid("order", "billed-in-part")

    def present(self):
        """"present", "absent" or "partial" (a run stopped half-way)."""
        if self.sales.call("GET", f"/v1/sales/orders/{self.marker()}", expect=(200, 404))[0] == 200:
            return "present"
        first = self.uuid("quotation", "expiring-1")
        if self.sales.call("GET", f"/v1/sales/quotations/{first}", expect=(200, 404))[0] == 200:
            return "partial"
        if self.procurement.call("GET", "/v1/procurement/order-purchase-orders?limit=1")[1]["items"]:
            return "partial"
        return "absent"

    def run(self, roles, placed):
        started = time.monotonic()
        self.master_data(roles)
        self.stock_versions()
        self.bins(placed)
        self.price_history(roles)
        self.purchase_states(roles)
        orders = self.sales_history(roles)
        self.release_version(roles["machines"][0], "Stronger mounting plate")
        self.change_sales_prices([roles["order_spares"][0], roles["order_spares"][1], roles["order_parts"][0],
                                  roles["machines"][0], roles["machines"][1]])
        try:
            # Supplier invoices are an extra: a company without the permission still gets the rest.
            self.supplier_invoices()
        except Exception as error:  # noqa: BLE001 - reported in the summary
            self.counts["supplier_invoices_error"] = str(error)[:300]
        if self.documents is not None:
            # The files are an extra: a Documents problem leaves the rest of the demo standing.
            try:
                self.files(roles)
            except Exception as error:  # noqa: BLE001 - reported in the summary
                self.counts["documents_error"] = str(error)[:300]
        self.counts["seconds"] = round(time.monotonic() - started, 1)
        return {"orders": {key: order["id"] for key, order in orders.items()}, **self.counts}
