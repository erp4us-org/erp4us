# Article unit roles in Master Data

[#375](https://github.com/erp4us-org/erp4us/issues/375) implements the fixed-unit
authoring slice of [ADR 0009](../adr/0009-business-value-vocabulary.md).
A data steward can set an Article's stock unit and exact increment, and
optionally choose different purchasing and sales units. See the
[owner OpenAPI](../../contracts/openapi/master-data-v1.yaml) and
[synthetic examples](../../contracts/examples/master-data/article-unit-roles-v1.json).

## Author and read

Use `GET` and `POST /v1/articles/{id}/unit-roles` with the verified tenant and
organization headers. Grant `master-data.article-unit-roles.read` and
`master-data.article-unit-roles.write` separately in the operator identity
policy. Classic clients and model-assisted clients use these same owner
permissions and commands. The POST requires an explicit steward action and
does not register units, change a pack rule or create a business document.

- Use `expected_revision: 0` to configure the Article for the first time, or
  the current revision to append a replacement. Each command specifies the
  complete configuration; omitted or null trade roles inherit the stock
  unit and its increment, with ratio 1. GET returns the effective roles.
- Reference a numbered purchase pack rule revision for that Article and
  scope to override the purchase role. The shared stock code must match.
  Supply a purchase increment that fits the legacy rule's purchase scale.
  For a sales override, provide its unit, increment and exact stock quantity
  per unit directly. Neither override may assign a different ratio to the
  stock unit, and two overrides using the same trade unit must agree.
- The stock increment is an explicit per-Article value. For example, with
  `EA` increment `1`, one `CASE` at `12 EA` and a purchase increment of `1`
  gives `24 EA` for two cases. A trade increment of one that converts to
  `0.5 EA` fails even if the legacy rule allows a fractional stock scale.
  A result of `0.125 KG` is valid for an increment of `0.001 KG`. These
  increments are configuration examples; registering a code assigns no
  increment. Quantities must remain within the contract bounds, with no
  rounding. A consumer will still need to validate the actual quantity and
  product: a representable conversion of one increment does not remove the
  upper bound on the resulting quantity.

An unconfigured Article returns `404`, even if it has a pack rule. A service
Article can stay unconfigured without acquiring a stock unit or warehouse.
Unknown or foreign codes and pack revisions are rejected in the verified
scope. An edit with an old revision returns `409` and writes nothing. After
an uncertain write, re-read and compare the current revision and values
before deciding whether to submit a new edit.

## Adoption and rollback

Unit role revisions are stored append-only. A later pack-rule revision does
not change the pinned purchase reference or values in an existing role
revision. Conversely, authoring unit roles does not change the current legacy
`purchase-pack-rule` result. Existing Procurement quote previews and saves
still use that legacy rule contract; their saved snapshots and authorized
retry behavior are unchanged. Sales, Inventory and Manufacturing also do not
consume the new configuration in this slice. Future adoption must bind the
role revision and any pinned pack revision to the downstream snapshot, check
the actual quantities against the configured increments, and preserve the
meaning of existing contracts. No measured conversion or catch weight is
defined here.

Startup adds the scoped index for the new collection. There is no backfill
or rewrite of Article, unit, pack or quote data. To stop adoption, remove the
new write grant and retain the stored revisions and read access. An older
service binary can still use the legacy paths, but cannot serve the opt-in
operations until a compatible owner is restored.
