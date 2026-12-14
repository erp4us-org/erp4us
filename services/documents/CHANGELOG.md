# Documents component changes

## 0.4.0

- Read bounded text-PDF evidence on a single immutable version linked to a
  v1 purchase order. Exposes one-based page and original version/digest
  without altering EML, uploads or original downloads. No store migration.
- Pin the MIT-licensed `lopdf` 0.48.0 without its default features for the
  isolated Linux parser. Reuse scoped denial and response headers from the
  existing immutable SDK pin.

## 0.3.0

- Add a scoped read of bounded, plain-text supplier mail evidence from a
  released EML linked to an issued v1 purchase order. Exposes the original
  version and digest for review; existing uploads and downloads are unchanged.
- Pin `mail-parser` 1.0.5 (Apache-2.0 OR MIT). Existing identity and S3 SDK pins
  carry forward. No data migration.
