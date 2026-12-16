# Procurement

Owns purchase proposals, purchase terms, supplier quotes, budget approvals, purchase orders and
supplier confirmations. Proposals are drafted from Inventory's material plan (buy only the
shortage: need 10, reservable 6 → propose 4) or entered manually by a buyer. Nothing is approved,
issued or sent to a supplier without an explicit command from a permitted person.

## Roles

| Role | Purpose |
|---|---|
| `serve` | HTTP API (default port 8094) |
| `provision-consumer` | Operator step: create the `procurement-material-plans-v1` and `procurement-purchase-receipts-v1` durables on `ERP4US_BUSINESS_EVENTS_V1` |
| `consume` | Worker: turn `inventory` material-plan events into draft proposals |
| `relay` | Publish purchase order issued/cancelled events from the order outbox |
| `consume-purchase-receipts` | Worker: record Inventory's received totals on purchase orders raised for Sales orders |
| `consume-exact-plans` | Worker for the v2 material-plan events (`ERP4US_BUSINESS_EVENTS_V2`) |
| `provision-automation-receipts`, `consume-automation-receipts` | Opt-in receipt projection (`ERP4US_PROCUREMENT_AUTOMATION_RECEIPTS=1`) |
| *(none)* | Legacy stdin/stdout shortage adapter used by `tests/integration/procurement.py` |

Run locally with `compose.procurement.yaml` (+ `compose.procurement-approvals.yaml` for budget
approvals). Test with `cargo test -p procurement` and `tests/integration/procurement*.py`.

## HTTP API

Contracts: `contracts/openapi/procurement-v1.yaml` and `procurement-v2.yaml`. Main groups:
- `/v1/procurement/proposals/by-plan/{plan_id}` – proposal, `/terms`, `/approval`, `/purchase-orders`
  (issue, expected supply, receipt source, confirmation preview, line lifecycle)
- `/v1/procurement/manual-draft-preview`, `/v1/procurement/manual-drafts/{draft_id}`
- `/v1/procurement/supplier-quote-draft-preview`, `/v1/procurement/supplier-quote-drafts/{draft_id}`
- `/v1/procurement/purchase-orders`, `/v1/procurement/purchase-orders/{id}` – purchase directory
- `/v1/procurement/sales-orders/{order_id}/availability`, `/purchase-proposal` and `/purchase-orders`
  – what a Sales order is missing (needed, in stock, reserved, drafted, ordered, missing), the
  proposal of one purchase order per preferred supplier, and the command that saves it as drafts
- `/v1/procurement/sales-orders/{order_id}/delivery-date-proposal` and `POST
  /v1/procurement/delivery-date-proposal` (lines of a quotation or a question) – the earliest
  delivery date per line from reserved and free stock, open purchase orders (confirmed, else
  expected date) or a new purchase (today + lead time); unknown without a lead time. A read.
- `/v1/procurement/order-purchase-orders` (`?sales_order_id=&supplier_id=&state=&overdue=true`),
  `/{id}`, `/{id}/issue`, `/{id}/supplier-confirmation`, `/{id}/cancellation` – purchase orders
  raised for Sales orders or for stock; states `draft`, `issued`, `partly_received`, `received`,
  `cancelled`. `POST` drafts a purchase order for stock with stated lines; a text line has no
  article and is never stocked. Article lines order the article's current released version
  (`article_version`, printed as `NM-PLATE-12 v1.1`);
  `/order-purchase-orders:other-version-lines?sku=&version_id=` lists the open lines still on
  another version after a release
- `/v1/procurement/reorder-proposal` and `POST /v1/procurement/reorder-purchase-orders` – articles
  below their minimum stock (Master Data), bought up to it from the preferred supplier
- `/v2/.../terms` (with requested delivery dates), `/v2/.../supplier-confirmation`,
  `/v2/.../delivery-reliability`; `/health/live`, `/health/ready`

Every route needs a grant from the identity policy (`procurement.proposal.read`,
`procurement.proposal.terms.write`, `procurement.manual-draft.read|write`,
`procurement.purchase-order.read`, `procurement.purchase-order.draft.write`,
`procurement.purchase-order.issue`, `procurement.approval.<stage_key>`, ...). Supplier and article
checks call Master Data (`master-data:8080`) with the caller's bearer, so the caller also needs
`master-data.partner.read` / `master-data.article.read`.

## Configuration

| Variable | Used by | Meaning |
|---|---|---|
| `PROCUREMENT_MONGO_URI` | all | MongoDB (replica set, own `procurement` database) |
| `PROCUREMENT_TENANT_ID`, `PROCUREMENT_ORGANIZATION_ID` | `provision-consumer`, `consume` (material plans), stdin adapter | Scope of the material plan worker; the purchase order relay and the receipt worker serve every tenant |
| `ERP4US_IDENTITY_POLICY`, `ERP4US_ISSUER_JWKS` | serve | Grants and token verification keys |
| `PROCUREMENT_COUNT_UNIT` | all | Unit of whole-piece lines (default `EA`); must match Sales and Inventory |
| `ERP4US_BIND` / `ERP4US_PROCUREMENT_PORT` | serve | Listen address (default `127.0.0.1:8094`) |
| `NATS_URL`, `NATS_PASSWORD` | workers | Broker connection |
| `ERP4US_PROCUREMENT_BUDGET_POLICY` | serve | Path to a budget policy (`contracts/schemas/procurement-budget-policy-v1.json`); absent = no approvals possible |
| `ERP4US_PROCUREMENT_INVENTORY_AUTHORITY` | serve | Inventory `host:port` for order availability; absent = those routes answer `503` |
| `ERP4US_PROCUREMENT_DOCUMENTS_AUTHORITY` | serve | Optional Documents service authority for confirmation sources |
| `ERP4US_PROCUREMENT_MASTER_DATA_AUTHORITY` | serve | Master Data `host:port` for suppliers, articles and the letterhead; default `master-data:8080` |
| `ERP4US_PROCUREMENT_SUPPLIER_QUOTE_REVIEW_KEY_FILE` | serve | Optional 32-byte HMAC key file for supplier-quote review tokens |
| `ERP4US_PROCUREMENT_LINE_LIFECYCLE_PROOF`, `..._RECEIPT_TIMING_PROOF`, `..._DELIVERY_EXPLANATION_PROOF`, `..._AUTOMATION_PROOF`, `..._AUTOMATION_RECEIPTS` | serve / workers | `1` enables the matching opt-in routes or workers; default off |

## Invariants

- Workers check tenant, organization, producer, actor, correlation and schema version before
  writing. Draft and inbox receipt are saved in one transaction; replays return the original
  proposal. Invalid or conflicting events go to `procurement.material_plan_quarantine`.
- Writes use `expected_revision` and a client `command_id`; a replay of the same command returns
  the original result, a stale revision returns `409`.
- Order purchasing buys the SKU of each order line as it is (no bill of materials; a machine is
  bought whole). Proposals are computed on read; draft creation re-checks under the order's write
  guard that no other command changed its purchase orders.
- Quantities and prices are exact decimals (EUR to cents). The terms editor cannot approve their
  own revision. Issuance freezes terms.
