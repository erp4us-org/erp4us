# Roadmap

## Goal 1: a machine builder runs their business with erp4us

A small machine-building company sells machines and spare parts. It buys every part from suppliers
(no own production) and has at most one small warehouse. It can run the whole process in erp4us,
mostly by talking to the assistant:

**quotation → order → purchase → goods receipt → shipment**

| Step | What the user can do | State |
|---|---|---|
| 0. Clean foundation | Exact quantity and money types, one error format, no demo code in services | in progress |
| 1. Master data | Customers, suppliers, articles with unit and price | partly there |
| 2. Quotation | Quotation with several lines, prices and currency; send, accept, decline | single line only |
| 3. Order | Convert the quotation into an order and confirm it | single line only |
| 4. Purchase | See what is missing for an order, create purchase orders to suppliers | partly there |
| 5. Goods receipt | Book incoming goods into the warehouse and allocate them to orders | partly there |
| 6. Shipment | Ship complete or partial orders with a delivery note | partly there |
| 7. Assistant | Ask about any step and let it prepare the next action ("What blocks order 42?", "Order the missing parts") | first search and questions |
| 8. Install | Self-host the whole stack with a few commands | not yet |

"Partly there" means the step works for the synthetic demo scenario but not yet as a general feature.

## Later

Invoicing and payments, accounting, own production, several warehouses, other industries.
These start only after Goal 1 works end to end.

## How we decide

The goal above decides priority. Propose changes in
[discussions](https://github.com/erp4us-org/erp4us/discussions) or as an issue.
