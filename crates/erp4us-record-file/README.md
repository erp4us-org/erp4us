# erp4us-record-file

The generic building blocks of a record file, whatever the record is (customer order, purchase
order, quotation, complaint, service order, article). First the **timeline**: each service maps
the facts of its own records into `Timeline` entries and serves them; see
`contracts/schemas/record-timeline-v1.json`. Then the **stage**: where a record stands in its
process, for boards and the process bar (`stage`, `contracts/schemas/record-stage-v1.json`).
