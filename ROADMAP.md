# Roadmap

## Goal 1: a machine builder runs their business with erp4us

A small machine-building company sells machines and spare parts. It buys every part from suppliers
(no own production) and has at most one small warehouse. It can run the whole process in erp4us,
mostly by talking to the assistant:

**quotation → order → purchase → goods receipt → shipment**

| Step | What the user can do | State | Issues |
|---|---|---|---|
| 0. Clean foundation | Exact quantity and money types, one error format, no demo code in services | in progress: 109 `preview-*` feature sites remain in 27 service files; `ui/`, `crates/erpctl` and 10 root compose files are still in this repository | [#633](https://github.com/erp4us-org/erp4us/issues/633) [#634](https://github.com/erp4us-org/erp4us/issues/634) |
| 1. Master data | Customers, suppliers, articles with unit and price, sold from Master Data | done | [#636](https://github.com/erp4us-org/erp4us/issues/636) [#671](https://github.com/erp4us-org/erp4us/issues/671) |
| 2. Quotation | Quotation with several lines, price basis per N units | done | [#637](https://github.com/erp4us-org/erp4us/issues/637) [#673](https://github.com/erp4us-org/erp4us/issues/673) |
| 3. Order | Convert the quotation into an order and confirm it | done | [#638](https://github.com/erp4us-org/erp4us/issues/638) |
| 4. Purchase | See what is missing for an order, create purchase orders to suppliers | done | [#639](https://github.com/erp4us-org/erp4us/issues/639) |
| 5. Goods receipt | Book incoming goods and allocate them to waiting orders | done | [#640](https://github.com/erp4us-org/erp4us/issues/640) |
| 6. Shipment | Ship complete or partial orders with a delivery note | done | [#641](https://github.com/erp4us-org/erp4us/issues/641) |
| 7. Assistant | Ask about any step and let it prepare the next action; answers from documents | done, documents in progress | [#642](https://github.com/erp4us-org/erp4us/issues/642) [#643](https://github.com/erp4us-org/erp4us/issues/643) [#675](https://github.com/erp4us-org/erp4us/issues/675) |
| 8. Install | Self-host the whole stack with a few commands | done, updates open | [Platform #262](https://github.com/erp4us-org/erp4us-platform/issues/262) |

All Goal 1 screens exist in the [Workspace UI](https://github.com/erp4us-org/erp4us-ui) and are moving to spartan/ui
([erp4us-ui#398](https://github.com/erp4us-org/erp4us-ui/issues/398)).

### To make Goal 1 usable by a real business

| What | Issues |
|---|---|
| Own letterhead and logo on quotation, order confirmation, purchase order and delivery note | [#692](https://github.com/erp4us-org/erp4us/issues/692) (done; PO PDF [#695](https://github.com/erp4us-org/erp4us/issues/695) done for purchase orders of orders and stock; assistant [#696](https://github.com/erp4us-org/erp4us/issues/696) open) |
| Start: import master data (done), set opening stock (done) | [#682](https://github.com/erp4us-org/erp4us/issues/682) [#683](https://github.com/erp4us-org/erp4us/issues/683) |
| Sell services (installation hours) and propose delivery dates (both done) | [#684](https://github.com/erp4us-org/erp4us/issues/684) [#685](https://github.com/erp4us-org/erp4us/issues/685) |
| Restock without a sales order, supplier article numbers (both done; printed on the PO PDF with [#695](https://github.com/erp4us-org/erp4us/issues/695), mail matching with [#652](https://github.com/erp4us-org/erp4us/issues/652)) | [#681](https://github.com/erp4us-org/erp4us/issues/681) [#686](https://github.com/erp4us-org/erp4us/issues/686) |
| Cancel the rest of a partly shipped order (done), serial numbers at shipment | [#680](https://github.com/erp4us-org/erp4us/issues/680) [#687](https://github.com/erp4us-org/erp4us/issues/687) |
| Company mailbox (IMAP/SMTP) connected in Documents, with "send quotation SQ-… to the customer" and "send purchase order PO-… to the supplier" (done); next: supplier order confirmations by mail, inbound mail proposals | [#712](https://github.com/erp4us-org/erp4us/issues/712) [#689](https://github.com/erp4us-org/erp4us/issues/689) [#652](https://github.com/erp4us-org/erp4us/issues/652) [#661](https://github.com/erp4us-org/erp4us/issues/661) |
| Commercial rounding as decided in ADR 0009 | [#688](https://github.com/erp4us-org/erp4us/issues/688) |
| Every action also works without a language model | [#690](https://github.com/erp4us-org/erp4us/issues/690) |
| Several companies in one installation (done) | [#677](https://github.com/erp4us-org/erp4us/issues/677) |
| Update the installation and single services from the admin panel | [erp4us-platform#257](https://github.com/erp4us-org/erp4us-platform/issues/257) [#262](https://github.com/erp4us-org/erp4us-platform/issues/262) |

We work through the rows from top to bottom, one at a time, each across backend, UI and platform.

The reference scenario for the whole goal is the end-to-end test
[tests/integration/machine_builder.py](tests/integration/machine_builder.py).
All work for this goal is in the milestone **Goal 1: Quotation to shipment** of each repository.

## Capability map

The long-term scope of erp4us: 16 business stages and 4 cross-cutting areas. Each goal is a
vertical cut through this map that a real business can use end to end. Issues carry a `stage:NN`
or `area:X0N` label. ● = part of Goal 1.

| Stage | Scope | Goal 1 |
|---|---|---|
| 01 | Quantities, units, prices and currencies | ● |
| 02 | Master data, business partners, articles | ● |
| 03 | Inventory, stock and warehouse | ● |
| 04 | Sales, quotations and orders | ● |
| 05 | Procurement and suppliers | ● |
| 06 | Manufacturing, BOM and production | |
| 07 | Fulfillment, shipping and delivery | ● |
| 08 | Resources, capacity and planning | |
| 09 | Costing, actuals and forecasting | |
| 10 | Projects, services and workforce | |
| 11 | Finance and controlling | |
| 12 | Quality and traceability | |
| 13 | Assets, rental and maintenance | |
| 14 | Documents, PLM and external integrations | |
| 15 | Regulatory intelligence and compliance | |
| 16 | Solution designer and industry adaptation | |

| Area | Scope | Goal 1 |
|---|---|---|
| X01 | SDK and architecture | ● |
| X02 | Platform, delivery and operations | ● |
| X03 | Workspace, UX and the assistant | ● |
| X04 | Documentation and community | |

## Next goals

Each goal is again a vertical cut a real business can use end to end, kept small and assistant-first.

1. **Goal 2: Invoicing and incoming payments** (stages 11, 07): invoice from shipment and service lines,
   gapless numbers, cancellation as its own document, VAT per rate, open items, payments and bank
   statement import, supplier invoices checked against purchase order and receipt, export to the tax
   advisor. No own general ledger. German firms must be able to receive e-invoices since 2025.
2. **Goal 3: Own production** (stages 06, 08): one BOM with revisions, production order from sales order
   or stock, material issue, good quantity and scrap; measured quantities for a small sawmill.
3. **Goal 4: Service and maintenance of delivered machines** (stages 10, 13): installed base by serial
   number, service orders with hours and spare parts, maintenance reminders, billed through Goal 2.
4. **Goal 5: Actual costs per order** (stage 09): planned against actual cost and margin per order.

Later, when a customer needs it: quality and complaints (stage 12), Machinery Regulation hints in the
assistant (stage 15, possibly earlier as a small slice because the regulation applies from 2027-01-20),
and integrations, data export and localisation (stage 14).

## How we decide

The goal above decides priority. Propose changes in
[discussions](https://github.com/erp4us-org/erp4us/discussions) or as an issue.
