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
| Read supplier mail evidence for a linked purchase order | `GET …/versions/{n}/purchase-orders/{purchase_order_id}/mail-evidence` | `documents.version.read` + owner read |
| Read supplier PDF evidence for a linked purchase order | `GET …/versions/{n}/purchase-orders/{purchase_order_id}/pdf-evidence` | `documents.version.read` + owner read |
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

## Business references and UI handoff

A buyer can save the original supplier email against both the saved supplier
quotation and the issued purchase order. A reader who can open only the
quotation cannot see the shared document or its history through the quotation
filter or a direct link. For a service-only order, attach to the Sales order
without looking up a warehouse or manufacturing run.

| `kind` | Scoped owner read (GET 200) | Additional grant for the attach decision (GET 204) |
| --- | --- | --- |
| `article` | `GET /v1/articles/{id}` · `master-data.article.read` | `master-data.article.rename` |
| `sales-quotation` | `GET /v1/sales/quotations/{id}` · `sales.quotation.read` | `sales.quotation.draft.write` |
| `sales-order` | `GET /v1/sales/orders/{id}` · `sales.order.read` | `sales.order.draft.create` |
| `supplier-quotation` | `GET /v1/procurement/supplier-quote-drafts/{id}/policy-versioned` · `procurement.supplier-quote-draft.read` | `procurement.supplier-quote-draft.write` |
| `configured-supplier-quotation` | `GET /v1/procurement/supplier-quote-drafts/{id}/configured-units` · `procurement.supplier-quote-draft.read` | `procurement.supplier-quote-draft.write` |
| `purchase-order` | `GET /v1/procurement/purchase-orders/{id}` · `procurement.purchase-order.read` | `procurement.purchase-order.issue` |
| `partner` | `GET /v1/partners/{id}` · `master-data.partner.read` | `master-data.partner.details.write` |
| `stock-run-completion` | `GET /v1/manufacturing/stock-runs/{id}/completion` · `manufacturing.stock-run.read` | `manufacturing.stock-run.complete` |

Append `/document-attach-check` to the owner read path, except for
`supplier-quotation`, where the decision path omits `/policy-versioned`.
Both the read grant and the additional grant apply to the attach check. The
decision checks the saved object and current grants without changing it or
performing its business command. The Sales order kind covers `/v1/sales/orders`;
the purchase kind covers v1 issued order UUIDs. Supplier quote namespaces are
distinct even when the same UUID is used. The stock run kind covers standalone
completed whole-EA runs. Exact-v2 purchase orders, partial Sales orders,
measured runs and composite BOM or production release keys have no mapping.

Procurement's exact-v2 planning path has stable issued UUIDs in the internal
rehearsal, with tenant + organization + order in the record key. Its scoped
[reader](../../services/procurement/src/query/exact_read.rs) and
[issuance store](../../services/procurement/src/query/exact_write.rs) are
test-only. The proposed `/v3/procurement/purchase-orders/{id}` is absent from
the runtime router, and there is no exact order attach decision or exact line
confirmation command. A v1 order or the `/v2` confirmation **review of a v1
issued batch** does not establish exact-v2 identity. To enable exact links,
Procurement needs the runtime-issued identity, scoped read and attach
decision bound to authoritative issuance. Give those links a distinct kind
and use that kind and the exact owner ID end to end. Until then, show the
document action as unavailable on exact-v2 orders.

For a reusable UI component, take `{kind, id}` from the open owner record. Pass
the selected scope on **every** Documents request. Load
`GET /v1/documents?entity_kind=supplier-quotation&entity_id=<draft UUID>`,
following `next_cursor` even after an empty page. Use the same component on the
linked order or partner page with its own reference. The list does not imply
write permission. Surface a hidden reference without naming which owner denied
it, distinguish an outage from an empty list, and refresh after a 409.

Example stage declaration for the following 130-byte file (UTF-8, LF line
endings and a final newline):

```text
From: buyer@example.invalid
Date: Mon, 14 Dec 2026 10:00:00 +0000
Subject: Quote confirmation

Confirmed for the frozen quantity.
```

```json
{
  "command_id": "save-supplier-email-1",
  "file_name": "supplier-confirmation.eml",
  "media_type": "message/rfc822",
  "size_bytes": 130,
  "sha256": "67570d819aae58cf1f2c99d5ad8b98567334b9705eafd8fe09fee11c41b6f127",
  "document": {
    "title": "Original supplier confirmation",
    "references": [
      {"kind": "supplier-quotation", "id": "30c9748a-99e0-4b79-a841-72168b19cc1f"},
      {"kind": "purchase-order", "id": "72b1be8d-8070-4b28-a03e-b4067a76c063"}
    ]
  }
}
```

Send the unmodified file to `content_path` using its declared media type, then
finalize. Keep the command ID stable across retries of the same declaration.
Use `expected_version` to add an immutable version and `expected_revision` to
edit links or metadata. Download by posting the grant in the body to
`redeem_path`, with the same actor and scope. Keep grants out of URLs and logs.
Offer native mail as a file download: do not render it, open it automatically
or fetch remote images. Distinguish invalid or unsupported content (422), a
size limit (413) and a retryable outage or busy verifier (503).

## Review a supplier confirmation from an attached EML (#623)

The buyer starts on a saved **v1 issued** purchase order, selects a linked
document and an immutable version, and chooses **Review supplier mail**.
The [Documents v1 endpoint](../../contracts/openapi/documents-v1.yaml) needs the
same tenant and organization as the order and the buyer's own bearer:

```text
GET /v1/documents/{document_id}/versions/{version}/purchase-orders/{purchase_order_id}/mail-evidence
```

Documents checks that the specified purchase order is still linked and that
the caller can read every current reference. A successful response for a
supported EML has `status: text_available`, plain `text`, and provenance
(`purchase_order_id`, `document_id`, `version`, `sha256`, `media_type`,
`mime_part`). The part number is one-based in the MIME tree. The byte limit is
256 KiB for the EML and 4096 UTF-8 bytes / 32 physical lines for decoded text.
The deterministic reader supports a single unambiguous inline `text/plain`
body, including within `multipart/mixed` and `multipart/alternative` (32 parts,
six nesting levels). It supports ASCII and declared UTF-8 and reads 7bit,
8bit, base64 and quoted-printable text. It does not interpret HTML, open or
decode attachment bodies, resolve remote resources, or use a model.

The first supported business format is the existing Procurement paste format.
For example, the decoded text for an issued 20 EA line could be:

```text
Supplier: SUP-1042
Purchase order: 00000000-0000-4000-8000-000000000101
Line: 00000000-0000-4000-8000-000000000102
Quantity: 20 EA
Delivery date: 2027-03-17
```

### Local Workspace handoff

1. Use the `plan_id`, purchase order ID and line IDs from the saved Procurement
   order. List linked documents using `entity_kind=purchase-order` and its ID.
   Keep the selected **version** pinned during review. Show the filename and
   version and offer the existing authorized original-file download. Render
   the decoded excerpt with text binding, including its line breaks. Mail
   text, headers and the link are evidence; none authenticates the supplier.
2. Send `{"text": "<exact decoded text>"}` to `POST
   /v2/procurement/proposals/by-plan/{plan_id}/purchase-orders/confirmation-preview`
   ([Procurement v2 contract](../../contracts/openapi/procurement-v2.yaml)).
   Neither this preview nor the Documents read changes the order. Show the
   matched issued supplier and line, ordered quantity, requested date
   (or unknown), previous confirmed date (or none), and the proposed date
   with its source line. Require an exact match to the open order and reviewed
   line, all extracted fields valid, unchanged EA quantity, and no
   unrecognized lines before offering a source-backed change.
3. If the extraction status is anything other than `text_available`, or the
   owner reports missing, invalid, ambiguous, unmatched or discrepant evidence,
   explain the reason and offer the existing paste/manual review form. This
   covers malformed and oversized EML, binary/unsupported encoding, HTML-only
   mail, MSG and other formats. Do not select among competing bodies or
   dates. A buyer can record a manually reviewed date for a phone acknowledgment
   or a corrected excerpt using the same workflow without `mail_source`.
   Surface access failures and retryable outages separately from unsupported
   content; do not silently relabel a failed source-backed write as manual.
4. On an explicit **Record confirmed delivery date** action, call the
   [existing Procurement v1 command](../../contracts/openapi/procurement-v1.yaml):
   `POST /v1/procurement/proposals/by-plan/{plan_id}/purchase-orders/{purchase_order_id}/lines/{purchase_line_id}/supplier-confirmation`.
   Use `current_confirmation.revision` as `expected_revision`, the matched
   `supplier.id`, the reviewed `supplier_code`, `confirmed_pieces` and
   `confirmed_delivery_date`, and the reviewed text as `source_excerpt`.
   For an unchanged extracted excerpt, send `mail_source` containing
   `document_id`, `version`, `sha256`, and `mime_part`. Procurement re-reads
   Documents with the caller's scoped credentials and verifies all four fields,
   the purchase-order link and the exact excerpt. The date is saved only with
   `procurement.purchase-order.confirmation.write`. Keep `command_id` and the
   whole body stable across exact retries. On a 409, reload and review before
   submitting a different command. Keep review and confirmation keyboard
   accessible; an unauthorized reader can still inspect the evidence.

Procurement's optional `ERP4US_PROCUREMENT_DOCUMENTS_AUTHORITY` points to the
trusted private Documents listener (`documents:8100`, or the assigned loopback
port for local testing). Configure it after the Documents endpoint is
available. Omitting it leaves manual confirmation available; commands carrying
mail provenance return 503 until the binding is configured. Documents uses its
existing `purchase-order` owner configuration. No store migration is required.
Records without mail provenance remain usable. Older Procurement binaries can
read the existing confirmation fields but do not expose the new source on
command receipts; disable the mail action before rolling back.

## Review a linked supplier text PDF (#625)

Start from the same **v1 issued** order and choose one saved document version.
Use its existing original-file download and the separate read:

```text
GET /v1/documents/{document_id}/versions/{version}/purchase-orders/{purchase_order_id}/pdf-evidence
```

Documents checks that the specified order is currently linked and that the
buyer can read every reference. It verifies the immutable original's length
and SHA-256 before parsing. `text_available` returns `text` and a one-based
`page` with `document_id`, `version`, `purchase_order_id`, `sha256` and
`media_type`. The excerpt preserves explicit PDF text-line breaks. Render it
as inert text, show the pinned version and page, and offer the original file
for review. The excerpt is evidence from text operators; it is not a visual
rendering and does not authenticate the supplier.

The Linux reader supports a conservative PDF subset: up to eight pages in
a flat page tree, one nonempty text page, one direct page-content stream per
page (uncompressed or `FlateDecode`), and a single simple text block with
explicit line advances and ASCII text in a standard built-in Type 1 font.
For example, the five labeled lines shown in the EML example work when the
PDF uses `BT`, `Tf`, `Td`, `TL`, one `Tj` per line separated by `T*`, and `ET`.
Ordinary PDFs with layout-dependent reading order, custom fonts, forms or
unsupported operators may need manual review. There is no rendering,
embedded action execution, external fetching, attachment extraction or OCR.

| Result | Workspace response |
| --- | --- |
| `text_available` | Show excerpt and page alongside the original download. Run the existing typed v2 preview; show exact line, quantity and date differences before offering confirmation. |
| `scan_or_no_text` | The supported content has no extractable text; offer original download and manual review. |
| `encrypted_pdf`, `malformed_pdf`, `unsupported_pdf`, `unsupported_media_type` | Explain why this source could not be read; offer authorized original download and manual review. |
| `ambiguous_text` | The reader found competing pages, image and text evidence, or ambiguous text operations; do not select a date. |
| `pdf_limit_exceeded` | The source exceeds an extraction limit; preserve original download and offer manual review. |
| 403, 404, 503 | Distinguish missing permission, hidden/unlinked version and retryable unavailability. Do not retry an authorized write as manual. |

Use the same explicit confirmation action as for EML. Only offer a
source-backed action when the preview identifies the open order and reviewed
line, the five fields match the unchanged quantity and exact proposed date,
and the buyer has inspected the evidence. Send the exact returned `text` as
`source_excerpt` and `pdf_source: {document_id, version, sha256, page}` in the
existing v1 confirmation command. Send at most one document source.
Procurement re-reads Documents with the buyer's credentials, compares the
complete excerpt, version digest and page, and checks the issued line and its
current revision before recording. Use the same command ID and body for an
exact retry; after a stale revision reload and review. For a manually entered
or corrected excerpt, omit both `pdf_source` and `mail_source`. Extraction
and preview never write a confirmation.

`lopdf` 0.48.0 (MIT, default features disabled) parses only in a subprocess
with a cleared environment, no owner connections, a 256 MiB address space
limit, one second of CPU time (two-second hard limit) and a two-second wall
deadline. Documents admits at most two PDF extractions concurrently, each
with 512 KiB of input, 128 KiB per decoded stream, at most 1,024 loaded
objects, and a 4,096-byte / 32-line excerpt. The original upload/download
limits are independent. Unexpected worker failures return 503. On other
platforms the PDF result is `unsupported_pdf`. The use of strict lopdf
document/stream operations and the restricted layout parser are specific to
this Documents use case.

Use the same optional Procurement Documents authority. Enable the PDF action
after upgrading Documents and Procurement. Disable that action before either
rollback; retain the immutable files and Procurement records. Older
Procurement binaries retain the date and revision but cannot return or
verify PDF provenance. Retry a source-backed command only with a compatible
owner version. No migration or change to the SDK Git pin is needed.

## Rules

- **Owner permissions.** Documents forwards the verified scope headers and caller's bearer over the configured private owner connection. Every current reference must pass the owner's read check for metadata, history, directory results and download. A change to links or content also requires the owner's separate attach check on all affected references. A scope-wide directory grant only permits traversal; hidden rows are skipped, and an unavailable owner fails the page closed. Follow `next_cursor` even after an empty page. Cursors expire after 15 minutes and are scoped to the requester and query.
- **Verified content.** The declared media type must match the upload header. Accept PDF, PNG, JPEG, UTF-8 plain text/CSV, JSON and the bounded native mail subset below. Verify byte count, SHA-256 and format before storing and at finalize. Download verifies the immutable release's length and hash before serving as an attachment with `nosniff` and `no-store`. These format checks do not approve document content or scan for malware.
- **Native mail.** `.eml` (`message/rfc822`) needs a newline-delimited outer header block of at most 64 KiB, lines of at most 998 bytes, one nonempty `From` and `Date`, and a blank separator. `.msg` (`application/vnd.ms-outlook`) needs a strict CFB container and top-level Outlook mail (`IPM.Note` or a supported subclass) properties; the maximum is 4 MiB even when the general limit is higher. Other OLE documents and non-mail Outlook objects are rejected. MIME parts, MSG body streams and attachment payloads are not interpreted or extracted. ZIP, Office documents, `.mbox`, `.pst` and arbitrary `application/octet-stream` are unsupported.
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

Use the table above to configure each enabled kind on its trusted private
listener. For `purchase-order`, for example, use `host: procurement`,
`port: 8094`, `path: /v1/procurement/purchase-orders/{id}` and
`attach_path: /v1/procurement/purchase-orders/{id}/document-attach-check`.
Deploy the new owner routes before adding configuration. For existing linked
documents keep their read routes available during rollback: removing a kind
hides its linked documents until restored. Removing only its attach path
keeps reads available while disabling new links and content writes.

Documents uses [`erp4us-s3` 0.1.0 at `b9d199c`](https://github.com/erp4us-org/erp4us-sdk/tree/b9d199c90e54e9912615c04dd6e3227b2cea4e38/crates/erp4us-s3) (Apache-2.0) over the existing AWS SDK dependencies. Its `erp4us-identity` 0.1.0 and `erp4us-service-runtime` 0.2.0 resolve to the same exact Git revision. Each S3 operation has one attempt; the connect deadline is 3 seconds and the operation deadline is 15 seconds, including the full GET body. If a PUT result is uncertain, repeat the Documents content request within the upload lifetime; Documents reconciles the claim and uses a fresh key when another PUT is needed. Roll back dependency manifests and lock together. The bucket, keys and Mongo records need no data conversion.

## Retention, audit and recovery

- Keep released metadata, bytes and audit rows for the life of the disposable environment. Neither upload expiry nor S3 lifecycle rules should touch released objects. Keep expired upload records as replay and cleanup tombstones. Mongo removes expired download grants after a one-hour buffer and directory cursors after their expiry; access expires at the stored deadline regardless of TTL scheduling.
- Version release and document/link edits commit their audit row atomically with the metadata. Upload, grant, redemption and denial activity is recorded on a best-effort basis and failures emit a redacted warning where the service can record it. An audit row records the action, scoped actor, timestamp, document/version and a bounded reason. It does not contain document bytes, S3 keys, or grant secrets. Restrict audit access to authorized document readers with `documents.audit.read`.
- Preserve Mongo metadata and its referenced S3 objects together when restoring; suspend cleanup until both have been reconciled. Rollback of this optional service can stop its ingress and sweeper without changing another owner's data. The earlier unmerged draft's grants and directory cursors should be reissued; released documents retain their IDs and bytes. A pending upload with a now-disallowed MIME type expires without publishing.

## Run and test locally

```
cargo build --locked -p documents -p master-data -p sales -p procurement
python3 tests/integration/documents.py
python3 tests/integration/documents_business.py
```

Run from the repository root with Docker and synthetic data. The existing CI
`rust` job runs this suite on the PR merge tree for the submitted head. It
starts a disposable MongoDB replica set, the digest-pinned Garage S3 store, and
real Master Data and Documents binaries. It checks read-only and foreign-scope
denials, owner permission withdrawal, competing and immutable versions, and
interrupted writes with retry and orphan cleanup. With `jsonschema` and
`PyYAML` installed it also validates live Documents responses against OpenAPI.
The business suite also starts Sales and Procurement. It uses preloaded Sales
and supplier quotation snapshots; the partner and purchase order are written
through their owners. It checks read vs attach authorization, tenant and
organization denials, an unreadable reference on a shared document, replay
and byte-identical download of both native formats. The Manufacturing BOM
integration suite checks the stock-run owner decision on a recorded completion.
The business suite also follows an uploaded multipart EML through linked
extraction, typed Procurement preview and explicit apply, including no-write
preview, denial, stale revision, replay, link removal and manual fallback.
The same business suite uses synthetic PDFs for a page-two excerpt from a
compressed stream, byte-identical download, distinct failure outcomes,
scoped denials, no-write preview, source mismatch, stale revision, replay and
link removal. A Documents unit test checks refusal of encrypted PDFs,
including an empty user password.

## Follow-up

- **Other entity kinds.** Enable a new kind after its owner publishes a stable scoped lookup and attach decision.
- **Production storage.** The pinned Garage 1.0.1 fixture rejects anonymous reads but does not enforce conditional PUT. The service sends `If-None-Match: *` and reserves a distinct key for each single PUT so its safety does not depend on that header. The fixture still has an authenticated writer capable of overwriting bytes outside Documents; use a private, dedicated bucket and scoped storage identity. An exact production storage artifact and advisory, operational and recovery evidence still need qualification.
- **Cleanup policy.** The cleanup interval for real-data operation remains open under [DOC-001](../requirements/catalog/DOC.yaml). The existing development defaults still apply.
- **Events.** No document events are published yet; consumers poll the directory.

## Not in scope

IMAP and other mailbox ingestion, classification, OCR and broader supplier
formats remain follow-ups ([#192](https://github.com/erp4us-org/erp4us/issues/192),
[#139](https://github.com/erp4us-org/erp4us/issues/139)). Real-data retention,
legal hold, malware scanning, release and deployment are separate.
