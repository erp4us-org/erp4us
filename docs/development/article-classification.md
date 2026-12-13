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
body limit is 4 KiB. Existing Article registration, ordinary reads, search,
events and unit roles keep their contracts. A competing writer cannot overwrite
a revision; after 409 or an uncertain result,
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
and `article_classification_current` collections are derived; both can be left
out of a restore. Startup reconciles them from the latest immutable revisions
before serving requests. Publishing a class or appending an assignment inserts
the immutable revision and updates its current row in one majority
transaction on the existing replica set. Stop older class and assignment
writers before upgrading: older binaries can append to history without
maintaining the corresponding current rows. If rolling back, stop the newer
service before resuming the old writers; startup reconciliation catches up on
the next upgrade.

## Find definitions and classes by localized terms

The steward can include `localizations` when creating an attribute definition
or publishing a class revision. This optional object accepts `de` and `en`.
Each entry requires a `label` and accepts up to four `synonyms` (default `[]`).
Labels and synonyms use the same text limits as canonical names: 1–120 Unicode
characters, nonblank, no ASCII controls. Within a locale, synonyms must be
distinct and must differ from its label. Across records, duplicate terms are
allowed. For example:

| Record (canonical name) | `de` label; synonym | `en` label; synonym |
|---|---|---|
| Class `Screw` | `Schraube`; `Gewindeschraube` | `Machine screw`; `Threaded fastener` |
| Attribute `Thread` | `Gewinde`; `Gewindebezeichnung` | `Thread designation`; `Thread size` |
| Class `Motor` | `Elektromotor`; `Antriebsmotor` | `Electric motor`; `Drive motor` |
| Attribute `Pole pairs` | `Polpaarzahl`; `Polpaare` | `Pole-pair count`; `Magnetic pole pairs` |

For example, the `Thread` definition can be created with:

```json
{
  "name": "Thread",
  "constraint": { "type": "text" },
  "localizations": {
    "de": { "label": "Gewinde", "synonyms": ["Gewindebezeichnung"] },
    "en": { "label": "Thread designation", "synonyms": ["Thread size"] }
  }
}
```

With the existing classification read grant, call
`GET /v1/classification/classes/resolve?locale=de&term=Gewindeschraube`
or `/v1/classification/attributes/resolve?locale=en&term=Thread+size`.
Resolution matches the requested locale's label or synonyms, or the canonical
name, using exact case-sensitive comparison without trimming or Unicode
normalization. A record matching multiple ways counts once; a canonical match
does not outrank a localized match on a different record. Class resolution
searches only the current published revisions. The response has `outcome`
(`none`, `unique`, or `ambiguous`) and `matches` containing zero, one, or the
first two candidates by canonical UUID text, respectively. Each candidate has
`id`, `revision` (`1` for attributes), and `label`. Two matches establish ambiguity;
the array is not an exhaustive listing when more records match.

To display a record in context, append `/localized?locale=de` to its exact
attribute or class revision URL. That read returns `locale`, `label`, `synonyms`
and the unchanged canonical `resource` body. Without an entry for the requested
locale, discovery and exact reads display the canonical name; exact reads also
return an empty synonym array. Locale selection does not fall back to another
locale. Boolean attribute resolution and exact reads respect the existing
`X-Erp4us-Classification-Types: boolean` opt-in.

The strict Workspace v1 decoders reject unknown properties. Existing list,
exact read and write response bodies therefore keep their original shapes, and
`?name=` still only searches canonical names. Recover a localized write after a
409 or uncertain result by reopening the exact `/localized` resource for each
locale written. Localizations are part of the immutable definition or class
revision. On a new class revision, submit the complete locale set for that
revision; omission does not inherit old labels or synonyms. A localized
attribute definition follows the existing rule that a change requires a new
UUID. Existing records need no backfill or default vocabulary.

Master Data stores localization metadata alongside the canonical body; the
current class row and its terms are published atomically with the revision.
Restore rebuilds the current class rows from history, including their localized
terms. A rollback to a pre-localization owner hides the new reads and rejects
localized writes; existing canonical operations can still read the stored
bodies. Any class revision published by that owner has canonical fallback when
the new owner returns.

## Page through Article text and facets

For catalog navigation, call `POST /v1/articles:search-page` for Article
SKU and name, or `POST /v1/classification/classes/{id}/revisions/{revision}/articles:search`
to combine the same text with up to four typed criteria on one current
assignment. Both require `master-data.article.read`; the class operation also
requires `master-data.classification.read` in the same verified scope. Use the
[Master Data OpenAPI contract](../../contracts/openapi/master-data-v1.yaml) for
criteria and opt-in headers. For example, search for `stainless bol` and filter
on thread `M8` and material `Stainless steel`. Facet values do not become name
tokens. An unclassified service Article can still use the general text search.

An ASCII-case-insensitive exact SKU comes first if it satisfies the request.
The rest follow the requested `sort`: `relevance` (default), binary `name`,
or binary `sku`, always breaking ties by binary SKU. Relevance is binary
whole-field equality, normalized equality, token, prefix, then typo. Name
terms use Unicode lowercase, `ß` → `ss`, NFC and alphanumeric tokenization;
all terms must match in the name, or the whole query must match the SKU.
Prefixes require at least two characters. Typos are one insertion, deletion,
substitution or adjacent transposition between terms containing a letter
and 4–32 characters each. Facets are exact or inclusive typed intervals as
documented below, without text normalization or unit conversion.

```json
{"query":"motor","sort":"relevance","limit":25}
```

In UI and SDK clients, pass `next_after` unchanged as `after` on the next
request, with the same scope, query, sort and (if present) class revision
and criteria. Display an empty first page with `truncated: false` as no match;
`next_after: null` ends the current traversal. A successful page from this
implementation has `truncated: false`, even with more pages. On older owners,
the classified operation can still return `truncated: true`; treat this as
incomplete coverage even if `next_after` is null. The legacy
`POST /v1/articles:search` remains a bounded, non-pageable lookup for existing
clients. A `503` means the owner could not establish the page: retain the
last successful cursor for retry and surface the unavailable state.

Each page reads one Mongo snapshot. The continuation is stateless and
survives owner restart; it is a position, not a reference to the current
Article name. Catalog changes between pages may move a match across that
position or cause it to reappear; start a fresh traversal after scope/filter
changes or to see the current order. There is no cross-page snapshot or total.

The owner seeks the existing SKU/name search keys in index order (with an
additional name/SKU compound index) and joins only scoped current assignments
when requested. Candidate signatures are verified against actual text;
there is no candidate-count cutoff. It reads batches of at most `limit + 1`,
keeps at most `limit` matches, and seeks one more verified hit to prove
continuation. Broad or collision-heavy searches can still consume more
database work: the per-query database time and overall HTTP deadline bound
that work and return 503 on failure. Mongo sort spill is disabled.

Startup builds the additional index and uses the existing backfill for
pre-search-key Articles and existing assignment-head reconciliation. Registration
and rename continue updating the same keys atomically with the Article.
Rolling back leaves existing data and the extra index readable, but removes
the new text operation and restores bounded classified search on old owners.

## Find catalog Articles by exact classification or numeric interval

With both `master-data.classification.read` and `master-data.article.read`,
call `GET /v1/classification/classes/{id}/revisions/{revision}/articles`.
Use an exact published revision and a definition ID from one of its slots.
For example, append `?attribute_id=<Thread ID>&type=text&value=M8`, or use
the material definition with `type=enum&value=Stainless+steel`. If all three
parameters and `criteria` are omitted, the query lists by class revision alone.

To find stainless M8 screws, pass a single `criteria` query parameter whose
value is the URL-encoded JSON array below (use the actual definition UUIDs).
The [OpenAPI operation `listArticlesByClassification`](../../contracts/openapi/master-data-v1.yaml)
describes the query and response.

```json
[
  {"attribute_id":"<thread UUID>","type":"text","value":"M8"},
  {"attribute_id":"<material UUID>","type":"enum","value":"Stainless steel"}
]
```

For a single numeric filter, encode a one-element `criteria` array, for
example `[{"attribute_id":"<pole pairs UUID>","type":"integer","value":2}]`
for a motor, or `[{"attribute_id":"<mass UUID>","type":"decimal","value":"8.5","unit":"G"}]`
for a screw. Integers are JSON whole-number literals in the signed 32-bit
range. Decimals use the same canonical strings as saved assignments: up to
18 integer digits and six fractional digits, no sign, leading zeroes, exponent,
or trailing fractional zeroes. The unit code must exactly equal the definition's
unit. Use the existing single-filter parameters for one text or enum filter.

For a buyer looking for motors with one to four pole pairs, use
`[{"attribute_id":"<pole pairs UUID>","type":"integer_interval","min":1,"max":4}]`.
For fasteners with a nominal mass from 8.5 to 10 grams, use
`[{"attribute_id":"<mass UUID>","type":"decimal_interval","min":"8.5","max":"10","unit":"G"}]`.
Each interval includes both endpoints; a point interval (`min == max`) is
valid. The explicit criterion type opts in, with no change to the response
shape. Both endpoints must use the exact equality filter's numeric format
and, for decimals, one exact registered unit code. Conversion is unsupported,
including between registered units of the same kind. A query in another unit
returns 422 rather than an empty answer. For a service Article without a
recorded numeric slot, class-only listing still works and intervals cannot
match that missing value.

To combine filters, use two to four distinct definition IDs from the class
revision in the path. Intervals can be combined with exact criteria or other
intervals in any order. Each criterion must match its named slot in the same current assignment.
An unknown optional value can appear in the unfiltered list but never matches
any criterion, even if another slot holds a matching value. An explicit
integer `0` or decimal `"0"` in the definition's unit can match. There is no
trimming, case folding, rounding or similarity inference.
A missing class revision in scope returns 404. A well-formed criterion with
reversed endpoints or an incompatible slot, type, value or unit returns 422. Partial or malformed
filters (including invalid JSON value types or out-of-range integers),
duplicate definition IDs, mixing `criteria` with the single-filter parameters,
and a decoded `criteria` value exceeding 8192 bytes return 400.

An Article appears only if its **current assignment** pins the requested class
revision. Publishing a new class revision does not move existing assignments.
After a new assignment is saved, the superseded one remains readable by its
exact revision but cannot match the catalog filter. Each result carries its
Article summary and the `assignment_revision` observed by the lookup. The
page follows the same UUID cursor rules as discovery, ordered by Article ID,
with the same limits and no shared snapshot. The lookup uses scoped compound
indexes on current assignments, with one same-slot typed equality predicate
per criterion and at most one extra match for continuation. For a conjunction,
the owner probes at most 256 records per criterion in the remaining scoped
cursor range to prefer a rare or absent indexed value. The other predicates
are checked against the selected current rows. If all criteria are common,
MongoDB may still examine many entries in the selected exact index range;
the existing database and operation deadlines apply (503 on timeout).
The same exact index serves numeric equality: integers use the stored BSON
Int32 and canonical decimals use exact string comparison under simple collation.
The unit is checked by the definition and by a residual predicate within the
same indexed slot; it does not need an additional index key. Numeric filtering
requires no data migration or reindex; rolling back numeric filtering leaves
numeric assignments readable.

Queries containing an interval use the existing tenant/organization/class
revision/Article ID index in cursor order. MongoDB applies integer bounds to
the BSON integer in the named slot. For decimals, it converts the named slot's
canonical string to Decimal128 at query time (at most 24 significant digits;
Decimal128 supports 34), then compares numerically in that same slot. Missing
or unconvertible values cannot match. This preserves existing rows, nominal
types, equality indexes and equality-only plans. A previous owner rejects
the new criteria without requiring a data rollback or reindex.

The interval bounds do not narrow the index scan: MongoDB walks the selected
scope and class revision after the cursor until it finds one extra match or
exhausts the slice. Sparse matches can therefore scan the entire remaining
class revision without a blocking sort or an application-side scan. The
10,000-Article NovaMotion rehearsal spans six companies; it is a dataset size,
not a per-class limit or interval benchmark. The existing per-assignment cap
of 16 slots, per-query cap of four criteria, and two-second database and
five-second operation deadlines bound work; a timeout returns 503 rather
than a partial page. A larger same-class workload should be measured before
considering a numeric projection or new index.

The owner reads Article summaries by scoped ID for the returned page.
The results carry no price or stock facts.

The [disposable NovaMotion v1 rehearsal](../../tests/integration/novamotion_scenario.py)
seeds the class and definitions through
the owner HTTP API, assigns the existing `NM-SCREW` (M8, Stainless steel)
without changing its Article, and registers `NM-CLASS-SCREW-BRASS` (M8, Brass)
and `NM-CLASS-SCREW-UNKNOWN` (Stainless steel, thread unconfirmed). The
fixture uses stable definition/class IDs and Article SKUs. A replay verifies
the exact saved facts and reuses the same Article IDs; on a fresh stack the
two new Articles receive new owner-assigned IDs. The conjunction matches only
`NM-SCREW`, including on replay. No additional inventory or
pricing facts are seeded. Read-only UI discovery is tracked separately
in [UI #202](https://github.com/erp4us-org/erp4us-ui/issues/202) against #466.

## Boolean nominal facts and v1 clients

[#485](https://github.com/erp4us-org/erp4us/issues/485) lets a steward record
whether an Article is galvanized. Create a definition with
`"constraint":{"type":"boolean"}` and assign
`"nominal":{"type":"boolean","value":false}` when the answer is known to be
no. Both JSON booleans satisfy a required boolean slot. Omit an optional
slot when its value is unknown. Null, strings, numbers, and unit fields are
invalid. A nominal fact such as recorded food-contact approval does not
establish certification or make a regulatory decision.

Use `X-Erp4us-Classification-Types: boolean` when creating a boolean
definition, publishing or assigning a class revision with a boolean slot,
reading boolean definitions or assignments with recorded boolean values, or
filtering for a boolean value. For example, URL-encode
`[{"attribute_id":"<galvanized UUID>","type":"boolean","value":false}]`
as `criteria`. Combine it with other typed criteria using the existing
same-assignment AND semantics. The legacy single-filter parameters remain
text/enum only. BSON stores and matches the boolean directly in the existing
exact index; missing values never match either boolean.

The [Workspace discovery decoder](https://github.com/erp4us-org/erp4us-ui/blob/045decbdde2318370749560bbfba83295fe5b07f/src/article-classification-api.ts)
accepts only text, integer, decimal and enum and rejects an entire attribute
page if a single definition fails to decode. The
[assignment client under review](https://github.com/erp4us-org/erp4us-ui/blob/98e4bfc481a87e1dd1660a6a6c76cc77efb91595/src/article-classification-api.ts)
also rejects an unrecognized nominal type. Adding a variant unconditionally
would break those readers. The optional header keeps existing v1 clients on
their documented types:

- Attribute discovery without the header excludes boolean definitions before
  pagination. Keep the header choice fixed when following `next_after`.
- Exact reads of boolean definitions and reads of assignments containing
  boolean values return 406 without the header. The owner returns the whole
  record on opt-in; it does not strip values, return a historical fallback or
  report a recorded fact as unknown. Class and catalog summary shapes remain
  unchanged; an old client can see a class but cannot resolve its boolean slot.
- Boolean-dependent writes and filters without the header return 422. This
  includes replacing an assignment on a boolean-bearing class even if the
  replacement omits all boolean slots. The header does not grant authorization.

Do not add boolean to the shared demo seed or activate boolean classes in
existing profiles until Workspace support is coordinated. No data migration
or reindex is needed. If rolling back before boolean support, preserve the
records. The earlier owner cannot decode boolean records, and attribute
discovery in scopes containing them can fail when a page reaches one.
Keep a boolean-aware owner in scopes using boolean classification. Legacy
Article operations remain independent of classification.

## Inclusive numeric definition bounds

[#490](https://github.com/erp4us-org/erp4us/issues/490) lets a Master Data
steward bound a reusable integer or exact-decimal definition. For example:

```json
{"name":"Motor pole pairs","constraint":{"type":"integer","range":{"min":1,"max":8}}}
```

```json
{"name":"Board moisture","constraint":{"type":"decimal","unit":"PCT","range":{"min":"0","max":"19.125001"}}}
```

`PCT` is an example registered unit code; use the unit registered in the
verified scope. Both bounds are required when `range` is present and `min`
must be less than or equal to `max`. Endpoints are inclusive. Integer bounds
are signed 32-bit JSON integers. Decimal bounds use the same canonical,
nonnegative decimal strings as nominal values, with at most 18 whole digits
and six fractional digits. Both bounds use the definition's unit; values in
another unit are rejected. There is no rounding or conversion.

Send `X-Erp4us-Classification-Constraints: numeric-range` for bounded
attribute writes and definition discovery. It is independent of the Boolean
opt-in and grants no permission. Without it, attribute list and resolution
exclude bounded definitions before pagination or matching, exact definition
reads (including localized reads) return 406, and bounded definition writes
return 422. Keep the same opt-ins across pages. Existing unbounded definitions,
class bodies, assignments and catalog response shapes are unchanged.

A known nominal value must satisfy the immutable bounds before the owner can
save the assignment or its current projection. To record an unknown optional
value, omit that slot from `values`; do not send `null` or substitute zero.
An omitted required slot is invalid. The same definition ID always resolves
to the original bounds. To change bounds, create a new definition ID and
publish a class revision referencing it; historical assignments still resolve
through their original class revision. Duplicate writes retain the existing
409 and readback behavior.

Definition bounds validate a single recorded nominal fact. Catalog exact
values and interval endpoints may extend outside those bounds; only recorded
values can match. Recording an interval as the nominal value is unsupported.

No migration or index change is required. Once bounded definitions are in
use, retain a range-aware owner: an earlier owner cannot decode these
definitions. Shared demo seeds and frozen Alpha.3 are unchanged.

## Multi-select definitions and exact membership

For a timber board, a steward can define the available surface treatments
once and reuse the definition in several board classes:

```json
{"name":"Surface treatments","constraint":{
  "type":"multi_select","allowed_ids":["oiled","sanded","sealed"],"max_selections":2
}}
```

Send `X-Erp4us-Classification-Multi-Select: true` on definition creation,
discovery and reads, class publication and assignment writes for classes
with such a slot, assignment reads of recorded selections, and membership
queries. The Boolean and numeric range headers are independent. Without the
multi-select header, discovery excludes these definitions before pagination
or term matching; exact and localized definition reads and assignment reads
containing recorded selections return 406; dependent writes and filters
return 422. Class and catalog summary shapes remain unchanged. The header
does not grant permission.

The definition accepts 1–16 distinct choice IDs. An ID starts with a lowercase
ASCII letter, followed by up to 31 lowercase ASCII letters, digits, hyphens
or underscores. `max_selections` is required and must be 1–8 and no greater
than the number of allowed IDs. A nominal value such as
`{"type":"multi_select","values":["sanded","oiled"]}` records a set. The owner
rejects duplicates, unknown IDs, an incompatible type, and selections above
the definition's bound. It sorts both ID arrays in ascending ASCII order on
write and returns that order. There is no trimming or case folding. An
explicit `values: []` means *known none* and satisfies a required slot; an
omitted optional slot means *unknown*. For a consulting service with no
surface treatment specification, leave the Article unclassified.

With both existing read grants, add
`?attribute_id=<definition UUID>&type=multi_select&value=oiled` to the exact
class revision's `/articles` URL. A current assignment matches if the named
slot contains `oiled`, including when other choices are recorded. An unknown
slot, recorded empty set or a match in another slot does not qualify. Only
one membership filter is supported; it cannot be combined with `criteria`.
The existing cursor and revision rules apply.

Change a vocabulary or limit by creating a new definition ID and publishing
a new class revision. Existing definitions and assignments stay immutable.
On an uncertain write, reopen the exact revision and compare canonical IDs;
repeating the occupied revision returns 409. The owner indexes scoped
membership keys in the transactionally maintained current rows; those keys
travel with the immutable assignment and are recovered when startup rebuilds
current rows. Existing records need no backfill. Once multi-select records
exist, retain a multi-select-aware owner for classification: older binaries
cannot decode those records. Ordinary Article flows remain independent.

## Preview a proposed nominal assignment

For [#509](https://github.com/erp4us-org/erp4us/issues/509), use
`master-data.classification.assign` to send the complete proposed assignment
to `POST /v1/articles/{id}/classification/revisions/{revision}/preview`.
Use the next assignment revision and the same body and opt-ins as the
assignment PUT. The owner checks the existing scoped Article and resolves the
exact published `class_id` and `class_revision`. A newer published class does
not replace the requested revision. An existing assignment can stay on its
class revision or move forward on the same class.

A successful check returns `{"valid":true}`. A rejected slot returns HTTP
200 with `valid: false`, a stable `reason` and the `attribute_id`. For example,
`outside_bounds` identifies the pole-pair slot when a motor's count exceeds
its definition; `incompatible_value` identifies a treatment slot when the
proposed selection exceeds its limit. The result reports the first error
only and returns no nominal values. A body with invalid fields, an incompatible
class reference or a missing opt-in returns a 422 problem. A missing Article
returns 404, a stale or skipped assignment revision returns 409, and callers
without a grant in the selected scope receive 403.

An omitted optional slot is unknown. A zero, `false`, or an explicit empty
multi-select set is a known value. Required slots, type, unit, enum choices,
numeric bounds and multi-select constraints are checked even on preview.
Preview does not append history, update the current assignment or reserve
a revision. PUT revalidates using the same rules and still handles competing
writes. The assign grant does not authorize publishing definitions or classes.
This additive endpoint needs no migration; rolling back removes the endpoint
and leaves saved assignments intact.

## Discover facets of a class revision

`GET /v1/classification/classes/{id}/revisions/{revision}/facets` tells a
catalog screen which filters exist and what values are in use, so it need not
page through every Article. It needs both `master-data.classification.read`
and `master-data.article.read`. The optional `criteria` parameter (0–4
criteria, same shape as the article list) narrows the summary to the Articles
that list would return.

Per class slot, in class order, the response gives `recorded` (Articles with a
value) and `unknown` (matching Articles without one). Enum, boolean and
multi-select attributes list every allowed value with an exact count, zero
included. Integer and decimal attributes report the exact minimum and maximum
and the definition unit; decimals are compared exactly, never as floats. Text
attributes report counts only, because free text is not a facet vocabulary.
Boolean, multi-select and bounded numeric attributes appear only with their
usual opt-in headers.

The summary reads the current assignments of that revision once, with a
2-second database limit (503 rather than a partial answer). Counts are not
cached or a snapshot across requests. The synthetic proof
[`article_attributes.py`](../../tests/integration/article_attributes.py)
measured a median of about 12 ms over 300 classified Articles on a local
single-node replica set; that is not a capacity claim.

`article_attributes.py` also shows the customer path with no source change:
screws (material, thread, length, weight), motors (pole pairs, voltage,
power) and timber (species, grain, thickness, moisture) are defined through
the API, assigned, validated (type, unit, choices, required slots), filtered
in combination, edited concurrently (one winner, one 409) and read back after
a restart, next to historical Articles that have no attributes.

Not provided: unit conversion (units are exact registered codes and mismatches
are rejected), sorting by an attribute value, and class hierarchies; a class
is the category, as in #435. Those belong to follow-up requirements.

Broader facets, unit conversion and Article detail integration belong to #437.
External taxonomy mapping and measured facts are separate. Before allowing
reclassification or revisions of an attribute under the same ID: what
compatibility and migration rules should preserve the meaning of existing
assignments and saved filters?
