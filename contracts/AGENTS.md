# Contract changes

Follow the [root workflow](../AGENTS.md), [contracts standard](../docs/engineering/contracts.md) and [contract skill](../.agents/skills/erp4us-contracts/SKILL.md). For NATS, also read the [messaging skill](../.agents/skills/erp4us-messaging/SKILL.md).

Business payloads stay with their service owners. The shared NATS envelope is owned by [erp4us-sdk](https://github.com/erp4us-org/erp4us-sdk); adopt its schema by the [pinned bundle verification process](../docs/engineering/quality-gates.md#local-checks).
