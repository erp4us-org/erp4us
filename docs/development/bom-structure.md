# Revision-aware BOM structures

Manufacturing owns product structures. This slice adds authoring, a searchable directory, multi-level explosion and where-used navigation on top of the existing planning catalog (Roadmap 06, requirement #438, work package #544). The contract is in [`manufacturing-v1.yaml`](../../contracts/openapi/manufacturing-v1.yaml) (additive, 1.1.0). No service, SDK or UI repository other than Manufacturing is changed.

## What a user can do

| Task | Call | Grant |
| --- | --- | --- |
| Find BOMs by SKU, name or revision; filter, sort, page | `GET /v1/manufacturing/boms` | `manufacturing.plan.read` |
| Open a revision with lines, kind and revision history | `GET /v1/manufacturing/boms/{sku}/{revision}` | `manufacturing.plan.read` |
| Create a draft or a new revision from an existing one | `POST /v1/manufacturing/boms` (`based_on`) | `manufacturing.bom-revision.draft`, `master-data.article.read` |
| Add, change or remove a line; edit dates and note | `PUT`/`DELETE …/lines/{component}`, `PATCH …` | `manufacturing.bom-revision.draft` (+ article read for `PUT`) |
| Validate (lifecycle, cycles, missing parts) | `POST …/validate` | `manufacturing.bom-revision.draft`, `master-data.article.read` |
| Release (becomes immutable and visible to planning) | `POST …/release` | `manufacturing.bom-revision.release`, `master-data.article.read` |
| Multi-level explosion with extended and aggregated quantities | `GET /v1/manufacturing/explosions` | `manufacturing.plan.read` |
| Where is this component used? Paths, direct parents, finished products | `GET /v1/manufacturing/where-used/{sku}` | `manufacturing.plan.read` |

Every call is scoped by the verified tenant and organization. The legacy `POST /bom-revisions` and `GET /bom-revisions/{sku}/{revision}` keep their behavior; a released revision is readable through both, and a pin that exists in either place returns `409` on create.

## Example

For Machine A (two drive modules with one motor and eight M8 screws each, one gripper with four screws, one base frame with sixteen screws):

```
GET /v1/manufacturing/explosions?sku=MACHINE-A&revision=A&quantity=10
→ materials: MOTOR 20 EA, SCREW-M8 360 EA          (basis: "gross")
GET /v1/manufacturing/where-used/SCREW-M8
→ MACHINE-A/A → DRIVE/A → SCREW-M8, MACHINE-A/A → GRIPPER/A → SCREW-M8, …
```

Authoring flow: `POST /boms {"sku":"KIT","revision":"B","based_on":"A"}`, then `PUT /boms/KIT/B/lines/CLIP {"expected_version":1,"pieces":6}`, `POST /boms/KIT/B/validate {}`, `POST /boms/KIT/B/release {"expected_version":2}`. Every mutation carries the `version` it was based on; a stale value returns `409 stale_revision`, and a released revision returns `409 revision_released`.

## Rules

- Quantities are whole `EA`, held as integers; extended quantities use checked 64-bit arithmetic. Other units are rejected (`unsupported_unit`), never converted or combined.
- A line with a revision pins an assembly; a line without one is a purchased or raw component. Manufacturing has no make/buy attribute from Master Data, so this is the only distinction.
- A SKU appears once per BOM; a SKU repeated on a path is a cycle (`cycle`, `self_reference`). Drafts reject cycles at write time and traversals re-check them.
- Released revisions are never overwritten. Effectivity (`valid_from`, `valid_to`, inclusive dates) is evaluated against an explicit `as_of`. If no revision is named, exactly one applicable released revision is used, otherwise `409 ambiguous_revision` lists the candidates. The newest revision is never chosen silently.
- Article lifecycle and new-document-use are read through the actor's own Master Data credentials: a denied or obsolete article blocks release, a discouraged one warns. Existing released structures stay readable.
- Explosion is gross BOM demand only. Stock, reservations and purchasing remain in `requirements:preview`, Inventory and Procurement; released BOMs feed them through the same recipe model.
- Limits: depth 16, 1024 explosion edges, 100 lines per BOM, where-used 5000 paths and 20000 documents. When one is reached the response says `complete: false` with `incomplete_reason`, or the call fails with `structure_limit_exceeded`; results are never truncated silently. Where-used pages by `after`/`next_after`.
- Internal identifiers are not needed: responses use SKU, revision, name and `SKU/REVISION` labels.

## Data and indexes

Authored BOMs live in `manufacturing.bom_revisions`, one document per (tenant, organization, SKU, revision), with unique `bom_pin_v1`, `bom_directory_v1` and `bom_where_used_v1` indexes created at startup. The legacy `catalogs` document is unchanged and is merged in memory. No migration is needed; rolling back leaves the data intact.

The legacy `POST /bom-revisions` and the draft `POST /boms` write to different collections. Each create therefore inserts the pin (tenant, organization, SKU, revision) into `manufacturing.bom_pin_claims`, which has a unique `bom_pin_claim_v1` index, and writes its record in the same MongoDB transaction. Exactly one concurrent create wins; the other gets 409 (`pin_exists` on the draft API). Discarding a draft deletes the draft and its claim in one transaction, so a claim is held exactly while a BOM exists. There is no time-based takeover and no separate release: a failed write rolls back its own claim, a conflict with an in-flight writer is retried by the driver within a 10 s request limit, and a request that hits the limit or an uncertain commit answers 503 without freeing anything, so a retry sees either 409 (the write committed) or a free pin. Pins that predate the claim collection stay protected by the existing existence checks, because legacy pins are never deleted. The collection is additive and can be dropped on rollback. This needs the replica set that the other services' transactions already require.

`tests/integration/bom_structure.py` races both APIs for 20 fresh pins with different component content, holds a claim in a separate real transaction (abort, commit, and longer than the request limit) while both APIs try the same pin, and races discard against a legacy create. After each case it checks the detail, legacy read, directory and explosion. Failpoints for a lost commit acknowledgement need privileges the disposable fixture does not expose; that path relies on the driver's documented commit retry and is not exercised here.

## Run locally

```
cargo build --locked -p manufacturing -p master-data
python3 tests/integration/bom_structure.py
```

The test starts a disposable Mongo replica set (Docker), Master Data and Manufacturing, and the CI `rust` job runs it. Set `MANUFACTURING_MASTER_DATA_ADDR=host:port` to point a standalone Manufacturing at Master Data.

The suite also reads the live owner through the pinned SDK async BOM bindings and bounded Hyper transport. It checks revision history and pagination, exact explosion and where-used quantities, ambiguity, a missing revision, an empty authorized result and tenant, company and grant denials. Inventory planning still uses the separate v1 gross-preview contract.

## Measured results

`tests/integration/bom_structure.py`, 1200 released BOM documents with 12,000 lines (2 companies × 100 subassemblies, 100 modules and 100 top-level products × 2 revisions; shared subassemblies; 3 levels), 25 samples per request over local HTTP, debug build, Mongo in Docker, one developer machine:

| Request | p50 | p95 |
| --- | --- | --- |
| Directory first page / search / sort by name / keyset page 2 | 9–11 ms | 11–16 ms |
| Explosion TOP-007/A × 100 | 17 ms | 23 ms |
| Explosion summary TOP-042/B | 13 ms | 14 ms |
| Where-used PART-013 paths (limit 100) | 28 ms | 95 ms |
| Where-used PART-013 top-level | 26 ms | 30 ms |
| Where-used SUB-010/A direct | 10 ms | 14 ms |

`explain` shows index scans (no collection scan) for the where-used, directory and pin lookups. These are single-machine figures, not a capacity claim.

## Remaining limitations

- Whole `EA` only; no unit conversion, scrap factors, reference designators or phantom assemblies.
- No `as_of=today` shortcut; callers pass the date. Order-specific execution structures and serialized genealogy (#439) are not implemented.
- Engineering versus manufacturing BOM (#450): this model is one released structure per revision. `source`, `status` and `based_on_revision` leave room for a later EBOM→MBOM derivation without changing existing pins.
- The legacy catalog is loaded in memory for merged reads (bounded by its existing size limit); a large legacy catalog is not indexed.
