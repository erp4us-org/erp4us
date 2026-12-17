# ADR 0005: Versioned NATS transport and shared Rust adapter

**Status:** implemented; background in [the transport RFC issue](https://github.com/erp4us-org/erp4us/issues/97).

Use one broker per deployment environment, with `config`, `business` and `diagnostics` as logical layers, not deployment stages. All new application subjects use `v<protocol-major>.<layer>.<scope>.<domain>.<kind>.<resource>.<action>.v<schema-major>`. Full versions travel in headers and the envelope. These are independent version axes; service and library have their own versions. See the [wire specification](../specifications/nats-messaging.md) for the normative rules.

Retain [ADR 0002](0002-at-least-once.md): durable delivery uses a local outbox, broker acknowledgement, and a local idempotent consumer. Keep Core NATS for queries and ephemeral messages. Avoid three brokers at bootstrap, shared business models, and unscoped subjects. The shared Rust crate owns transport validation, not authorization or database policy.

Master Data commits Article registration and its outbox entry together.
Article Delivery runs relay, receipts, replay and provisioning as separate roles.
See [broker operations](../../infrastructure/nats/README.md).
