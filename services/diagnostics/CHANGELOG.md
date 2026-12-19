# Diagnostics changes

## 0.3.0

- Restart any business service, not only Manufacturing, through the
  installation's host agent (`nabsctl agent`).
- Add `GET /v1/admin/service-releases` (installed, available and previous image
  per service) and `/v1/admin/service-updates:preview|execute` to update one
  service to the image of the platform's images.lock or roll it back, with the
  new platform permission `platform.service.update`. A failed update returns
  to the previous image. No persistent data migration.

## 0.2.0

- Add opt-in ingestion of Platform v2 runtime observations and structured
  event windows, joined to the deployment service catalog by service ID.
  Expose per-replica evidence and independent recorded release metadata to
  authorized local operators. Existing v1 contracts, grants and sources
  remain compatible. No persistent data migration.
