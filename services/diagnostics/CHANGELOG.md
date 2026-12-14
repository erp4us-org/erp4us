# Diagnostics changes

## 0.2.0

- Add opt-in ingestion of Platform v2 runtime observations and structured
  event windows, joined to the deployment service catalog by service ID.
  Expose per-replica evidence and independent recorded release metadata to
  authorized local operators. Existing v1 contracts, grants and sources
  remain compatible. No persistent data migration.
