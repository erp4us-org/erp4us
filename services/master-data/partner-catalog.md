# Customer and supplier catalog (Master Data HTTP v1)

Use the [owner OpenAPI](../../contracts/openapi/master-data-v1.yaml) with the
verified tenant and organization selected for the workspace. A user can find
`NOVA-SUP-014` by `nova-sup-01` or by a name such as `große werk`, then open the
record using the returned `id`. A supplier-only record needs no customer role.
A dual-role partner appears in both views with the same ID and revision.

| UI or SDK action | Owner operation | Grant |
|---|---|---|
| Browse or filter one view | `GET /v1/partners?role=supplier&query=nova-sup-01&sort=name&limit=25` | `master-data.partner.read` |
| Open row | `GET /v1/partners/{id}` | `master-data.partner.read` |
| Create | `POST /v1/partners:register` | `master-data.partner.register` |
| Edit name or existing profile details | `POST /v1/partners/{id}/update-details` | `master-data.partner.details.write` |
| Edit billing and delivery addresses together | `POST /v1/partners/{id}/set-addresses` | `master-data.partner.addresses.write` |
| Add a role | `POST /v1/partners/{id}/assign-role` | `master-data.partner.roles.assign` |

Omit `query` for browse and omit `role` for both roles. Text matches a whole
code or code prefix, a normalized whole name, or all normalized name tokens
or token prefixes. Partial prefixes require at least two characters. Matching is
case-insensitive and normalizes Unicode names (including `ß` as `ss`). It does
not match arbitrary substrings or spelling variants. The separate ranked
`POST /v1/partners:search` remains available for bounded suggestions.

Use the full page in server order. `sort=code` is the default; `sort=name`
uses the saved name in ascending binary order and code to break ties. If
`next_after` is non-null, send it as `after` and, for name order, also send
the final row's exact `name` as `after_name`. Keep the same scope, filters
and sort, and restart when any changes. Creates, edits and role assignments
can move rows between live pages. An empty successful page is distinct from
403 (denied) or 503 (unavailable).

Create with a scoped unique `code`, `name`, one or both `roles` and optionally
the complete v1 `profile`. Use the 201 response's `Location` and `revision`.
To edit, send the revision last read:

```json
{
  "expected_revision": 3,
  "name": "Große Werke Service",
  "profile_details": {
    "contact": "Dispatch",
    "payment_days": 30,
    "currency": "EUR",
    "language": "de"
  }
}
```

Omit `profile_details` (or send `null`) for a name-only edit. When supplied,
the four fields replace the corresponding values together; addresses are
preserved. Adding or removing a profile after registration is outside this
slice, as are code reassignment, role removal and deletion. This does not
change how consuming owners use or retain document snapshots.

After a 204, a 409 or an uncertain write outcome, read the current partner
before submitting a further change. A 409 can also indicate a duplicate
code, an already assigned role or an attempt to edit a missing profile.
An authorized caller sees 404 for an ID absent from the selected scope.

Older clients can keep using the existing request and response forms. The
owner creates a scoped name/code index at startup and reuses the existing
partner search keys. The edit refreshes those keys atomically with the
name and revision. Rolling back removes the new interface; earlier binaries
can read the edited records with the same v1 shape and existing search keys.
