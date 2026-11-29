"""Run the #126 read across the real owners in a new disposable Compose project."""
from contextlib import ExitStack
from datetime import datetime, timedelta
import json
import os
from pathlib import Path
import socket
import subprocess
from tempfile import TemporaryDirectory
from uuid import uuid4


PLANNER = "synthetic-allocation-planner"
EXPLAINER = "synthetic-path-explainer"
RECEIVER = "synthetic-allocation-receiver"
READ_ALLOCATION = "inventory.material-allocation.read"
READ_SOURCE = "procurement.purchase-order.receipt-source.read"
PORTS = ("ERP4US_PORT", "ERP4US_MANUFACTURING_PORT", "ERP4US_SALES_PORT",
         "ERP4US_INVENTORY_PORT", "ERP4US_PROCUREMENT_PORT")
FILES = ("compose.yaml", "compose.delivery.yaml", "compose.manufacturing.yaml",
         "compose.sales.yaml", "compose.sales-events.yaml", "compose.inventory.yaml",
         "compose.procurement.yaml", "compose.procurement-approvals.yaml")
PROOF = "tests/integration/compose.material-allocation-proof.yaml"


def fixture_ports(keys=PORTS):
    # Keep each selection bound until all five distinct loopback ports are chosen.
    with ExitStack() as held:
        ports = {}
        for key in keys:
            listener = held.enter_context(socket.socket())
            listener.bind(("127.0.0.1", 0))
            ports[key] = str(listener.getsockname()[1])
        return ports


def fixture_identity():
    from identity_fixture import (DIRECTORY, EXTERNAL_ORGANIZATION, ORGANIZATION,
                                  OTHER_ORGANIZATION, OTHER_TENANT, TENANT, initialize)

    initialize()  # Raises rather than changing an existing identity directory.
    policy_path = DIRECTORY / "identity-policy.json"
    policy = json.loads(policy_path.read_text())

    def grant(tenant, organization, *permissions):
        return {"tenant_id": tenant, "organization_id": organization, "permissions": permissions}

    policy["principals"][PLANNER] = {
        "actor_id": str(uuid4()),
        "grants": [
            grant(TENANT, ORGANIZATION, READ_ALLOCATION),
            grant(TENANT, OTHER_ORGANIZATION, READ_ALLOCATION),
            grant(OTHER_TENANT, EXTERNAL_ORGANIZATION, READ_ALLOCATION),
        ],
    }
    policy["principals"][RECEIVER] = {
        "actor_id": str(uuid4()),
        "grants": [grant(TENANT, ORGANIZATION, READ_SOURCE,
                         "inventory.purchase-receipt.read", "inventory.purchase-receipt.post")],
    }
    policy["principals"][EXPLAINER] = {
        "actor_id": str(uuid4()),
        "grants": [grant(TENANT, ORGANIZATION, READ_ALLOCATION, "manufacturing.plan.read",
                         "sales.order.read", "inventory.reservation.read")],
    }
    policy_path.write_text(json.dumps(policy) + "\n")


def check_layout(compose, project, ports):
    config = json.loads(compose("--profile", "seed", "config", "--format", "json", capture=True))
    services = config["services"]
    actual = sorted((port.get("host_ip"), str(port["published"]))
                    for service in services.values() for port in service.get("ports", []))
    expected = sorted(("127.0.0.1", port) for port in ports.values())
    volumes = config.get("volumes", {}).values()
    if (config["name"] != project or actual != expected
            or any(item.get("external") or not item["name"].startswith(f"{project}_") for item in volumes)):
        raise RuntimeError("Allocation proof requires its own project and five loopback ports")
    assert services["inventory"]["image"] == f"{project}-inventory-allocation-proof"
    for service in ("inventory-seed", "inventory-consumer-init", "inventory-worker", "inventory-plan-relay"):
        assert services[service]["image"] == f"{project}-inventory"
        assert "ERP4US_INVENTORY_ALLOCATION_PROOF_EPOCH" not in services[service]["environment"]


def exercise(compose):
    from delivery import eventually
    from identity_fixture import EXTERNAL_ORGANIZATION, OTHER_ORGANIZATION, OTHER_TENANT, TENANT, token
    from procurement_handoff import PROCUREMENT
    from procurement_issuance import command_for
    from procurement_terms import PRICES
    from sales_inventory import INVENTORY, SALES, committed_reservation, confirmed
    from smoke import request, wait_until_ready

    def call(path, *, data=None, expected=200, subject="synthetic-writer", **kwargs):
        payload = json.dumps(data).encode() if data is not None else None
        bearer = token(subject=subject) if subject is not None else None
        status, headers, result = request(path, payload, bearer=bearer, **kwargs)
        assert status == expected, (path, expected, status)
        assert headers["Cache-Control"] == "no-store"
        return result

    wait_until_ready()
    manufacturing = f"http://127.0.0.1:{os.environ['ERP4US_MANUFACTURING_PORT']}"
    for origin in (SALES, manufacturing, INVENTORY, PROCUREMENT):
        wait_until_ready(origin)
    customers = call("/v1/partners?role=customer")["items"]
    atlas = next(partner["id"] for partner in customers if partner["code"] == "CUS-ATLAS")
    order = confirmed(atlas, "NM-1000")
    reservation = eventually(lambda: committed_reservation(order), "confirmed Sales line reserved by Inventory")
    assert reservation["outstanding"] == "10"

    line = f"/v1/inventory/reservations/{order['id']}/{order['line']['id']}"
    plan_path = f"{line}/material-plan"
    allocation_path = f"{line}/material-allocation"

    def allocation(**kwargs):
        arguments = {"subject": PLANNER, **kwargs}
        return call(allocation_path, origin=INVENTORY, **arguments)

    assert allocation(expected=409) == {"code": "material_allocation_not_established"}
    status, _, historical = request(plan_path, b"", origin=INVENTORY)
    assert status == 201, status  # Inventory resolves the pinned tree through real Manufacturing.
    first = allocation()
    assert (first["plan_id"], first["order_id"], first["line_id"], first["warehouse_id"]) == (
        historical["id"], order["id"], order["line"]["id"], reservation["warehouse_id"])
    assert (first["product_sku"], first["product_revision"], first["unit"]) == ("NM-1000", "A", "EA")
    before_time = datetime.fromisoformat(first["snapshot_at"])
    assert before_time.utcoffset() == timedelta(0)
    before = {"sku": "NM-ENDPLATE", "required": "20", "held": "8", "missing": "12"}
    assert [row for row in first["materials"] if row["sku"] == "NM-ENDPLATE"] == [before]
    assert allocation(expected=403, subject=RECEIVER) is None
    assert allocation(expected=403, subject="synthetic-planning-reader") is None
    assert allocation(expected=401, subject=None) is None
    for scope in ((TENANT, OTHER_ORGANIZATION), (OTHER_TENANT, EXTERNAL_ORGANIZATION)):
        assert allocation(expected=404, scope=scope) is None
    print("Inventory verified 20 needed / 8 held / 12 missing through the live plan")

    def paths(revision, *, sku="NM-ENDPLATE", **kwargs):
        arguments = {"subject": EXPLAINER, **kwargs}
        path = f"{allocation_path}/materials/{sku}/paths?allocation_revision={revision}"
        return call(path, origin=INVENTORY, **arguments)

    first_trace = paths(first["allocation_revision"])
    assert first_trace == {
        "plan_id": historical["id"], "sku": "NM-ENDPLATE",
        "allocation_revision": first["allocation_revision"], "attribution": "single_affected_path",
        "paths": [{"reference": first_trace["paths"][0]["reference"], "segments": [
            {"sku": "NM-1000", "revision": "A"}, {"sku": "NM-1100", "revision": "A"},
            {"sku": "NM-ENDPLATE", "revision": None},
        ]}],
    }
    assert paths(first["allocation_revision"], subject=PLANNER, expected=403) is None
    assert paths(first["allocation_revision"], sku="NM-SCREW", expected=409) == {
        "code": "material_shortage_not_established"
    }

    handoff_path = f"{plan_path}/procurement-handoff"
    assert request(handoff_path, b"", origin=INVENTORY)[0] == 201
    proposal_path = f"/v1/procurement/proposals/by-plan/{historical['id']}"

    def read_proposal():
        status, _, result = request(proposal_path, origin=PROCUREMENT)
        assert status in (200, 404), status
        return result if status == 200 else None

    proposal = eventually(read_proposal, "real Procurement draft after JetStream handoff")
    suppliers = call("/v1/partners?role=supplier")["items"]
    supplier = next(row["id"] for row in suppliers if row["code"] == "SUP-VECTORDRIVE")
    terms = call(f"{proposal_path}/terms", expected=201, origin=PROCUREMENT, data={
        "command_id": str(uuid4()), "expected_revision": 0,
        "lines": [{"sku": row["sku"], "revision": row["revision"],
                   "supplier_id": supplier, "unit_price": PRICES[row["sku"]]} for row in proposal["lines"]],
    })
    assert terms["total"] == "1882.40"
    pending = call(f"{proposal_path}/approval", origin=PROCUREMENT)
    for stage, actor in (("department", "synthetic-department-approver"), ("budget", "synthetic-budget-approver")):
        approved = call(f"{proposal_path}/approval", expected=201, subject=actor, origin=PROCUREMENT,
                        data={**command_for(pending), "stage_key": stage})
    assert approved["state"] == "approved"
    purchase_path = f"{proposal_path}/purchase-orders"
    issued = call(purchase_path, expected=201, subject="synthetic-purchase-issuer",
                  origin=PROCUREMENT, data=command_for(approved))
    assert issued["state"] == "issued"
    expected_only = allocation()
    assert expected_only["allocation_revision"] == first["allocation_revision"]
    assert expected_only["materials"] == first["materials"]
    source_path = f"{purchase_path}/receipt-source"
    assert call(source_path, expected=403, subject=PLANNER, origin=PROCUREMENT) is None
    source = call(source_path, subject=RECEIVER, origin=PROCUREMENT)
    plate, = (row for row in source["lines"] if row["sku"] == "NM-ENDPLATE")
    assert plate["ordered_pieces"] == "12"

    receipt_path = f"{plan_path}/purchase-orders/{plate['purchase_order_id']}/lines/{plate['purchase_line_id']}/receipts"
    prepared = call(f"{receipt_path}/intent", expected=201, subject=RECEIVER, origin=INVENTORY,
                    data={"pieces": "6", "acknowledged_receipt_id": None})
    assert allocation()["allocation_revision"] == first["allocation_revision"]
    intent = {"receipt_id": prepared["receipt_id"], "pieces": "6"}
    assert call(receipt_path, expected=403, subject=PLANNER, origin=INVENTORY, data=intent) is None
    booked = call(receipt_path, expected=201, subject=RECEIVER, origin=INVENTORY, data=intent)
    assert booked["allocation_after"]["receipt_allocated_pieces"] == "6"
    after = allocation()
    assert after["allocation_revision"] != first["allocation_revision"]
    assert datetime.fromisoformat(after["snapshot_at"]) >= before_time
    expected_after = [{**row, "held": "14", "missing": "6"} if row["sku"] == "NM-ENDPLATE" else row
                      for row in first["materials"]]
    assert after["materials"] == expected_after
    assert call(plan_path, origin=INVENTORY) == historical
    assert paths(first["allocation_revision"], expected=409) == {"code": "allocation_revision_changed"}
    assert paths(after["allocation_revision"]) == {
        **first_trace, "allocation_revision": after["allocation_revision"]
    }

    compose("stop", "procurement")
    compose("restart", "inventory")
    wait_until_ready(INVENTORY)
    assert call(receipt_path, subject=RECEIVER, origin=INVENTORY, data=intent) == booked
    reopened = allocation()
    assert reopened["allocation_revision"] == after["allocation_revision"]
    assert reopened["materials"] == expected_after
    print("Issued supply left holds unchanged; real receipt, allocation and recovered replay verified 20 / 14 / 6")
    if os.getenv("ERP4US_ALLOCATION_BROWSER_E2E") == "1":
        browser_env = dict(
            os.environ, **fixture_ports(("ERP4US_PLAYWRIGHT_FIXTURE_PORT",)),
            ERP4US_REAL_OIDC_E2E="0", CI="1",
            ERP4US_TEST_BUILD_ORDER=order["id"], ERP4US_TEST_BUILD_LINE=order["line"]["id"],
        )
        subprocess.run(
            ["npm", "--prefix", "ui", "run", "test:e2e", "--", "tests/build-blocker.spec.ts",
             "--grep", "live owner proof", "--workers=1"],
            env=browser_env, check=True, timeout=150,
        )
    compose("stop", "manufacturing")
    assert paths(reopened["allocation_revision"], expected=503) is None
    assert allocation()["materials"] == expected_after
    print("Pinned path reauthorized; stale revisions and unavailable Manufacturing disclose no paths")


def main():
    with TemporaryDirectory(prefix="erp4us-allocation-proof-") as scratch:
        fixture = Path(scratch).resolve()
        project = f"erp4us-allocation-proof-{uuid4().hex[:12]}"
        ports = fixture_ports()
        env_file = str(fixture / "environment")
        identity = str(fixture / "synthetic-identity")
        os.environ.update({
            **ports, "COMPOSE_PROJECT_NAME": project, "COMPOSE_PARALLEL_LIMIT": "2",
            "ERP4US_ENV_FILE": env_file, "ERP4US_TEST_ENV_FILE": env_file,
            "ERP4US_IDENTITY_DIR": identity, "ERP4US_TEST_IDENTITY_DIR": identity,
            "ERP4US_MASTER_DATA_IMAGE": f"{project}-master-data",
            "ERP4US_INVENTORY_ALLOCATION_PROOF_EPOCH": str(uuid4()),
            "ERP4US_PROCUREMENT_BUDGET_POLICY_FILE": "./contracts/examples/procurement/budget-policy-v1.json",
        })
        subprocess.run(["sh", "scripts/init-dev.sh"], check=True, timeout=30)
        fixture_identity()
        # Shell-exported developer passwords take precedence over --env-file.
        # The test project must use only the credentials just generated for it.
        compose_env = {key: value for key, value in os.environ.items() if not key.startswith("DEV_")}

        def compose(*args, capture=False, with_proof=True):
            files = (*FILES, PROOF) if with_proof else FILES
            command = ["docker", "compose", "-p", project, "--env-file", env_file]
            for file in files:
                command.extend(("-f", file))
            return subprocess.run([*command, *args], env=compose_env, check=True, timeout=900, text=True,
                                  stdout=subprocess.PIPE if capture else None).stdout

        check_layout(compose, project, ports)
        compose("build", "inventory", with_proof=False)
        compose("build", "master-data", "delivery-init", "manufacturing", "sales", "inventory", "procurement")
        try:
            compose("up", "--no-build", "-d", "master-data", "manufacturing", "sales", "inventory", "procurement")
            for seed in ("manufacturing-seed", "master-data-seed", "inventory-seed"):
                compose("run", "--rm", "-T", seed)
            compose("up", "--no-build", "-d", "sales-relay", "inventory-worker", "inventory-plan-relay", "procurement-worker")
            exercise(compose)
        finally:
            compose("down", "-v")


if __name__ == "__main__":
    main()
