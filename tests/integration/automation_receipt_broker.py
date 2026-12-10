"""Extend the disposable broker with the exact v1 Automation owner ACLs."""

import sys
from pathlib import Path

from identity_fixture import TENANT

SUBJECT = f"v1.business.{TENANT}.inventory.event.purchase-receipt.posted.v1"
DURABLE = "procurement-automation-receipts-v1"
STREAM = "ERP4US_BUSINESS_EVENTS_V1"
COMPLETION_SUBJECT = f"v1.business.{TENANT}.manufacturing.event.production-run.completion-recorded.v1"
PRODUCTION_DURABLE = "inventory-production-v1"


def main(output, production=False):
    base = Path("infrastructure/compose/article-nats.conf").read_text()
    marker = "    # Isolated execution fixture appends its scoped users here."
    before, after = base.split(marker)
    # Keep provisioning and diagnostics on their existing credentials. Only the
    # Inventory receipt relay may publish this business fact in this fixture.
    provisioner = 'password: $DEV_NATS_ADMIN_PASSWORD}'
    if before.count(provisioner) != 1:
        raise ValueError("The disposable provisioner ACL must be extended to deny the receipt subject")
    denied = [SUBJECT, COMPLETION_SUBJECT] if production else [SUBJECT]
    deny = ", ".join(f'"{subject}"' for subject in denied)
    before = before.replace(
        provisioner,
        f'password: $DEV_NATS_ADMIN_PASSWORD, permissions: {{publish: {{deny: [{deny}]}}}}}}',
    )
    users = f""",
    {{user: "inventory_automation_receipts", password: $AUTOMATION_RECEIPT_PUBLISH_PASSWORD, permissions: {{
      publish: ["{SUBJECT}"],
      subscribe: ["_INBOX.inventory-automation-receipts.>"]
    }}}},
    {{user: "procurement_automation_receipts", password: $AUTOMATION_RECEIPT_PULL_PASSWORD, permissions: {{
      publish: ["$JS.API.CONSUMER.INFO.{STREAM}.{DURABLE}",
                "$JS.API.CONSUMER.MSG.NEXT.{STREAM}.{DURABLE}",
                "$JS.ACK.{STREAM}.{DURABLE}.>"],
      subscribe: ["_INBOX.procurement-automation-receipts.>"]
    }}}}
"""
    if production:
        users = users.rstrip() + f""",
    {{user: "manufacturing_completion_relay", password: $AUTOMATION_COMPLETION_PASSWORD, permissions: {{
      publish: ["{COMPLETION_SUBJECT}"],
      subscribe: ["_INBOX.manufacturing_completion_relay.>"]
    }}}},
    {{user: "inventory_production", password: $AUTOMATION_PRODUCTION_PASSWORD, permissions: {{
      publish: ["$JS.API.CONSUMER.INFO.{STREAM}.{PRODUCTION_DURABLE}",
                "$JS.API.CONSUMER.MSG.NEXT.{STREAM}.{PRODUCTION_DURABLE}",
                "$JS.ACK.{STREAM}.{PRODUCTION_DURABLE}.>"],
      subscribe: ["_INBOX.inventory_production.>"]
    }}}}
"""
    Path(output).write_text(before.rstrip() + users + after)


if __name__ == "__main__":
    import argparse

    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("output")
    parser.add_argument("--production", action="store_true")
    args = parser.parse_args()
    main(args.output, args.production)
