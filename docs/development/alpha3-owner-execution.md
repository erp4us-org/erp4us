# Alpha.3 restricted demo: owner execution capability

[Backend #476](https://github.com/erp4us-org/erp4us/issues/476) supplies the
owner disposition for [Platform #167](https://github.com/erp4us-org/erp4us-platform/issues/167).
The operator needs to know where a visitor can review real owner state and
where the installed workflow must stop.

## Frozen image evidence

The following Linux amd64 pairs are from Backend `4112be9042d7c22f4c669965d150d5b07f636cfd`,
[producer attempt 1](https://github.com/erp4us-org/erp4us/actions/runs/48636991501/attempts/1)
and [publication receipt 16457760726](https://github.com/erp4us-org/erp4us/actions/runs/48648688387/artifacts/16457760726).
[Platform independently verified the manifest and config readback and pulls](https://github.com/erp4us-org/erp4us-platform/issues/167#issuecomment-7600818195).
Repositories are under `ghcr.io/erp4us-org/erp4us-runtime-`; both columns are SHA-256 digests.
Capability findings below are from source and producer inspection.

| Image suffix | Manifest | Config |
|---|---|---|
| `inventory` | `5a991a6b3ee25e7807c13b8e9a5109a7c128be3a755ec79844634b65addb4120` | `af43a1a98c3913e2d62deed92bf9fcffd798d7d3adebfc93eb383527cb5dbb0c` |
| `manufacturing` | `099950a2b5745c4fecc0cd27781638957d4c1fc8aeabfa777f86edc4457a2693` | `88c4dfdf6a2f67e2d56a159bf70933cc225cd1f72f4e73bb578655402b1b6903` |
| `sales` | `93b9c071a997a9f2552265ae7e3bcdd777b72367c9aeae3aa871ef4e535a2c4f` | `c1895dbe0d75ce89efa4732f00632e4322b3caa6bb2936c22e0a2e31d6eec03a` |
| `procurement` | `08f553b7b9b8b2e86721bdd6dcb104c6d0c14b100a2f2495d1c998c23007e8ba` | `96a39861b44cab413550b83a61536979e77ad2d638028c87b9b894ef6dc34af2` |

At that revision the [producer workflow](https://github.com/erp4us-org/erp4us/blob/4112be9042d7c22f4c669965d150d5b07f636cfd/.github/workflows/ci.yml)
used `runtime-image` for the standard producer with no proof build arguments.
Its separate Compose builds used Inventory
`ERP4US_INVENTORY_RECEIVING_PROOF_BUILD=1` plus `ERP4US_EXECUTION_PROOF_BUILD=1`,
and `ERP4US_EXECUTION_PROOF_BUILD=1` for Manufacturing and Sales.
Those builds do not supply the promotion receipt.

## Capability matrix

`I` is `/v1/inventory/reservations/{order_id}/{line_id}`. `R` is
`I/material-plan/purchase-orders/{purchase_order_id}/lines/{purchase_line_id}/receipts`.
`M` is `/v1/manufacturing/orders/{order_id}/lines/{line_id}/production-runs/{sku}/{revision}`.
`D` is `/v1/sales/orders/{order_id}/lines/{line_id}/dispatch`.

| Stage and owner | Frozen image read / write | Workers and activation in the proof |
|---|---|---|
| Inventory reservation and planning | Scoped reservation GET, material-plan GET/POST and procurement-handoff GET/POST are compiled. Automation uses the fixed v1 SKU/revision and warehouse; its separate shortages route is not mounted in Automation mode. | `seed-preview`, `provision-consumer`, `consume` and `relay-plans` are compiled. Automation requires `ERP4US_INVENTORY_AUTOMATION_PROOF=1`, the matching warehouse and exclusive use of the tenant-level Sales durable on an isolated broker. |
| Inventory receiving | `GET R` (current allocation), `GET R/intent` (reopen), `GET R/checkpoint` and `GET R/timing` are absent, as are `POST R/intent` (prepare) and `POST R` (confirm physical lot). | `relay-automation-receipts` is absent. `preview-receiving-proof` plus `ERP4US_INVENTORY_RECEIVING_PROOF=1` is required; the relay also requires the Automation warehouse. Confirm commits movement, hold and outbox together; the relay publishes the committed fact. Legacy receiving has no corresponding Automation relay role. |
| Procurement issued line and receipt status | Scoped terms, approvals, issuance and the purpose-limited v1 `GET /v1/procurement/proposals/by-plan/{plan_id}/purchase-orders/receipt-source` are compiled. The `/purchase-orders/{purchase_order_id}/lines/{purchase_line_id}/receipt-status` view under that plan is compiled but mounted only with `ERP4US_PROCUREMENT_AUTOMATION_RECEIPTS=1`. It observes committed Inventory facts; it does not post stock or establish an authoritative open balance. | `provision-automation-receipts` and `consume-automation-receipts` are compiled with the same runtime opt-in, scoped receipt facts and broker policy. Without the Inventory relay and real receipts they cannot demonstrate received quantities. No Procurement rebuild is needed for this projection. |
| Inventory readiness and physical production | `GET I/material-plan/execution-readiness/{sku}/{revision}` and `GET I/material-plan/{plan_id}/current-leaf-allocation` are absent. No public production-post endpoint; the worker posts to the Inventory ledger. | `automation-production-provision` and `automation-production-worker` are absent. `preview-execution-proof` plus `ERP4US_AUTOMATION_PRODUCTION_PROOF=1` and the exclusive Automation warehouse enable them. The worker saves a production result outbox; this proof does not relay it. The separate legacy `production-worker` uses `ERP4US_PREVIEW_EXECUTION=1` and the legacy warehouse instead. |
| Manufacturing release and completion | `GET` and `POST` of `M/release` and `M/completion` are absent. Products, BOM and requirements preview remain available under their existing grants. | `completion-relay` is unavailable without `preview-execution-proof` and either Automation production or legacy execution opt-in. The relay publishes committed completion facts; Inventory owns their stock effects. |
| Sales order and dispatch | Ordinary scoped draft/list/detail and separate confirmation remain. A draft with `shipment_terms` is rejected (400); both `GET D` (saved dispatch/result) and `POST D` (request dispatch) are absent. | Normal Sales confirmation `relay` remains. `execution-provision`, `dispatch-relay` and `dispatch-result-worker` are absent. Sales dispatch requires `preview-execution-proof` and `ERP4US_AUTOMATION_DISPATCH_PROOF=1` or the separate legacy opt-in. The result worker reconciles a committed Inventory outcome; order confirmation does not imply shipment. |
| Inventory dispatch posting | No direct HTTP stock-post endpoint. The missing Inventory worker must apply the stock issue against the held finished units and emit the outcome. | `execution-provision`, `dispatch-worker` and `dispatch-result-relay` are absent. In Automation they use the Inventory production and warehouse opt-ins above; the legacy mode is separate. |

`ERP4US_INVENTORY_RECEIVING_PROOF=1` fails Inventory HTTP startup on the
standard binary. Inventory and Manufacturing reject the execution opt-ins
without their compiled capability. Standard Sales does not evaluate the
proof profile at server startup, so a healthy process with the variable set
is not evidence that dispatch is enabled.

Procurement's v2 `GET` reads under `/delivery-reliability/receipt-timing` and
`/delivery-reliability/explanation` are separately disabled by default
(`ERP4US_PROCUREMENT_RECEIPT_TIMING_PROOF` and
`ERP4US_PROCUREMENT_DELIVERY_EXPLANATION_PROOF`, respectively). Both depend on
Inventory's missing `R/timing` for receipt evidence. An issued line or
supplier confirmation still provides commercial evidence, without receipt timing.

Owner entry points: [Inventory HTTP](../../services/inventory/src/query.rs)
and [roles](../../services/inventory/src/main.rs),
[Manufacturing](../../services/manufacturing/src/main.rs),
[Sales](../../services/sales/src/main.rs) and
[Procurement](../../services/procurement/src/query.rs).

## Authorization and limits of the proof

- Owners load issuer JWKS and policy and check the verified actor, tenant,
  organization and operation grants. Inventory receiving uses
  `inventory.purchase-receipt.read` for allocation, checkpoint and timing,
  and `inventory.purchase-receipt.post` for prepare, reopen and confirm.
  Source-backed operations forward the same scoped bearer only to
  `procurement:8094`, where `procurement.purchase-order.receipt-source.read`
  is checked independently against the issued line. The scoped Demo has
  neither receipt nor source grant.
- Readiness requires `inventory.material-plan.read` and
  `inventory.production-readiness.read`. Manufacturing requires
  `manufacturing.production-run.read` for GET and POST; POST additionally
  requires `manufacturing.production-run.release` or
  `manufacturing.production-run.complete`. Release uses the releasing actor's authorized
  live readiness at the fixed `inventory:8093` peer; completion requires
  the bound completing actor and separation from release. Sales dispatch
  reads use `sales.order.read`; posting also needs `sales.order.dispatch`
  and the bound dispatcher. Scope and stored order/plan/stock keys still apply.
- The fixed peers forward bearer tokens on the isolated Compose network.
  The broker overlays add dedicated role credentials and subject ACLs for
  durable delivery and replay. The joined proof assumes exclusive use of
  its synthetic warehouse and broker durables; the tenant-wide Sales durable
  is not an organization router. These are deployment prerequisites, not
  effects of enabling a Cargo feature.
- Inventory's no-argument stdin fixture trusts operator-provided scope and
  is not an HTTP receiving or shipment path. The unit-test loopback peer and
  local test signer are not installed identity. The real proof runtime has
  live owner checks and state, but admits a fixed scenario (Automation
  `NM2-AUT-00002/A`, 3 EA, designated customer and held stock). The v2
  catalog rehearsal still executes this bounded **v1** owner flow; exact
  receiving experiments and fixture seeding do not activate a v2 shipment.

[Backend #470 owner CI](https://github.com/erp4us-org/erp4us/actions/runs/48628864644)
exercised the synthetic signed Demo actor, owner denials and draft replay
against live owner state. [Platform #164's joined rehearsal](https://github.com/erp4us-org/erp4us-platform/actions/runs/48568951899/job/149231569537)
used separate real Keycloak actors and proof builds: two lots (1 and 3 EA)
close the component gap, six held components become three assemblies, one −3 EA
dispatch clears the finished hold, and Sales reconciles after restart and replay.
[Platform #166](https://github.com/erp4us-org/erp4us-platform/pull/166) retained
the [joined source lane](https://github.com/erp4us-org/erp4us-platform/actions/runs/48592217937/job/149314965061)
at the updated owner pins. These runs do not qualify execution on the
published image pairs.

## Smallest restricted-demo option

Keep the frozen images and qualify a **partial, clean-install** demo through
Platform #167. Use the existing [scoped Demo contract](alpha3-scoped-demo.md):
one verified visitor can review available scoped owner records and read-only
Administration, and save/reopen a non-binding Sales draft. Show only operations
independently verified on the selected installation. With a reviewed upstream
seed/worker binding and separate ordinarily authorized actors, the scenario
can stop at the real issued purchase order; otherwise stop at the last
verified owner record. The Automation plan handoff uses Procurement's existing
`ERP4US_PROCUREMENT_AUTOMATION_PROOF=1` consumer opt-in, and approvals/issuance
need a reviewed synthetic policy and distinct authorized approvers and issuer.
Mark receiving, production and dispatch as unavailable
in the frozen selection. Do not populate those views with invented results,
enable worker profiles as an ingress workaround, or expand Demo grants.
Prove real OIDC, direct owner denials and retained stop/start for the actual
selected scope. This disposition adds no Alpha release gate.

For a future installed execution option, the minimum new image inputs are
**Inventory only** for v1 receiving with Procurement observation; **Inventory,
Manufacturing and Sales** for the complete joined flow. The current receiving
RFC limits the adapter to isolated testing and provides
[no authority to distribute its proof binary](../rfc/preview-purchase-issuance.md).
Existing promotion accepts canonical standard producer artifacts, not the
proof builds. Shipping those builds, enabling their flags in the standard
producer, or renaming them would not establish a supported execution profile.

If full execution is selected, first obtain a reviewed owner activation
decision for the restricted profile: private peer and bearer trust, exclusive
synthetic broker/warehouse, separate actor policy, and a supported clean seed
and stop/recovery model. In a reviewed owner change qualify only the affected
new immutable Linux amd64 image pairs with applicable digest-bound scan and
provenance; reuse unchanged qualified inputs. Bind the exact images and
private configuration in Platform #167, then exercise the real OIDC roles,
wrong role/tenant/organization and direct admin denials, committed quantities,
replay and retained restart. No supported execution image or installed
qualification is established by this record.
