# Purchase intent to terms review proof

Status: in-process terms review proof for [#225](https://github.com/erp4us-org/erp4us/issues/225), supporting the reference scenario in [#192](https://github.com/erp4us-org/erp4us/issues/192). The planned-terms proof adds no API, permission, dependencies or stored data. The separate [manual purchase preview](../../services/procurement/README.md#preview-a-manual-purchase) uses the same parser and does not use this terms planner.

A buyer can interpret “Order twenty new input sockets for the machine” as **20 EA**, then see whether an existing scoped proposal can represent those exact terms. `procurement::purchase_intent` accepts the following bounded text forms, with optional final period:

- `Order <quantity> new <Article name> for the machine`
- `Bestelle <quantity> neue <Article name> für die Maschine`
- `Bestell mir bitte <quantity> neue <Article name> für die Maschine`

Quantity is a positive integer from 1 to 1,000,000, or `twenty` / `zwanzig` in the respective form. Names are passed verbatim to exact Master Data lookup. Structured input accepts the same quantity and either an exact name or an exact SKU; the proof requires no AI. The buyer selects a machine context and, where applicable, the existing shortage plan to review. Here, machine context means a Manufacturing product and revision, not an installed asset or a maintenance record. The parser does not resolve pronouns, infer a quantity to purchase from gross demand, or select a machine or supplier.

## Evidence and result

An in-process caller supplies validated projections of these owner reads, all obtained under the same verified actor, tenant and organization:

| Published owner read | Evidence for the preview |
|---|---|
| [Master Data](../openapi/master-data-v1.yaml) `findArticlesByName` or `findArticleBySku` | Exact query and scoped matches, retaining `hasMore` for name lookup. Multiple or truncated matches require clarification. The Article record revision is distinct from the material revision. |
| [Manufacturing](../openapi/manufacturing-v1.yaml) `listManufacturingProducts` | The explicitly selected product SKU and revision. |
| [Inventory](../openapi/inventory-v1.yaml) material-plan GET | Immutable plan ID, Sales order and line, product SKU and revision, and all positive uncovered leaf material rows. |
| [Procurement](../openapi/procurement-v1.yaml) `getDraftProposalByPlan` | Matching plan, Sales order/line and BOM pin; the full immutable shortage row set. It must consist of the matching Article row and the exact requested pieces. |
| Procurement `getDraftPurchaseTermsByPlan` and `getPreviewPurchaseOrderBatch` | The current terms and issuance status for that plan. A scoped terms 404 means current revision 0; a scoped batch 404 means no issued batch was observed. Unavailable reads do not count as a 404. |
| Master Data `getPartner` | The same selected supplier ID from the terms, with its currently verified supplier role. |

The only price source in this proof is the saved EUR unit price for the exact proposal row. It is a historical terms value for review, not a live quote or a Manufacturing sales price. Without that price evidence, the proof cannot propose even a first terms save at revision 0. No stock, outstanding order or delivery date is inferred beyond the cited reads. The module checks permissions with the existing identity boundary; the Rust evidence types are trusted projections, never client claims. Permission denial and a different actor, tenant or organization return no evidence or command.

If eligible, the result contains the scoped evidence, quantity, supplier and exact EUR total plus the path and body for the existing `saveDraftPurchaseTermsByPlan` POST. The body contains only a fresh command ID supplied for review, the expected terms revision, and the complete row key, supplier ID and canonical unit price; a missing material revision is explicitly `null`. Quantity and unit are shown separately because the owner takes them from its immutable proposal. A separate authorized save would create a new non-binding terms revision on the existing proposal; approvals of earlier revisions would not carry over. The planner makes no network calls or writes, and it does not approve, issue, communicate with suppliers or place orders. Owner reads are snapshots; only the owner can revalidate authorization, command identity and revision at write time.

A missing selection or missing proposal is shown as missing context. This terms planner does not support ad hoc origins even if a matching shortage plan happens to exist. For a one-off service without a BOM, use the [manual draft contract](../../services/procurement/README.md#save-and-reopen-a-manual-purchase-draft).

Run `cargo test --locked -p procurement` for the synthetic proof. These tests cover the in-process decision and exact command serialization, not live owner reads, authorization or persistence.
