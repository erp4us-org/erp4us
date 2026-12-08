# Policy-versioned supplier quote drafts

The Procurement owner routes below implement the reader-first slice of
[ADR 0009](../adr/0009-business-value-vocabulary.md#owner-policy-and-compatibility-rollout)
([#370](https://github.com/erp4us-org/erp4us/issues/370)). They use the existing
bearer token and verified `X-Erp4us-Tenant` and `X-Erp4us-Organization`
selection. Responses are `Cache-Control: no-store`.

| Route | Request and response | Existing grants |
| --- | --- | --- |
| `POST /v1/procurement/supplier-quote-draft-preview/policy-versioned` | Send `SupplierQuoteTerms`. The response contains `terms`, `supplier`, `pack_rule`, `stock_quantity`, `unrounded_net`, `rounded_net` and `rounding`. The owner selects revision 2 using the current scoped pack rule and supplier. | `procurement.supplier-quote-draft.write`, `master-data.article-pack-rule.read`, `master-data.partner.read` |
| `GET /v1/procurement/supplier-quote-drafts/{draft_id}/policy-versioned` | Returns the original `draft_id`, `status: draft` and `calculation` with the same fields as the preview. It reads stored evidence, with no lookup of the current rule or supplier. | `procurement.supplier-quote-draft.read` |

See the [OpenAPI](../../contracts/openapi/procurement-v1.yaml) and
[wire examples](../../contracts/examples/procurement/supplier-quote-policy-versioned.json).
`rounding` supports `supplier-quote-net-line` revision 1 / `half-even`
and revision 2 / `half-up` at scale 2 (EUR, USD, CHF, GBP, CNY). This
revision is independent of the Article pack rule revision. The reader
rejects unknown or inconsistent stored policy evidence with `503`; a
draft outside the verified scope returns `404`. The synthetic revision 2
reader fixture also illustrates the preview response (`calculation` only).
At exact EUR `1.005` revision 1 stores `1.00`; revision 2 previews `1.01`.
For nonterminating ratios, `unrounded_net.decimal` is null; numerator and
denominator remain exact. Supplier quote terms remain nonnegative.

## Next write path

Revision 2 has no save operation. Clients can preview it for review, or
use the existing revision 1 preview and explicit save together. Do not
send a revision 2 review to the legacy save as confirmation. The existing
preview, save, read and authorized retry remain on revision 1. This slice
requires no data migration; reverting it before a revision 2 writer is enabled
leaves the legacy operations and historical snapshots usable.

Enable a revision 2 writer only in a separately reviewed additive operation
after compatible readers are adopted. Bind the exact reviewed policy ID and
revision, terms and pack rule ID/revision to the intended save under the
verified actor and scope. Check current evidence on a first save; if it no
longer matches the review, return `409` and require fresh preview and explicit
confirmation. Persist the original exact ratio and posted result with the
terms and applied evidence. An authorized identical retry on that operation,
with the same draft ID, actor and scoped command, returns the frozen result
before looking up the current rule. Conflicting reuse returns `409`.
Keep revision 2 records out of legacy reads and replay, even when both modes
give the same amount. Roll back future writer adoption by stopping revision 2
writes and retaining compatible historical read and retry access. There is
no automatic cutover of legacy clients.
