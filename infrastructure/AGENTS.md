# Infrastructure changes

Follow the [root workflow](../AGENTS.md), [infrastructure standard](../docs/engineering/infrastructure.md) and [infrastructure skill](../.agents/skills/erp4us-infrastructure/SKILL.md).

[erp4us-platform](https://github.com/erp4us-org/erp4us-platform) owns public deployment and lifecycle tooling. The root Compose files and their fixtures here are [backend compatibility paths](../docs/engineering/repository-compatibility.md). Keep them usable by backend CI and the pinned source fallback. Backend-owned service image inputs and producer workflows remain here.
