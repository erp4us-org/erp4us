# Typed nominal Article classification

A Master Data steward can publish a scoped specification for a screw
(material and nominal mass) or a motor (pole-pair count), then save what is
known about an existing Article. A reader can see which exact specification
governed the saved values, even after a new revision is published. A consulting
service can remain unclassified; stock and warehouse setup are not required.

See the [Master Data v1 OpenAPI](../../contracts/openapi/master-data-v1.yaml),
[#463](https://github.com/erp4us-org/erp4us/issues/463) and parent
[#435](https://github.com/erp4us-org/erp4us/issues/435) (PRD-002).

1. With `master-data.classification.define`, PUT immutable attribute definitions
   at `/v1/classification/attributes/{id}`. Use a fresh non-nil UUID for a new
   definition. Example constraints: `{"type":"enum","allowed_values":["Stainless steel","Brass"]}`,
   `{"type":"decimal","unit":"KG"}` (register `KG` in that scope first),
   `{"type":"integer"}` for pole pairs, or `{"type":"text"}` for thread designation.
2. With the same grant, PUT a named class revision at
   `/v1/classification/classes/{id}/revisions/1`. Reference each attribute UUID
   once with a `required` flag. Reuse that definition in other classes or class
   revisions. Publish subsequent revisions at the next integer on the same
   class UUID. Changing a definition creates a new attribute UUID; older
   definitions and class revisions remain readable.
3. With `master-data.classification.assign`, PUT the entire set of nominal values at
   `/v1/articles/{id}/classification/revisions/1`. Send the class UUID and exact
   published revision. For example, submit `{"type":"enum","value":"Stainless steel"}`
   for material and `{"type":"decimal","value":"0.0085","unit":"KG"}` for mass.
   Omit an unknown optional attribute; `"0"` (decimal) and `0` (integer) are
   known values. Null, unlisted enum choices, unit substitutions and additional
   fields are rejected. There is no conversion or rounding. Assignments are
   nominal Article facts, not lot/serial measurements.
4. With `master-data.classification.read`, find a published class using
   `GET /v1/classification/classes?name=Screw` (or `name=Motor`). Each item
   has `id`, `revision` and `class` (the name and ordered slots with
   `attribute_id` and `required`). Keep the exact `id` and `revision` for
   assignment or follow `/v1/classification/classes/{id}/revisions/{revision}`
   to reopen it. Resolve slot IDs through `GET /v1/classification/attributes/{id}`
   for their types, enum choices or units. Browse reusable definitions with
   `GET /v1/classification/attributes` (for example `?name=Nominal+mass`);
   each item has `id` and `definition`.
5. With the same read grant, GET the latest assignment at
   `/v1/articles/{id}/classification`. Follow its `Content-Location` to reopen
   the immutable assignment and use `class_id`/`class_revision` and the class's
   attribute IDs to resolve its schema. A correction appends a full replacement
   on the same class, pinned to the same or a newer published revision.

Every call uses verified tenant and organization through the existing identity
policy. Grants are opt-in. A caller without the operation grant receives 403;
an exact read with an authorized foreign scope receives the same 404 as a
missing record. References outside the write's scope cannot be used. The JSON
body limit is 4 KiB. No changes are made to Article registration, search, read,
events or unit roles. A competing writer cannot overwrite a revision; after
409 or an uncertain result,
GET the exact resource and compare before deciding whether to submit another
revision.

Both lists use a case-sensitive exact `name` filter (no normalization,
trimming, prefix or fuzzy matching). Names need not be unique. For classes
only the latest published revision is eligible, so a renamed class no longer
matches its old name. Pages sort by canonical lowercase UUID text ascending.
`limit` defaults to 25 and accepts 1–50. The response has `items`, possibly
empty, and includes `next_after` only when another match was observed. Pass
it as `after` with the same scope and filter; the UUID is an exclusive position,
not a lookup or permission token. A read in an authorized foreign scope only
lists records belonging to that scope. Invalid query values return 400.
Pages have no shared snapshot. With unchanged data, traversal yields each
matching ID exactly once. Concurrent writes can introduce or remove matches,
and matches that appear at or before the cursor will not be seen unless the
reader starts again. Reopening an exact revision remains stable.

Storage is additive in Master Data. Existing Articles and historical records
are left intact; no default class is assigned.
To stop new classification writes, withdraw the define/assign grants; keep
read grants where historical access is required. An older binary can resume
legacy Article operations with the new collections retained. Back up or restore
classification definitions, class revisions and assignments together with the
Articles and units in the same Master Data database. The `article_class_current`
collection is derived; it can be left out of a restore. Startup reconciles it
from the latest immutable revisions before serving requests. Publication
inserts the immutable revision and updates its current row in one majority
transaction on the existing replica set. Both list paths use scoped indexes
and fetch at most one extra row to establish continuation. Stop pre-discovery
class writers before upgrading: older binaries can publish to history but
do not maintain the current rows. If rolling back, stop the newer service
before resuming the old writers; startup reconciliation catches up on the
next upgrade.

Later #435 slices cover boolean, range and multi-select, cardinality beyond one,
localized labels/synonyms and validation previews. Authorized facets
and Article detail integration belong to #437. External taxonomy mapping and
measured facts are separate. Before allowing reclassification or revisions of
an attribute under the same ID: what compatibility and migration rules should
preserve the meaning of existing assignments and saved filters?
