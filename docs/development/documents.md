# Documents service

The Documents service stores business documents (datasheets, drawings, certificates) as immutable, checksum-verified versions in private S3-compatible storage with metadata in its own MongoDB database. It implements DOC-001 (Roadmap 14, issue #17). The contract is [`documents-v1.yaml`](../../contracts/openapi/documents-v1.yaml). Only the Documents service, its contract, test and minimal wiring (workspace member, optional service-catalog entry, CI step) are added; no other service changes.

## What a user can do

| Task | Call | Grant |
| --- | --- | --- |
| Declare an upload (new document or new version) | `POST /v1/documents/uploads` | `documents.upload` |
| Send the bytes, then publish | `PUT …/uploads/{id}/content`, `POST …/finalize` | `documents.upload` |
| Open a document and its history | `GET /v1/documents/{id}`, `…/versions`, `…/versions/{n}` | `documents.document.read` |
| Search, filter, sort, page | `GET /v1/documents` | `documents.document.read` (+ `documents.directory.read`, or an owner-authorized `entity_kind`/`entity_id`) |
| Get a short-lived download | `POST …/versions/{n}/download-grants`, then `POST /v1/documents/downloads/redeem` | `documents.version.read` |
| Edit title, description, category | `PATCH /v1/documents/{id}` | `documents.metadata.write` |
| Add or remove a business reference | `POST …/links`, `DELETE …/links/{kind}/{id}` | `documents.link.write` |
| Manage categories | `GET`/`POST /v1/documents/categories` | `documents.document.read` / `documents.category.manage` |
| Read the audit trail | `GET …/audit` | `documents.audit.read` |

Every call is scoped by the verified tenant and organization. A permission that is missing in the scope returns 403; an object that does not exist, belongs to another scope, or is not authorized by its owner returns 404.

## Example: a motor datasheet

```
POST /v1/documents/uploads
  {"command_id":"ds-1","file_name":"motor.pdf","media_type":"application/pdf","size_bytes":360,
   "sha256":"…","document":{"title":"Servo motor datasheet","references":[{"kind":"article","id":"<article>"}]}}
PUT  /v1/documents/uploads/{upload}/content        (Content-Type: application/pdf, the bytes)
POST /v1/documents/uploads/{upload}/finalize       → 201 {document, version 1}
POST /v1/documents/uploads  {…, "document_id":"<document>", "expected_version":1}   (revision B)
POST /v1/documents/{document}/versions/1/download-grants → {grant, redeem_path, expires_at}
POST /v1/documents/downloads/redeem {"grant":"…"}  → the verified bytes + X-Document-Sha256
```

## Rules

- **References never authorize.** Each reference kind is mapped to its owner's read endpoint (`DOCUMENTS_ENTITY_OWNERS`, for example `article` to Master Data `GET /v1/articles/{id}`). The service forwards the caller's own bearer token and scope headers. Only a 200 allows; 401, 403, 404 and 422 hide the object; a timeout or any other answer fails closed with 503. A document is readable if at least one reference is authorized, and every new reference must be authorized. A kind without a configured owner is rejected, so a document cannot be attached to something nobody can authorize.
- **Verified content.** Allowed types: PDF, PNG, JPEG, plain text, CSV, JSON, DOCX and XLSX. Size, SHA-256 and a structural check of the file are verified before the object is written and again at finalize and on every download. Bytes that no longer match are never served.
- **Immutable versions.** Finalize writes the document, the next version and the audit row in one MongoDB transaction. Exactly one concurrent finalize wins a given `expected_version`. A repeated stage, content or finalize is a replay and returns the original result.
- **Short-lived downloads.** Storage is never exposed. A grant is a random secret (only its hash is stored), bound to the actor, tenant and organization, and lives `DOCUMENTS_GRANT_TTL_SECONDS` (default 60, at most 900). Redeeming re-checks owner authorization. A copied grant is a 404 plus a denial audit row.
- **Interrupted uploads.** An unreleased upload expires after `DOCUMENTS_UPLOAD_TTL_SECONDS` (default 900). A sweeper marks it abandoned, deletes its object, and deletes it again after a delay to catch a late write. Released objects are never touched. At most 20 live uploads per scope.
- **Metadata concurrency.** `PATCH` and link changes carry `expected_revision`; a stale value returns 409. At most 10 references per document and at least one must remain.

## Configuration

| Variable | Meaning |
| --- | --- |
| `DOCUMENTS_MONGODB_URI` | MongoDB (replica set; database `documents`) |
| `ERP4US_IDENTITY_POLICY`, `ERP4US_ISSUER_JWKS` | Shared identity verification (`erp4us-identity`) |
| `DOCUMENTS_STORAGE_ENDPOINT`, `_BUCKET`, `_REGION`, `_ACCESS_KEY_ID`, `_SECRET_ACCESS_KEY_FILE` | Private S3-compatible bucket (path style); the secret is read from a file |
| `DOCUMENTS_ENTITY_OWNERS` | JSON file: `{"article":{"host":"…","port":8080,"path":"/v1/articles/{id}"}}` |
| `DOCUMENTS_MAX_BYTES` | Per-file limit (default 10 MiB, at most 64 MiB) |
| `ERP4US_BIND` | Listen address (default `127.0.0.1:8100`) |

## Run and test locally

```
cargo build --locked -p documents -p master-data
python3 tests/integration/documents.py
```

The test needs Docker. It starts a disposable MongoDB replica set, the digest-pinned Garage S3 store and the real Master Data and Documents binaries. Run it from the repository root; with `jsonschema` and `PyYAML` installed it also validates live responses against the OpenAPI schemas.

## Missing shared capabilities (coordinated follow-up)

- **Object storage.** `erp4us-sdk` has no shared S3 client; Documents carries its own small wrapper (as Master Data does for article images). A shared, reviewed storage crate would remove both copies.
- **Owner attach contract.** Owners expose only a per-object read endpoint. A dedicated "may attach documents to this object" check, and per-record read endpoints for kinds such as manufacturing records (Manufacturing has none), would make authorization precise. Until then only kinds with a configured owner endpoint can be referenced.
- **Production storage.** The tested server is the Garage fixture. The candidate production S3 server has not passed the image scan, so no production storage is selected or deployed here. Create-only writes (`If-None-Match: *`) are sent, but uniqueness does not depend on them because every attempt writes a fresh key.
- **Events.** No document events are published yet; consumers poll the directory.

## Not in scope

OCR, email ingestion, AI classification and retrieval, retention and legal hold, malware scanning, thumbnails, release or deployment.
