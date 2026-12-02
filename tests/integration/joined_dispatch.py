"""Prove a real Sales → Inventory → Sales dispatch via scoped JetStream."""

import json
import os
from pathlib import Path
import subprocess
from tempfile import TemporaryDirectory
from urllib.parse import parse_qsl, urlencode, urlsplit
from uuid import uuid4

from fixture_mongo import fixture_replica_databases
from fixture_stock_broker import restartable_stock_broker


STAGES = (
    ("sales", "store::dispatch::persistence::relay::tests::joined::publishes_saved_novamotion_dispatch",
     ("provisioner", "sales_dispatch_relay")),
    ("inventory", "receipt::mongo::tests::novamotion::joined::posts_joined_novamotion_dispatch",
     ("inventory_dispatch", "inventory_dispatch_relay")),
    ("sales", "store::dispatch::persistence::posting::receive::tests::joined::records_inventory_posting_from_the_scoped_durable",
     ("sales_dispatch",)),
)


def cargo(owner):
    return ["cargo", "test", "--locked", "-p", owner]


def database_uri(uri, database):
    endpoint = urlsplit(uri)
    query = urlencode([*parse_qsl(endpoint.query), ("replicaSet", "fixture")])
    return endpoint._replace(path=f"/{database}", query=query).geturl()


def assert_owner_database_access(mongo, internal, databases):
    for owner, other in (("sales", "inventory"), ("inventory", "sales")):
        uri = database_uri(internal[owner], databases[owner])
        mongo(f"""
            const client = new Mongo({json.dumps(uri)});
            const foreign = client.getDB({json.dumps(databases[other])});
            let denied;
            try {{
                denied = foreign.runCommand({{find: "scope_probe", limit: 1}}).code === 13;
            }} catch (error) {{
                denied = error.code === 13;
            }}
            if (!denied) throw Error("Expected foreign database denial");
        """)


def main():
    databases = {
        "sales": f"sales_dispatch_test_{uuid4().hex}",
        "inventory": f"inventory_receipt_test_{uuid4().hex}",
    }
    ignored = {
        owner: subprocess.check_output(
            [*cargo(owner), "--", "--ignored", "--list"], text=True, timeout=120,
        ).splitlines()
        for owner in databases
    }
    for owner, test, _ in STAGES:
        if f"{test}: test" not in ignored[owner]:
            raise RuntimeError(f"expected ignored dispatch proof not found: {test}")

    with (
        TemporaryDirectory(prefix="erp4us-joined-dispatch-") as directory,
        restartable_stock_broker() as (access, restart_broker),
        fixture_replica_databases(databases) as (uris, mongo, internal),
    ):
        assert_owner_database_access(mongo, internal, databases)
        confirmation = Path(directory, "sales-confirmation.json")
        broker = json.loads(access)
        uri_names = {"sales": "SALES_DISPATCH_TEST_MONGO_URI",
                     "inventory": "INVENTORY_RECEIPT_TEST_MONGO_URI"}
        for stage, (owner, test, roles) in enumerate(STAGES):
            if stage > 0:
                # Each stopped application leaves already-acknowledged
                # messages on disk for the next owner after broker restart.
                broker["port"] = restart_broker()
            env = dict(os.environ)
            for name in uri_names.values():
                env.pop(name, None)
            env[uri_names[owner]] = database_uri(uris[owner], databases[owner])
            env["ERP4US_JOINED_DISPATCH_CONFIRMATION_FILE"] = str(confirmation)
            env["ERP4US_STOCK_BROKER_TEST_ACCESS"] = json.dumps({
                "port": broker["port"],
                "passwords": {role: broker["passwords"][role] for role in roles},
            })
            subprocess.run(
                [*cargo(owner), "--", "--ignored", "--exact", test],
                env=env, check=True, timeout=120,
            )


if __name__ == "__main__":
    main()
