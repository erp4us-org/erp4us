# Documents component changes

## 0.3.0

- Add a scoped read of bounded, plain-text supplier mail evidence from a
  released EML linked to an issued v1 purchase order. Exposes the original
  version and digest for review; existing uploads and downloads are unchanged.
- Pin `mail-parser` 1.0.5 (Apache-2.0 OR MIT). Existing identity and S3 SDK pins
  carry forward. No data migration.
