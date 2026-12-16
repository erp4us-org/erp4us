# Master Data

Owns articles (SKU, name, units, classification, lifecycle, standard-part policy, substitutions,
images) and business partners (customers and suppliers, with profile and addresses). Other services
read these through the HTTP API and keep their own snapshots in documents.

## Run and test

`master-data` (no argument) serves the HTTP API, by default on `127.0.0.1:8080`.
`seed-preview-catalog-v1` and `seed-preview-partners` seed synthetic data (the catalog seed refuses
to run unless `ERP4US_DISPOSABLE_CATALOG_SEED=1`).

```sh
cargo test -p master-data
cargo build -p master-data && python3 tests/integration/article_pim.py   # also partner_catalog.py, partners.py, article_*.py
```

## HTTP API

Contracts: `contracts/openapi/master-data-v1.yaml` and `master-data-identity-directory-v1.yaml`.

- Articles: `GET /v1/articles` (browse by SKU or name), `POST /v1/articles:search` (ranked text),
  `GET /v1/articles:find-by-sku`, `POST /v1/articles:catalog` (combined filters),
  `POST /v1/articles:register`, `/v1/articles/{id}` with `rename`, `management`,
  `management-history`, `change-lifecycle`, `set-policy`, `set-commercial` (kind, prices,
  preferred supplier with lead time and supplier article number), `substitutions`, `images`,
  `versions` (list, draft, `files`, `release`)
- Classification: `/v1/classification/classes/{id}/revisions/{revision}/articles` (+ `:search`)
- Company profile (the letterhead of every business document): `GET`/`PUT /v1/company-profile`
  with the expected revision, `GET /v1/company-profile/logo?revision=`; the logo is a Documents
  PNG or JPEG version, read once with the caller's credentials and stored normalized
- Import (customers and suppliers, or Articles, from one CSV or XLSX file in a fixed column
  template): `POST /v1/imports` checks the file and stores its dry run (new, changed, unchanged or
  error per row), `GET /v1/imports/{id}`, `POST /v1/imports/{id}/apply` writes the good rows;
  partners match by code, Articles by SKU, so a second import creates nothing; an empty cell keeps
  the stored value and only `-` clears an Article price or preferred supplier
- Partners: `GET /v1/partners?role=&query=&sort=`, `POST /v1/partners:search`,
  `POST /v1/partners:register`, `/v1/partners/{id}` with `update-details`, `set-addresses`,
  `assign-role`

Grants follow `master-data.<object>.<action>`, e.g. `master-data.article.read`,
`master-data.article.register`, `master-data.article-lifecycle.write`,
`master-data.partner.read`, `master-data.partner.register`.

## Configuration

| Variable | Meaning |
|---|---|
| `MASTER_DATA_MONGODB_URI` | MongoDB (own database) |
| `ERP4US_IDENTITY_POLICY`, `ERP4US_ISSUER_JWKS` | Grants and token verification keys |
| `ERP4US_BIND` | Listen address (default `127.0.0.1:8080`) |
| `MASTER_DATA_IMAGE_STORAGE_ENDPOINT`, `_BUCKET`, `_REGION` (default `us-east-1`), `_ACCESS_KEY_ID`, `_SECRET_ACCESS_KEY_FILE` | S3-compatible image storage; without it image routes return `503` |
| `MASTER_DATA_DOCUMENTS_AUTHORITY` | Documents `host:port` for company logos; without it a new logo returns `503` |
| `MASTER_DATA_IMAGE_MAX_BYTES` | Per-image limit, 1 KiB–25 MiB (default 5 MiB) |
| `MASTER_DATA_IMAGE_SWEEP_SECONDS` | Orphaned-object sweep interval, 1–3600 (default 30) |
| `MASTER_DATA_KEYCLOAK_DIRECTORY_CLIENT_ID`, `MASTER_DATA_KEYCLOAK_DIRECTORY_SECRET_FILE` | Optional user directory lookup |
| `MASTER_DATA_SESSION_DISPLAY_NAMES`, `MASTER_DATA_SESSION_SCOPE_NAMES` | Optional display names for the session endpoint; without a scope name, a grant is named after its company profile's legal name |
| `ERP4US_SEED_TENANT`, `ERP4US_SEED_ORGANIZATION`, `ERP4US_SEED_ACTOR`, `ERP4US_NOVAMOTION_PROFILE` | Seed commands only |

## Invariants

- SKUs (uppercase, 1–32 of `A-Z0-9-`) and partner codes are unique per tenant and organization and
  cannot be changed. Every write carries the expected revision; stale writes get `409`.
- Lifecycle: draft, active, phase_out, blocked, obsolete. Draft cannot be reached again, obsolete is
  terminal; phase_out, obsolete and blocked need a reason. Only active articles can be preferred. Nothing is deleted.
- Substitutions are explicit and directional; cycles and self references are rejected. The service
  recommends a replacement but never applies one.
- Versions: every Article starts at a released v1.0. A draft is released with one question, "Can
  the new part replace the old one everywhere?": yes gives the next minor (v1.1), no the next major
  (v2.0). The highest released version is the Article's `current_version`. One draft per Article.
- Image bytes are only served through the service, after an authorization check.
