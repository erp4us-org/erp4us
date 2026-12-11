# Master Data Article catalog (HTTP v1)

A catalog reader can open the Article list with an empty search box, find a
motor without knowing its SKU and follow a result to the Article detail. An
authorized editor can then rename it using the revision they read. A service
Article can use the same flow without stock, a warehouse or a classification.

The [owner OpenAPI](../../contracts/openapi/master-data-v1.yaml) is the wire
contract. These examples use shell variables for the API base URL (`API`),
a bearer token (`TOKEN`) and the selected tenant and organization UUIDs.
The owner verifies the token, both scope headers and the operation grants.

```sh
owner() {
  curl -sS -H "Authorization: Bearer $TOKEN" \
    -H "X-Erp4us-Tenant: $TENANT" \
    -H "X-Erp4us-Organization: $ORGANIZATION" "$@"
}
```

## Browse, search and open a result

| Need | Operation | Limits and order |
|---|---|---|
| Empty search box, optional SKU prefix or exact name | `GET /v1/articles` | 1–50 rows (default 25); binary ascending SKU or binary ascending name then SKU |
| Text such as `motor`, `servo mot` or `motro` | `POST /v1/articles:search` | 1–20 results (default 10); relevance then SKU, with a truncation flag and no continuation |
| Known exact SKU | `GET /v1/articles:find-by-sku?sku=NM-MOTOR` | One result or 404; case-sensitive |
| Published class revision, exact attributes or intervals | `GET /v1/classification/classes/{id}/revisions/{revision}/articles` | 1–50 rows (default 25); ascending Article UUID |
| Partial SKU/name and typed facets together | `POST /v1/classification/classes/{id}/revisions/{revision}/articles:search` | 1–50 rows (default 25); exact SKU first, then relevance (default), name or SKU |

```sh
owner "$API/v1/articles"
owner "$API/v1/articles?sort=name&limit=1"
owner --get "$API/v1/articles" \
  --data-urlencode 'sort=name' --data-urlencode 'limit=1' \
  --data-urlencode 'after=NM-MOTOR' --data-urlencode 'after_name=Servo motor'

owner "$API/v1/articles:search" -H 'Content-Type: application/json' \
  --data '{"query":"motor","limit":10,"exact_sku_first":true}'
owner "$API/v1/articles/93ab6547-59f9-4372-9abb-d43515ef0304"
```

The second request illustrates name order; the third assumes the last item
was `{"id":"93ab6547-59f9-4372-9abb-d43515ef0304","sku":"NM-MOTOR","name":"Servo motor","revision":1}`
and `next_after` was `"NM-MOTOR"`. Use the actual response: when `next_after`
is non-null, send it as `after` and, for name order, also send the final
item's exact `name` as `after_name`. Keep the same scope, sort and filters.
For SKU order, send only `after`. `sku_prefix` and exact `name` can be used
together with either sort. These are live pages: concurrent inserts or
renames can move records across the cursor. Restart pagination after a sort,
filter, or scope change. Search and classification summaries also return
the Article's `id` for the same detail route; retain its scope when linking.

Send a nonblank search term of up to 120 characters and eight normalized
tokens. With `exact_sku_first: true`, an exact ASCII-case-insensitive SKU
comes first even if many Articles have the same name. Omit the option for
the original whole-field (case-sensitive, then normalized) ranking.
Token, prefix (two or more characters) and one-edit matches follow.
Search normalizes case, Unicode
composition and German `ß`/`ss`. For instance, `GROSSER motor` can match
`Großer Motor für Förderanlage`. Typo matching applies to terms of 4–32
characters with a letter; it supports a substitution, insertion, deletion
or adjacent transposition. It does not split compounds or match arbitrary
infixes. Bounded candidates can make results incomplete: show `truncated`
and offer to refine the query. A successful empty list or a search with
`"matches":[],"truncated":false` means no match; a 503 means the owner
could not supply results.

## Filter a class revision

Use the class and attribute IDs from [classification discovery](../../docs/development/article-classification.md).
The following illustrative variables identify a published motor class (`CLASS`),
its integer pole-pair definition (`POLES`), and its enum lifecycle definition
(`LIFECYCLE`). The revision and exact enum values must exist in the selected scope.

```sh
catalog="$API/v1/classification/classes/$CLASS/revisions/1/articles"
owner "$catalog"
owner --get "$catalog" --data-urlencode \
  "criteria=[{\"attribute_id\":\"$POLES\",\"type\":\"integer_interval\",\"min\":2,\"max\":4}]"
owner --get "$catalog" \
  --data-urlencode "attribute_id=$LIFECYCLE" --data-urlencode 'type=enum' \
  --data-urlencode 'value=Phase-out'
owner --get "$catalog" --data-urlencode \
  "criteria=[{\"attribute_id\":\"$POLES\",\"type\":\"integer_interval\",\"min\":2,\"max\":4},{\"attribute_id\":\"$LIFECYCLE\",\"type\":\"enum\",\"value\":\"Phase-out\"}]"
```

This view needs both `master-data.article.read` and
`master-data.classification.read`. It filters only current assignments pinned
to the specified class revision. Integer and exact-decimal intervals are
inclusive; decimal endpoints are canonical strings in the exact registered
unit, without unit conversion. Unknown values do not match. `next_after`,
when present, is an Article UUID and goes into `after`.

A steward can define an optional enum with the constraint
`{"type":"enum","allowed_values":["Active","Phase-out"]}` and include the
definition in a class revision. The assigner sets its explicit value on an
Article's classification; unassigned or unknown values do not become
`Active` by default. This is a class-scoped lifecycle **facet**. The base
Article has no global lifecycle field or blocked-use policy (see #436).

The classification GET does not take text or sort parameters. Use the
combined search below for text and facets. Stock, prices and a global
lifecycle filter are outside these Article operations.

## Find text within a class revision and its facets

For example, find a bolt by a partial name and narrow by its M8 thread,
stainless steel material and exact nominal mass. The IDs and enum spelling
come from the selected published class revision; these are illustrative:

```sh
owner "$API/v1/classification/classes/$FASTENERS/revisions/1/articles:search" \
  -H 'Content-Type: application/json' --data "{
    \"query\":\"bol\",
    \"criteria\":[
      {\"attribute_id\":\"$THREAD\",\"type\":\"text\",\"value\":\"M8\"},
      {\"attribute_id\":\"$MATERIAL\",\"type\":\"enum\",\"value\":\"Stainless steel\"},
      {\"attribute_id\":\"$MASS\",\"type\":\"decimal_interval\",\"min\":\"8.5\",\"max\":\"10\",\"unit\":\"G\"}
    ],
    \"sort\":\"name\",\"limit\":25
  }"
```

The request accepts 0–4 distinct attribute IDs and shares the existing
classification GET's exact and inclusive interval semantics. Boolean
criteria require `X-Erp4us-Classification-Types: boolean`. Single-choice
containment for multi-select slots remains on the classification GET.
Both Article and classification read grants are required. The exact
published revision can be historical, but only current assignments pinned
to it are eligible.

The response contains `items` (each with `id`, `sku`, `name`, `revision`
and `assignment_revision`), `next_after` (an object with `sku` and `name`,
or `null`) and `truncated` (boolean). To continue, send `next_after` as
`after` in the same request. Keep the scope, revision, text, facets and
sort unchanged; restart at the first page when they change. An exact
ASCII-case-insensitive SKU that satisfies the facets comes first for all
sorts. Remaining results use ascending relevance rank then SKU, binary
name then SKU, or binary SKU according to `sort`. These live reads
are stable on an unchanged catalog; renames or assignment changes between
requests can change the results.

MongoDB first applies all facets. The owner evaluates text against up to
128 of those assignments in Article UUID order and independently checks
an eligible exact SKU when more assignments exist. The existing text and
facet indexes are on separate collections; a complete relevance or name
sort would require joining and ranking an unbounded set on every page.
The owner uses the same
candidate window on every page of an unchanged catalog. `truncated: true`
means more than 128 assignments satisfied the facets; show that results
may be incomplete and let the user refine the facets, including when
`items` is empty or `next_after` is `null`. The normal page limit does not
set `truncated`. An empty first page with `truncated: false` means no
match; on a continuation it means no further matches.

Malformed payloads, duplicate attribute IDs and invalid paging return 400.
Missing or invalid identity returns 401, missing grants 403, and a class
revision absent from the verified scope 404. Invalid text and incompatible
criteria (including wrong types, wrong units and reversed intervals) return
422. Storage failures or timeout return 503; show these as unavailable.
Clients can continue using the existing browse, search and class GETs on
deployments that do not yet have the combined operation. There is no data
migration; rolling back simply removes the new endpoint.

## Create, read and edit

```sh
# Requires master-data.article.register. Read the id and revision from 201.
owner -i "$API/v1/articles:register" -H 'Content-Type: application/json' \
  --data '{"sku":"CAT-MOTOR-01","name":"Servo motor for conveyor"}'

# ARTICLE is the returned id (the same path as the Location header).
owner "$API/v1/articles/$ARTICLE"

# Requires master-data.article.rename. Use the actual revision just read.
owner "$API/v1/articles/$ARTICLE/rename" -H 'Content-Type: application/json' \
  --data '{"expectedRevision":1,"name":"Servo motor for roller conveyor"}'
owner "$API/v1/articles/$ARTICLE"
```

Registration validates an uppercase SKU (1–32 ASCII letters, digits or
hyphens) and a nonblank name (1–120 characters, no ASCII controls). It
records the verified creator and commits the existing registration event
alongside the Article. Duplicate SKUs in the scope return 409. Rename only
changes the name, refreshes the search keys and increments the Article
revision. After a stale 409 or an uncertain write outcome, read back before
retrying. SKU, scope and creator cannot be changed through rename. Malformed
requests return 400, invalid values return 422, missing/invalid credentials
return 401, missing grants return 403, and unknown or out-of-scope detail IDs
return the same 404 when the caller can act in the selected scope.

Name ordering uses the existing `(tenant_id, organization_id, name, sku)`
index; exact SKU uses the existing unique scoped SKU index. There is no data
migration or backfill added by these operations. Earlier binaries still
read the same data. Consumers must omit `sort=name` and `after_name` when
using an earlier deployment, and omit `exact_sku_first` from search bodies.
