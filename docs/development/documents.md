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

```
POST /v1/documents/uploads
  {"command_id":"ds-1","file_name":"motor.pdf","media_type":"application/pdf","size_bytes":360,
   "sha256":"…","document":{"title":"Servo motor datasheet","references":[{"kind":"article","id":"<article>"}]}}
PUT  /v1/documents/uploads/{upload}/content        (Content-Type: application/pdf, the bytes)
POST /v1/documents/uploads/{upload}/finalize       → 201 {document, version 1}
POST /v1/documents/uploads  {…, "document_id":"<document>", "expected_version":1}   (revision B)
POST /v1/documents/{document}/versions/1/download-grants → {grant, redeem_path, expires_at}
POST /v1/documents/downloads/{id} {"grant":"…"}  → the verified bytes + X-Document-Sha256
```

## Rules

- **Owner permissions.** Documents forwards the verified scope headers and caller's bearer over the configured private owner connection. Every current reference must pass the owner's read check for metadata, history, directory results and download. A change to links or content also requires the owner's separate attach check on all affected references. A scope-wide directory grant only permits traversal; hidden rows are skipped, and an unavailable owner fails the page closed. Follow `next_cursor` even after an empty page. Cursors expire after 15 minutes and are scoped to the requester and query.
- **Verified content.** The declared media type must match the upload header. Accept PDF, PNG, JPEG, UTF-8 plain text/CSV and JSON; verify byte count, SHA-256 and the format checks before storing and at finalize. Download verifies the immutable release's length and hash before serving as an attachment. These format checks do not approve document content or scan for malware.
- **Immutable versions.** Finalize writes the document, the next version and the audit row in one MongoDB transaction. Exactly one competing upload can publish the same next version. A retry of that upload returns its released version alongside the current readable document. A concurrent metadata/link edit asks the caller to retry finalization against the current references.
- **Short-lived downloads.** A random path ID identifies the Documents URL; a separate secret in the POST body, the same actor and scope, and current owner authorization are required. The secret is stored only as a hash; the default lifetime is 60 seconds. No URL points to S3. Cross-scope use returns 404, and a copied grant in the same scope also records a denial.
- **Interrupted uploads.** The default expiry is 15 minutes. Each write claim reserves an unused key. Retries after uncertain storage results allocate another key (up to eight claims per upload). A replaced claim cannot complete or overwrite the replacement. Cleanup atomically marks expired, unreleased uploads abandoned, deletes their exact keys, and retries after a delay. Superseded write keys remain eligible after a successful release and periodic rechecks catch later PUT completions. No cleanup path selects the key of a released version.
- **Metadata concurrency.** `PATCH` and link changes carry `expected_revision`; a stale value returns 409. At most 10 references per document and at least one must remain.

## Configuration

| Variable | Meaning |
| --- | --- |
| `DOCUMENTS_MONGODB_URI` | MongoDB (replica set; database `documents`) |
| `ERP4US_IDENTITY_POLICY`, `ERP4US_ISSUER_JWKS` | Shared identity verification (`erp4us-identity`) |
| `DOCUMENTS_STORAGE_ENDPOINT`, `_BUCKET`, `_REGION`, `_ACCESS_KEY_ID`, `_SECRET_ACCESS_KEY_FILE` | Private S3-compatible bucket (path style); the secret is read from a file |
| `DOCUMENTS_ENTITY_OWNERS` | Private owner routes by kind; `{"article":{"host":"…","port":8080,"path":"/v1/articles/{id}"}}` is read-only. Add `attach_path` only for an owner that explicitly supports a scoped attach decision. |
| `DOCUMENTS_UPLOAD_TTL_SECONDS`, `DOCUMENTS_GRANT_TTL_SECONDS`, `DOCUMENTS_SWEEP_SECONDS` | Upload expiry (900 s), download expiry (60 s) and cleanup tick (30 s) by default. Terminal keys are rechecked after one hour. |
| `DOCUMENTS_MAX_BYTES` | Per-file limit (default 10 MiB, at most 64 MiB) |
| `ERP4US_BIND` | Listen address (default `127.0.0.1:8100`) |

Configure each owner with its concrete read path (GET, 200) and optional attach path (GET, 204, a decision with no write). The owner must use the authenticated caller, tenant, organization and `{id}` to decide each action. A missing attach path denies attachment while leaving reads available. An owner 401, 403 or 404 hides the record; timeouts and unexpected statuses fail closed with 503. The test routes attach checks to a loopback, server-seeded fixture, after a real scoped Master Data read. There is no published Master Data, order or manufacturing attach endpoint in this change.

## Retention, audit and recovery

- Keep released metadata, bytes and audit rows for the life of the disposable environment. Neither upload expiry nor S3 lifecycle rules should touch released objects. Keep expired upload records as replay and cleanup tombstones. Mongo removes expired download grants after a one-hour buffer and directory cursors after their expiry; access expires at the stored deadline regardless of TTL scheduling.
- Version release and document/link edits commit their audit row atomically with the metadata. Upload, grant, redemption and denial activity is recorded on a best-effort basis and failures emit a redacted warning where the service can record it. An audit row records the action, scoped actor, timestamp, document/version and a bounded reason. It does not contain document bytes, S3 keys, or grant secrets. Restrict audit access to authorized document readers with `documents.audit.read`.
- Preserve Mongo metadata and its referenced S3 objects together when restoring; suspend cleanup until both have been reconciled. Rollback of this optional service can stop its ingress and sweeper without changing another owner's data. The earlier unmerged draft's grants and directory cursors should be reissued; released documents retain their IDs and bytes. A pending upload with a now-disallowed MIME type expires without publishing.

## Run and test locally

```
cargo build --locked -p documents -p master-data
python3 tests/integration/documents.py
```

The test needs Docker. It starts a disposable MongoDB replica set, the digest-pinned Garage S3 store and the real Master Data and Documents binaries with synthetic identity. Run it from the repository root; with `jsonschema` and `PyYAML` installed it also validates live responses against the OpenAPI schemas.

## Missing shared capabilities (coordinated follow-up)

- **Object storage.** `erp4us-sdk` has no shared S3 client; Documents carries its own small wrapper (as Master Data does for article images). A shared, reviewed storage crate would remove both copies.
- **Owner attach contract.** Each real entity owner needs a published, scoped attach check before that kind can accept attachments outside the synthetic fixture.
- **Production storage.** The pinned Garage 1.0.1 fixture rejects anonymous reads but does not enforce conditional PUT. The service sends `If-None-Match: *` and reserves a distinct key for each single PUT so its safety does not depend on that header. The fixture still has an authenticated writer capable of overwriting bytes outside Documents; use a private, dedicated bucket and scoped storage identity. An exact production storage artifact and advisory, operational and recovery evidence still need qualification.
- **Events.** No document events are published yet; consumers poll the directory.

## Not in scope

OCR, email ingestion, AI classification and retrieval, real-data retention/legal hold, malware scanning, thumbnails, release and deployment.
