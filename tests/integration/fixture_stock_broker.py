"""Generate ephemeral stock-proof ACLs; never used by the preview runtime."""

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


@contextmanager
def restartable_stock_broker():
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
    passwords = {
        user: secrets.token_hex(24)
        for user in (*publishers, *consumers, "provisioner")
    }

    def user(name, grants):
        return {
            "user": name,
            "password": passwords[name],
            "permissions": {"publish": grants, "subscribe": [f"_INBOX.{name}.>"]},
        }

    users = [{"user": "provisioner", "password": passwords["provisioner"]}]
    for name, subject in publishers.items():
        users.append(user(name, [subject]))
    for name, (stream, durable) in consumers.items():
        identifier = f"{stream}.{durable}"
        users.append(user(name, [
            f"$JS.API.CONSUMER.INFO.{identifier}",
            f"$JS.API.CONSUMER.MSG.NEXT.{identifier}",
            f"$JS.ACK.{identifier}.>",
        ]))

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
