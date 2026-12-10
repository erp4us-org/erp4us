"""Generate ephemeral stock-proof ACLs for disposable test brokers."""

from contextlib import contextmanager
import json
from pathlib import Path
import secrets
from tempfile import TemporaryDirectory

from fixture_nats import restartable_jetstream


@contextmanager
def fixture_stock_broker():
    with restartable_stock_broker() as (access, _):
        yield access


def stock_credentials():
    return {
        role: secrets.token_hex(24)
        for role in (
            "manufacturing_completion_relay", "sales_dispatch_relay", "inventory_dispatch_relay",
            "inventory_production", "inventory_dispatch", "sales_dispatch",
        )
    }


def stock_users(passwords):
    nova = "ddcae139-c1e8-47d2-8b48-349cb6f30ce5"
    event_stream = "ERP4US_BUSINESS_EVENTS_V1"
    command_stream = "ERP4US_BUSINESS_COMMANDS_V1"
    publishers = {
        "manufacturing_completion_relay": f"v1.business.{nova}.manufacturing.event.production-run.completion-recorded.v1",
        "sales_dispatch_relay": f"v1.business.{nova}.inventory.command.dispatch.ship-complete.v1",
        "inventory_dispatch_relay": f"v1.business.{nova}.inventory.event.dispatch.stock-posted.v1",
    }
    consumers = {
        "inventory_production": (event_stream, "inventory-production-v1"),
        "inventory_dispatch": (command_stream, "inventory-dispatch-v1"),
        "sales_dispatch": (event_stream, "sales-dispatch-v1"),
    }
    def user(name, grants):
        return {
            "user": name,
            "password": passwords[name],
            "permissions": {"publish": grants, "subscribe": [f"_INBOX.{name}.>"]},
        }

    users = []
    for name, subject in publishers.items():
        users.append(user(name, [subject]))
    for name, (stream, durable) in consumers.items():
        identifier = f"{stream}.{durable}"
        users.append(user(name, [
            f"$JS.API.CONSUMER.INFO.{identifier}",
            f"$JS.API.CONSUMER.MSG.NEXT.{identifier}",
            f"$JS.ACK.{identifier}.>",
        ]))

    return users


@contextmanager
def restartable_stock_broker():
    passwords = dict(stock_credentials(), provisioner=secrets.token_hex(24))
    users = [{"user": "provisioner", "password": passwords["provisioner"]}, *stock_users(passwords)]
    with TemporaryDirectory(prefix="erp4us-stock-broker-") as directory:
        config = Path(directory, "nats.conf")
        config.write_text(
            'max_payload: 8192\njetstream { store_dir: "/tmp/erp4us-stock-jetstream" }\n'
            "authorization {\nusers: " + json.dumps(users) + "\n}\n"
        )
        # The owner-only parent protects the ephemeral credentials on the
        # host. NATS can read the directly bound file in the test container.
        config.chmod(0o444)
        with restartable_jetstream(config) as (port, restart):
            yield json.dumps({"port": port, "passwords": passwords}), restart


@contextmanager
def restartable_exact_plan_broker(tenant):
    subject = f"v1.business.{tenant}.inventory.event.material-plan.netted.v2"
    receipt = f"v1.business.{tenant}.inventory.event.purchase-receipt.posted.v2"
    stream = "ERP4US_BUSINESS_EVENTS_V2"
    durable = "procurement-material-plans-v2"
    identifier = f"{stream}.{durable}"
    receipt_identifier = f"{stream}.procurement-purchase-receipts-v2"
    grants = {
        "provisioner": [
            f"$JS.API.STREAM.CREATE.{stream}",
            f"$JS.API.STREAM.INFO.{stream}",
            f"$JS.API.STREAM.MSG.GET.{stream}",
            f"$JS.API.CONSUMER.CREATE.{identifier}.{subject}",
            f"$JS.API.CONSUMER.DURABLE.CREATE.{identifier}",
            f"$JS.API.CONSUMER.INFO.{identifier}",
            f"$JS.API.CONSUMER.CREATE.{receipt_identifier}.{receipt}",
            f"$JS.API.CONSUMER.DURABLE.CREATE.{receipt_identifier}",
        ],
        "inventory_exact_plan_relay": [subject],
        "inventory_exact_receipt_relay": [receipt],
        "procurement_exact_inventory": [
            f"$JS.API.CONSUMER.INFO.{identifier}",
            f"$JS.API.CONSUMER.MSG.NEXT.{identifier}",
            f"$JS.ACK.{identifier}.>",
        ],
        "procurement_exact_receipts": [
            f"$JS.API.CONSUMER.INFO.{receipt_identifier}",
            f"$JS.API.CONSUMER.MSG.NEXT.{receipt_identifier}",
            f"$JS.ACK.{receipt_identifier}.>",
        ],
    }
    passwords = {role: secrets.token_hex(24) for role in grants}
    users = [
        {"user": role, "password": passwords[role],
         "permissions": {"publish": subjects, "subscribe": [f"_INBOX.{role}.>"]}}
        for role, subjects in grants.items()
    ]
    with TemporaryDirectory(prefix="erp4us-exact-plan-broker-") as directory:
        config = Path(directory, "nats.conf")
        config.write_text(
            'max_payload: 8192\njetstream { store_dir: "/tmp/erp4us-exact-jetstream" }\n'
            "authorization {\nusers: " + json.dumps(users) + "\n}\n"
        )
        config.chmod(0o444)
        with restartable_jetstream(config) as (port, restart):
            yield {"port": port, "passwords": passwords}, restart
