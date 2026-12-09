# Policy-versioned supplier quote drafts

The Procurement owner routes below follow the reader-first rollout in
[ADR 0009](../adr/0009-business-value-vocabulary.md#owner-policy-and-compatibility-rollout)
([#370](https://github.com/erp4us-org/erp4us/issues/370)). They use the existing
bearer token and verified `X-Erp4us-Tenant` and `X-Erp4us-Organization`
selection. Responses are `Cache-Control: no-store`.

| Route | Request and response | Existing grants |
| --- | --- | --- |
| `POST /v1/procurement/supplier-quote-draft-preview/policy-versioned` | Send `SupplierQuoteTerms`. The response contains `terms`, `supplier`, `pack_rule`, `stock_quantity`, `unrounded_net`, `rounded_net` and `rounding`. The owner selects revision 2 using the current scoped pack rule and supplier. | `procurement.supplier-quote-draft.write`, `master-data.article-pack-rule.read`, `master-data.partner.read` |
| `GET /v1/procurement/supplier-quote-drafts/{draft_id}/policy-versioned` | Returns the original `draft_id`, `status: draft` and `calculation` with the same fields as the preview. It reads stored evidence, with no lookup of the current rule or supplier. | `procurement.supplier-quote-draft.read` |
| `POST /v1/procurement/supplier-quote-drafts/{draft_id}/policy-versioned/preview` | Send `SupplierQuoteTerms`. Returns `calculation` and an opaque `review_token` tied to the intended draft ID. No draft is created. | Same as preview |
| `POST /v1/procurement/supplier-quote-drafts/{draft_id}/policy-versioned` | Explicitly save using the preview's unchanged `terms` and `review_token`. Returns the frozen draft (`201` for first save; `200` for an identical authorized replay). | Same as preview |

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

## Review, save and retry

For a new draft, choose a UUID and use the draft-specific preview. Display
the exact owner calculation and only send the save after explicit buyer
confirmation. The [review and save example](../../contracts/examples/procurement/supplier-quote-reviewed-save.json)
uses a synthetic token for wire illustration; the actual token must come from
Procurement. Use the same ID and body after an uncertain outcome. Never issue
a save from the unbound preview or derive confirmation from UI rounding.

Procurement binds the complete calculation (including the supplier, pack
rule ID and revision, exact ratio, rounded result, and policy ID, revision,
mode and scale) to the verified tenant, organization, actor and draft ID.
First save re-reads owner evidence and checks it against that review. A
stale or mismatched review returns `409`: re-preview and explicitly confirm.
If the ID is already bound to another command, use a new ID for new intent.
An identical, authorized retry returns the saved snapshot before consulting
Master Data. The scoped unique index arbitrates concurrent saves. The
legacy operations stay on revision 1, including when both modes give the
same amount. No data migration or automatic cutover is required.

## Enable and roll back

Keep the writer disabled until compatible readers have shipped, including
actual UI adoption ([UI #135](https://github.com/erp4us-org/erp4us-ui/issues/135)).
To enable after review, mount a read-only file containing exactly 32 random
bytes and set `ERP4US_PROCUREMENT_SUPPLIER_QUOTE_REVIEW_KEY_FILE` on the
Procurement HTTP service. Use the same key on all replicas. Rotating it
invalidates unsaved reviews; buyers must preview and confirm again. Saved
retries do not depend on the key.

To roll back, unset the variable and restart all Procurement HTTP replicas.
New revision 2 reviews and first saves return `503`; direct new work to
revision 1. Keep the compatible owner running to read and retry revision 2
drafts, with their stored evidence intact. Reverting to an older owner
without the versioned retry endpoint would remove that recovery path.

## Opt in to configured Article units

Use `POST /v1/procurement/supplier-quote-drafts/{draft_id}/configured-units/preview`
for a read-only review and `POST` to the same path without `/preview` for
explicit save. `GET` on the save path reads the frozen draft. See the
[OpenAPI](../../contracts/openapi/procurement-v1.yaml) and
[saved example](../../contracts/examples/procurement/supplier-quote-configured-units.json).
Review and save require `master-data.article-unit-roles.read` in place of
`master-data.article-pack-rule.read`, plus the existing Procurement write
and Master Data partner read grants. Historical GET requires the existing
Procurement read grant. The existing review-key switch also controls new
reviews and first saves on this path.

Master Data's [Article unit roles](article-unit-roles.md) are the owner
evidence. The reviewed result freezes the role revision, the stock and
purchase units and their increments, and the purchase ratio and pinned
rule ID/revision if overridden. For an inherited purchase unit the ratio is
one, with no pack rule reference. Updating the current legacy pack rule
does not move the role's pin. A new role revision (including a re-pin)
invalidates unsaved reviews. Missing roles return `404` on preview, with
no converted quantity. First save rechecks current evidence; identical
authorized retries and reads use only the saved snapshot.

Review complete terms through the same owner operation whether entered by
hand or transferred from a Workspace suggestion. An adopting client can
request a suggestion without `quote_selection`, then complete the Article,
supplier, reference and price basis in the buyer form. The existing Registry
suggestion still requires its legacy preview grants. Use the configured-unit
review to display the owner calculation and compare any reported pack size
to the pinned ratio before confirmation. Suggestions cannot supply
authoritative increments, a token or approval. Existing Workspace and
Registry deployments still request policy-versioned owner previews;
adopting the configured-unit route in the UI is separate work.

Configured drafts have a separate scoped ID namespace and collection, so
even a prior service binary cannot expose them through either existing
read endpoint. Startup creates the index without rewriting data. To stop
new reviews and saves, use the existing key-based rollback (also disables
first policy-versioned saves), or stop routing buyers to the opt-in path.
Keep the compatible owner available for read and retry of saved configured
drafts.
