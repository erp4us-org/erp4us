# Synthetic seed

`seed_master_data.py` loads an invented company through the services' public APIs; `erpctl demo-data`
runs it. Every name, address and mailbox is made up. The same profile gives the same data on every run;
dates count from the day of the run.

## The demo installation: two companies

`machine-builder-de` is the German company (Musterwerk Maschinenbau GmbH): German article names,
services, warehouse, bins and texts, mostly German-speaking partners. `machine-builder` is the English one
(Example Machine Works GmbH). Both tell the same story; `DEMO_COMPANIES` names them in the order the
platform loads them, the German one into the installation's own company.

## What each machine-builder company contains

With Master Data only: the company profile, 56 customers, 26 suppliers and 4 partners that are both,
40 machines, 160 spare parts, 400 bought-in parts and 3 services, each with sales and purchase price and,
for parts, a preferred supplier; six spare parts also have quantity breaks on both prices. With Inventory:
opening stock in one warehouse. With Sales: two open quotations.

With Procurement as well (`demo_history.py`):

- **Structure** (`demo_structure.py`): articles kept in metres, kilograms and litres, and screws bought in
  boxes of 100; classes for motors, sensors and cylinders with power, voltage and size filled in; a valve
  phased out with its preferred successor, a blocked contactor, the first machine version kept only for
  spare parts. With `--manufacturing-url`: the first machine's four-level bill of materials (frame, drive
  unit with drive module and gearbox unit, control cabinet, safety guard, bought parts; screws and a
  sensor in several assemblies), revision B with the valve replaced and the frame changed, and a draft
  revision C of the frame.
- **Prices:** six parts bought four times each at rising or falling prices; five articles with a changed
  sales price.
- **Stock:** six bins with stock put away; ten articles with a minimum stock, five of them below it, so the
  reorder proposal is not empty; one stock count with a difference; one spare part in stock as v1.0 and
  v1.1; one machine released as v1.1.
- **Quotations:** open (one with several lines and a price agreed by hand), two expiring within a week,
  two lost, one draft, twelve accepted.
- **Sales orders**, twelve across the stages: just confirmed; waiting for an unconfirmed purchase; at risk
  (the supplier confirmed after the order's delivery date); waiting for an overdue purchase; blocked (a
  part without supplier); all goods received; partly shipped; shipped; invoiced in part; invoiced to
  another EU country without VAT; invoiced and partly paid; invoiced and paid.
- **Purchase orders:** draft, issued and unconfirmed, confirmed, overdue, partly received and received.
- **Shipments:** delivery notes; machines with serial numbers PS-<year>-0001 to 0003 as delivered units.
  The first has a retrofit entry; the other two contain a numbered drive cabinet with a numbered drive
  inside, and the second has an inspection and a drive replacement.
- **Invoices:** final and partial, 19 % and 0 % VAT; paid, partly paid and open, with payments; one export
  run of the month's invoices.
- **Supplier invoices:** six synthetic e-invoices (CII and UBL) for received purchase orders: matched, with
  a higher price (a deviation), approved, disputed, paid, and approved but overdue; one export run.
- **Documents** (with `--documents-url`): drawings, an operating manual, data sheets, a catalogue of
  drives and a supplier quotation as PDFs, in the company's language.

The services stamp their own times, so records carry the day of the run; only dates the commands take
(delivery dates, confirmations, payment dates, validity, the dates inside supplier e-invoices) lie in the
past or future. Customer invoices cannot be back-dated, so none is overdue.
