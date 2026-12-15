# Roadmap

## Goal 1: a machine builder runs their business with erp4us

A small machine-building company sells machines and spare parts. It buys every part from suppliers
(no own production) and has at most one small warehouse. It can run the whole process in erp4us,
mostly by talking to the assistant:

**quotation → order → purchase → goods receipt → shipment**

| Step | What the user can do | State | Issues |
|---|---|---|---|
| 0. Clean foundation | Exact quantity and money types, one error format, no demo code in services | in progress | [#630](https://github.com/erp4us-org/erp4us/issues/630) [#631](https://github.com/erp4us-org/erp4us/issues/631) [#632](https://github.com/erp4us-org/erp4us/issues/632) [#633](https://github.com/erp4us-org/erp4us/issues/633) [#634](https://github.com/erp4us-org/erp4us/issues/634) [#635](https://github.com/erp4us-org/erp4us/issues/635) |
| 1. Master data | Customers, suppliers, articles with unit and price | partly there | [#636](https://github.com/erp4us-org/erp4us/issues/636) |
| 2. Quotation | Quotation with several lines, prices and currency; send, accept, decline | single line only | [#637](https://github.com/erp4us-org/erp4us/issues/637) |
| 3. Order | Convert the quotation into an order and confirm it | single line only | [#638](https://github.com/erp4us-org/erp4us/issues/638) |
| 4. Purchase | See what is missing for an order, create purchase orders to suppliers | partly there | [#639](https://github.com/erp4us-org/erp4us/issues/639) |
| 5. Goods receipt | Book incoming goods into the warehouse and allocate them to orders | partly there | [#640](https://github.com/erp4us-org/erp4us/issues/640) |
| 6. Shipment | Ship complete or partial orders with a delivery note | partly there | [#641](https://github.com/erp4us-org/erp4us/issues/641) |
| 7. Assistant | Ask about any step and let it prepare the next action ("What blocks order 42?", "Order the missing parts") | first search and questions | [#642](https://github.com/erp4us-org/erp4us/issues/642) [#643](https://github.com/erp4us-org/erp4us/issues/643), [UI](https://github.com/erp4us-org/erp4us-ui/milestones) |
| 8. Install | Self-host the whole stack with a few commands | not yet | [Platform #256](https://github.com/erp4us-org/erp4us-platform/issues/256) |

"Partly there" means the step works for the synthetic demo scenario but not yet as a general feature.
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

After Goal 1 works end to end, the next goal adds own production (stage 06, for example a small
sawmill or workshop), followed by invoicing and accounting (stage 11).

## How we decide

The goal above decides priority. Propose changes in
[discussions](https://github.com/erp4us-org/erp4us/discussions) or as an issue.
