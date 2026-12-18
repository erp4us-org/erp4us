# erp4us-record-file

The generic building blocks of a record file, whatever the record is (customer order, purchase
order, quotation, complaint, service order, article). First the **timeline**: each service maps
the facts of its own records into `Timeline` entries and serves them; see
`contracts/schemas/record-timeline-v1.json`.
