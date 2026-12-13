# Requirements decision queue

Use the existing [RFC process](../../GOVERNANCE.md#rfc-process). A research ticket requests evidence; it does not authorize implementation. Each recommendation must identify who decides, two viable policies, their effects on two contrasting companies, migration/compatibility, access and history risk, the smallest falsifying test and what would justify deferral. A reviewer records the disposition in Git; accepted architecture decisions get a linked ADR.

| Question | Example that should distinguish options | Decision owner for review (not an appointment) |
|---|---|---|
| [Conversions #56](https://github.com/erp4us-org/erp4us/issues/56) | Fixed pack versus measured timber volume and mass | Unit steward and Inventory posting owner |
| [NovaMotion execution](novamotion-execution-preview.md) | One ship-complete dispatch versus six plus four under explicit split delivery terms | Manufacturing, Inventory, and fulfillment owners |
| [Private PDF release #17](preview-document-release.md) | Interrupted replacement of shipment evidence versus a service-only completion report | Documents, fulfillment, and security reviewers |
| [Process history #22](novamotion-process-history.md) | A delayed purchase draft after an observed handoff versus an order that needs no inventory | Workflow, fact owners, and security reviewers |
| [Staged purchase approvals #23](preview-budget-approvals.md) | A two-stage NovaMotion draft versus a firm with a different explicitly configured spending policy | Procurement and the authorized budget owner |
| [Runtime diagnostics #122](preview-runtime-diagnostics.md) | Stopped versus absent containers, with no link from diagnostic reads to restart authority | Platform operator and security reviewers |
| [Federated customer knowledge #248](federated-knowledge.md) | A shortage explained with current owner facts and manuals versus a service firm using only authorized work instructions | Maintainers, source owners and security reviewers |

The [command replay decision](../adr/0007-business-foundation-policies.md#bound-command-replay-without-allowing-duplicate-effects-int-003) does not change broker redelivery or subscriber deduplication under ADR 0002.

## Decided for the first reference flows

- [#54](https://github.com/erp4us-org/erp4us/issues/54): [ORG-003](../requirements/catalog/ORG.yaml), Demo Global. One explicitly shared Article identity; description overrides and negotiated prices remain company-local. Override expiry remains a separate question.
- [#58](https://github.com/erp4us-org/erp4us/issues/58): [INV-001](../requirements/catalog/INV.yaml), Demo Trading. Reserve six of ten immediately; separate allocation from dispatch and purchase authorization. Other operating models may need a different policy.
- [ADR 0007](../adr/0007-business-foundation-policies.md): confirmation-time numbering ([#59](https://github.com/erp4us-org/erp4us/issues/59)), offline translation review ([#57](https://github.com/erp4us-org/erp4us/issues/57)), two-clock address corrections ([#55](https://github.com/erp4us-org/erp4us/issues/55)), and bounded command replay ([#65](https://github.com/erp4us-org/erp4us/issues/65)). Approved policies, not runtime availability.
