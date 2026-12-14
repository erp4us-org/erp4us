# Procurement component changes

## 0.3.0

- The existing explicit v1 supplier-confirmation command can retain verified
  EML provenance. The optional private Documents binding checks the exact
  reviewed excerpt under the caller's scope. Manual confirmation and existing
  records without provenance use the same command and need no migration.
- Older binaries can read the prior confirmation fields from the same
  history; the new source field is only returned by the updated command.
  Turning off the optional binding leaves the manual workflow available.
