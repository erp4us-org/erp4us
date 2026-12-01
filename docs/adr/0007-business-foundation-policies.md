# ADR 0007: Business foundation policies for the M1 reference flows

**Status:** accepted for the reference flows; this record does not implement or enable them.

The approved policies apply to the owning services, not to the gateway, UI, or an external provider. Existing identifiers and issued documents are not rewritten. Owner-specific contracts and acceptance tests are required before enabling each production flow.

## Confirm before allocating a business number (ORG-004)

Allocate the final number when the document owner commits confirmation, not when it saves a draft. Use an immutable internal ID during drafting. Scope numbers by issuing organization within the verified tenant, document kind and series. Make the numbered confirmation atomic, return its existing number on an authorized retry, and preserve cancelled numbers without reusing them. A document issued before confirmation, such as a quotation, may need its own series; it does not reserve a final order number. Do not promise gap-free numbering. The document owner and local finance reviewer must validate series-specific gap, void and reset rules before enabling a series.

Acceptance: concurrent confirmations in one series receive distinct numbers, retry and cancellation do not allocate another number, and matching numbers in another organization do not resolve across scopes.

## Review translations against a specific source revision (LOC-002)

Start with offline human translation. Bind approval to the owning resource, exact source revision and locale. A source change makes the old approval stale for the new revision. Preserve prior approvals for history and never rewrite already issued documents. Do not enable external providers or shared translation memory for this flow. A provider might reduce manual work for public copy later, but requires a separate content, access and retention decision.

Acceptance: after a source edit, an old candidate or job result cannot become current; prior issued text remains unchanged; no provider call occurs.

## Preserve two clocks for historical addresses (MDM-004)

Record valid time and recorded time for commercially significant address corrections that need both historical views. If a day-10 correction applies from day 5, a day-7 as-known query still returns the earlier address; a corrected day-7 query returns the new one. An invoice issued on day 7 retains its original snapshot. Effective dates alone cannot answer what the organization knew then; snapshots alone cannot answer the corrected master-data query. A simple display label needs ordinary revisions, not two clocks.

Acceptance: both historical queries above differ, the issued invoice is unchanged, and foreign scopes see no history. Preserve unknown historical timestamps as unknown when migrating.

## Bound command replay without allowing duplicate effects (INT-003)

Use an initial replay window of seven days from the owner's commit time, without extending it on retry. Scope the key to the authenticated actor, verified tenant and organization, and operation; bind the stored key to the normalized input separately so a payload change cannot create another entry under the same key. Recheck current authorization before returning any result. Identical authorized retries within the window return the original outcome; altered input under the same key conflicts. Persist the replay identity with the business effect atomically to make response loss safe.

After expiry, do not return the cached outcome or execute the expired command again. The caller must reconcile through an authorized lookup before deciding on a new command. Expiring a stored response must not erase the only evidence that the key was used: retain a minimal durable marker or use an owner-controlled key scheme that can reject expired keys without the response. A cache TTL alone is not sufficient. Do not turn the existing Procurement fixture's retained shortage reference into a claim of actor authorization or an active seven-day production window.

Acceptance: retry after a lost response, change the input, use another actor or scope, revoke the original actor's permission, and retry at and after expiry. Only the still-authorized identical retry before expiry returns the first outcome; no retry creates a second effect.
