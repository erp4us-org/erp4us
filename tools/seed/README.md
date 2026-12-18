# Synthetic seed

`seed_master_data.py` loads an invented company through the services' public APIs; `erpctl demo-data`
runs it. Every name, address and mailbox is made up. The same profile gives the same data on every run;
dates count from the day of the run.

## What the machine-builder demo contains

With Master Data only: the company profile, 56 customers, 26 suppliers and 4 partners that are both,
40 machines, 160 spare parts, 400 bought-in parts and 3 services, each with sales and purchase price and,
for parts, a preferred supplier; six spare parts also have quantity breaks on both prices. With Inventory: opening stock in one warehouse. With Sales: two open
quotations.

With Procurement as well (`demo_history.py`):

- **Prices:** six parts bought four times each at rising or falling prices; five articles with a changed
  sales price.
- **Stock:** six bins with stock put away; ten articles with a minimum stock, five of them below it, so the
  reorder proposal is not empty; one spare part in stock as v1.0 and v1.1; one machine released as v1.1.
- **Quotations:** open, two expiring within a week, two lost, one draft, seven accepted.
- **Sales orders:** waiting for a machine (purchase unconfirmed), waiting with an overdue purchase, partly
  shipped, shipped, invoiced and paid, invoiced and partly paid, invoiced in part.
- **Purchase orders:** draft, issued and unconfirmed, confirmed, overdue, partly received and received.
- **Shipments:** five delivery notes; machines with serial numbers PS-<year>-0001 to 0003 as delivered
  units. The first has a retrofit entry; the other two contain a numbered drive cabinet with a numbered
  drive inside, and the second has an inspection and a drive replacement.
- **Invoices:** final and partial; paid, partly paid and open, with payments.
- **Supplier invoices:** two synthetic e-invoices (CII and UBL) for received purchase orders, one matching
  the order and one with a higher price, which the check lists as a deviation.
- **Documents** (with `--documents-url`): three machine drawings and a supplier quotation as PDFs.

The services stamp their own times, so all records carry the day of the run; nothing is back-dated and
no invoice is overdue yet.
