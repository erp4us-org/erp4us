# Documents service

The optional Documents service stores business documents such as motor datasheets as immutable, checksum-verified versions in private S3-compatible storage, with metadata in its own MongoDB database. This is the development slice for DOC-001 ([#17](https://github.com/erp4us-org/erp4us/issues/17)). The API is described in [`documents-v1.yaml`](../../contracts/openapi/documents-v1.yaml).

## What a user can do

| Task | Call | Grant |
| --- | --- | --- |
| Declare an upload (new document or new version) | `POST /v1/documents/uploads` | `documents.upload` |
| Send the bytes, then publish | `PUT …/uploads/{id}/content`, `POST …/finalize` | `documents.upload` |
| Open a document and its history | `GET /v1/documents/{id}`, `…/versions`, `…/versions/{n}` | `documents.document.read` |
| Search, filter, sort, page | `GET /v1/documents` | `documents.document.read` (+ `documents.directory.read`, or an owner-authorized `entity_kind`/`entity_id`); owner read required per result |
| Get a short-lived download | `POST …/versions/{n}/download-grants`, then `POST` to the returned `redeem_path` | `documents.version.read` |
| Edit title, description, category | `PATCH /v1/documents/{id}` | `documents.metadata.write` |
| Add or remove a business reference | `POST …/links`, `DELETE …/links/{kind}/{id}` | `documents.link.write` |
| Manage categories | `GET`/`POST /v1/documents/categories` | `documents.document.read` / `documents.category.manage` |
| Read the audit trail | `GET …/audit` | `documents.audit.read` |

Every call is scoped by the verified tenant and organization. A permission that is missing in the scope returns 403; an object that does not exist, belongs to another scope, or is not authorized by its owner returns 404.

## Example: a motor datasheet

Use the Article UUID returned by Master Data in the same tenant and organization.
The Article steward needs `master-data.article.read`, `master-data.article.rename`
and `documents.upload` to publish a version. With `documents.document.read` and
`documents.version.read`, a reader with Article read access can find and download
that version without edit grants.

```
POST /v1/documents/uploads
  {"command_id":"ds-1","file_name":"motor.pdf","media_type":"application/pdf","size_bytes":360,
   "sha256":"…","document":{"title":"Servo motor datasheet","references":[{"kind":"article","id":"<article>"}]}}
PUT  /v1/documents/uploads/{upload}/content        (Content-Type: application/pdf, the bytes)
POST /v1/documents/uploads/{upload}/finalize       → 201 {document, version 1}
POST /v1/documents/uploads  {…, "document_id":"<document>", "expected_version":1}   (revision B)
GET  /v1/documents?entity_kind=article&entity_id=<article>
POST /v1/documents/{document}/versions/1/download-grants → {grant, redeem_path, expires_at}
POST /v1/documents/downloads/{id} {"grant":"…"}  → the verified bytes + X-Document-Sha256
```

## Rules

- **Owner permissions.** Documents forwards the verified scope headers and caller's bearer over the configured private owner connection. Every current reference must pass the owner's read check for metadata, history, directory results and download. A change to links or content also requires the owner's separate attach check on all affected references. A scope-wide directory grant only permits traversal; hidden rows are skipped, and an unavailable owner fails the page closed. Follow `next_cursor` even after an empty page. Cursors expire after 15 minutes and are scoped to the requester and query.
- **Verified content.** The declared media type must match the upload header. Accept PDF, PNG, JPEG, UTF-8 plain text/CSV and JSON; verify byte count, SHA-256 and the format checks before storing and at finalize. Download verifies the immutable release's length and hash before serving as an attachment. These format checks do not approve document content or scan for malware.
- **Immutable versions.** Finalize writes the document, the next version and the audit row in one MongoDB transaction. Exactly one competing upload can publish the same next version. A retry of that upload returns its released version alongside the current readable document. A concurrent metadata/link edit asks the caller to retry finalization against the current references.
- **Short-lived downloads.** A random path ID identifies the Documents URL; a separate secret in the POST body, the same actor and scope, and current owner authorization are required. The secret is stored only as a hash; the default lifetime is 60 seconds. No URL points to S3. Cross-scope use returns 404, and a copied grant in the same scope also records a denial.
- **Interrupted uploads.** The default expiry is 15 minutes. Upload status reports expiry even if cleanup is still waiting for a write claim to end. Each write claim reserves an unused key. Retries after uncertain storage results allocate another key (up to eight claims per upload). A replaced claim cannot complete or overwrite the replacement. Cleanup atomically marks expired, unreleased uploads abandoned, deletes their exact keys, and retries after a delay. Each bounded cleanup batch handles never-tried and least recently attempted rows first, using a timestamp in MongoDB that survives restart. A failed delete leaves the row eligible for retry and does not prevent attempts on its other unpublished keys. Superseded write keys remain eligible after a successful release and periodic rechecks catch later PUT completions. No cleanup path selects the key of a released version.
- **Metadata concurrency.** `PATCH` and link changes carry `expected_revision`; a stale value returns 409. At most 10 references per document and at least one must remain.

## Configuration

| Variable | Meaning |
| --- | --- |
| `DOCUMENTS_MONGODB_URI` | MongoDB (replica set; database `documents`) |
| `ERP4US_IDENTITY_POLICY`, `ERP4US_ISSUER_JWKS` | Shared identity verification (`erp4us-identity`) |
| `DOCUMENTS_STORAGE_ENDPOINT`, `_BUCKET`, `_REGION`, `_ACCESS_KEY_ID`, `_SECRET_ACCESS_KEY_FILE` | Private S3-compatible bucket (path style); use a regular UTF-8 secret file of at most 4 KiB |
| `DOCUMENTS_ENTITY_OWNERS` | File containing the private owner routes by kind; see the Article example below |
| `DOCUMENTS_UPLOAD_TTL_SECONDS`, `DOCUMENTS_GRANT_TTL_SECONDS`, `DOCUMENTS_SWEEP_SECONDS` | Upload expiry (900 s), download expiry (60 s) and cleanup tick (30 s) by default. Terminal keys are rechecked after one hour. |
| `DOCUMENTS_MAX_BYTES` | Per-file limit (default 10 MiB, at most 64 MiB) |
| `ERP4US_BIND` | Listen address (default `127.0.0.1:8100`) |

```json
{
  "article": {
    "host": "master-data",
    "port": 8080,
    "path": "/v1/articles/{id}",
    "attach_path": "/v1/articles/{id}/document-attach-check"
  }
}
```

Set `host` and `port` to the trusted private Master Data listener. Documents
requires GET 200 for owner reads. For attachment it also requires GET 204 from
the [Master Data v1 decision](../../contracts/openapi/master-data-v1.yaml), which
checks the caller and scoped Article without changing it. A missing `attach_path`
leaves the owner read-only. Owner 401, 403 and 404 are hidden as 404 in Documents;
timeouts and unexpected responses fail closed as 503. Enable `attach_path` after
Master Data supports the decision; remove the setting before rolling that owner
back to keep Article-backed reads available while disabling new attachments.

Documents uses [`erp4us-s3` pinned at `e5a1034`](https://github.com/erp4us-org/erp4us-sdk/tree/e5a1034f11f2c30d913e8af72308d16025673c8f/crates/erp4us-s3) (Apache-2.0) over the existing AWS SDK dependencies. Each operation has one attempt; the connect deadline is 3 seconds and the operation deadline is 15 seconds, including the full GET body. If a PUT result is uncertain, repeat the Documents content request within the upload lifetime; Documents reconciles the claim and uses a fresh key when another PUT is needed. Roll back the Documents adapter and Cargo dependency/lock change together. The bucket, keys, Mongo records and API are compatible without data conversion.

## Retention, audit and recovery

- Keep released metadata, bytes and audit rows for the life of the disposable environment. Neither upload expiry nor S3 lifecycle rules should touch released objects. Keep expired upload records as replay and cleanup tombstones. Mongo removes expired download grants after a one-hour buffer and directory cursors after their expiry; access expires at the stored deadline regardless of TTL scheduling.
- Version release and document/link edits commit their audit row atomically with the metadata. Upload, grant, redemption and denial activity is recorded on a best-effort basis and failures emit a redacted warning where the service can record it. An audit row records the action, scoped actor, timestamp, document/version and a bounded reason. It does not contain document bytes, S3 keys, or grant secrets. Restrict audit access to authorized document readers with `documents.audit.read`.
- Preserve Mongo metadata and its referenced S3 objects together when restoring; suspend cleanup until both have been reconciled. Rollback of this optional service can stop its ingress and sweeper without changing another owner's data. The earlier unmerged draft's grants and directory cursors should be reissued; released documents retain their IDs and bytes. A pending upload with a now-disallowed MIME type expires without publishing.

## Run and test locally

```
cargo build --locked -p documents -p master-data
python3 tests/integration/documents.py
```

Run from the repository root with Docker and synthetic data. The existing CI
`rust` job runs this suite on the PR merge tree for the submitted head. It
starts a disposable MongoDB replica set, the digest-pinned Garage S3 store, and
real Master Data and Documents binaries. It checks read-only and foreign-scope
denials, owner permission withdrawal, competing and immutable versions, and
interrupted writes with retry and orphan cleanup. With `jsonschema` and
`PyYAML` installed it also validates live Documents responses against OpenAPI.

## Follow-up

- **Other entity kinds.** Each owner needs its own published, scoped attach decision before Documents can attach to that kind.
- **Production storage.** The pinned Garage 1.0.1 fixture rejects anonymous reads but does not enforce conditional PUT. The service sends `If-None-Match: *` and reserves a distinct key for each single PUT so its safety does not depend on that header. The fixture still has an authenticated writer capable of overwriting bytes outside Documents; use a private, dedicated bucket and scoped storage identity. An exact production storage artifact and advisory, operational and recovery evidence still need qualification.
- **Cleanup policy.** The cleanup interval for real-data operation remains open under [DOC-001](../requirements/catalog/DOC.yaml). The existing development defaults still apply.
- **Events.** No document events are published yet; consumers poll the directory.

## Not in scope

OCR, email ingestion, AI classification and retrieval, real-data retention/legal hold, malware scanning, thumbnails, release and deployment.
