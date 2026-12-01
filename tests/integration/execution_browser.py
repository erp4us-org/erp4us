"""Run the approved NovaMotion browser proof in a new loopback-only project."""

import argparse
import json
import os
from pathlib import Path
import signal
import socket
import subprocess
from tempfile import TemporaryDirectory
from uuid import uuid4

from fixture_stock_broker import stock_credentials, stock_users


ROOT = Path(__file__).resolve().parents[2]
PORTS = {
    "ERP4US_PORT": "18180",
    "ERP4US_MANUFACTURING_PORT": "18190",
    "ERP4US_DIAGNOSTICS_PORT": "18191",
    "ERP4US_SALES_PORT": "18192",
    "ERP4US_INVENTORY_PORT": "18193",
    "ERP4US_PROCUREMENT_PORT": "18194",
}
FILES = (
    "compose.yaml", "compose.delivery.yaml", "compose.manufacturing.yaml",
    "compose.preview-identity.yaml", "compose.diagnostics.yaml", "compose.sales.yaml",
    "compose.sales-events.yaml", "compose.inventory.yaml", "compose.procurement.yaml",
    "compose.procurement-approvals.yaml", "tests/integration/compose.execution-proof.yaml",
)


def run(command, env, *, timeout, input=None):
    subprocess.run(command, env=env, cwd=ROOT, timeout=timeout, check=True,
                   input=input, text=True)


def fresh_ports():
    for port in (*PORTS.values(), "14200", "19443"):
        with socket.socket() as probe:
            # A stopped proof can leave closed loopback connections in TIME_WAIT.
            probe.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
            try:
                probe.bind(("127.0.0.1", int(port)))
                probe.listen(1)
            except OSError as error:
                raise RuntimeError(f"Execution proof loopback port {port} is already in use") from error


def fixture_environment(directory, project):
    env = {name: value for name, value in os.environ.items()
           if not name.startswith(("DEV_", "COMPOSE_", "ERP4US_"))}
    identity = directory / "identity"
    env.update(PORTS)
    env.update(
        CI="1",
        COMPOSE_PROJECT_NAME=project,
        COMPOSE_PARALLEL_LIMIT="1",
        ERP4US_IDENTITY_DIR=str(identity),
        ERP4US_ENV_FILE=str(directory / "compose.env"),
        ERP4US_MASTER_DATA_IMAGE=f"{project}-master-data",
        ERP4US_PROCUREMENT_BUDGET_POLICY_FILE=str(ROOT / "contracts/examples/procurement/budget-policy-v1.json"),
        ERP4US_REAL_OIDC_E2E="1",
        ERP4US_EXECUTION_E2E="1",
        ERP4US_PURCHASE_TERMS_E2E="1",
        ERP4US_PREVIEW_BUDGET_APPROVALS="1",
        ERP4US_BUDGET_APPROVAL_E2E="1",
        ERP4US_PREVIEW_PURCHASE_ISSUANCE="1",
        ERP4US_PURCHASE_ISSUANCE_E2E="1",
        ERP4US_PREVIEW_RECEIVING="1",
        ERP4US_RECEIVING_BROWSER_E2E="1",
    )
    run(["sh", "scripts/init-dev.sh"], env, timeout=30)
    run(["python3", "scripts/preview-identity.py", "prepare-execution", str(identity)], env, timeout=30)
    policy = json.loads((identity / "identity-policy.json").read_text())
    if policy["issuer"] != "https://127.0.0.1:19443/realms/erp4us-execution":
        raise RuntimeError("The generated policy does not use the isolated execution issuer")
    for role, permission in (
        ("ERP4US_MFG_COMPLETER_ACTOR_ID", "manufacturing.production-run.complete"),
        ("ERP4US_SALES_DISPATCHER_ACTOR_ID", "sales.order.dispatch"),
    ):
        [actor] = [entry["actor_id"] for entry in policy["principals"].values()
                   if any(permission in grant["permissions"] for grant in entry["grants"])]
        env[role] = actor
    credentials = stock_credentials()
    env.update({f"ERP4US_NATS_{name.upper()}": value for name, value in credentials.items()})

    marker = "    # Isolated execution fixture appends its scoped users here."
    config = (ROOT / "infrastructure/compose/article-nats.conf").read_text()
    before, tail = config.split(marker)
    users = ",\n".join(f"    {json.dumps(user)}" for user in stock_users(credentials))
    broker = directory / "execution-nats.conf"
    broker.write_text(before.rstrip() + ",\n" + users + tail)
    broker.chmod(0o444)  # Its parent is private; only the broker mounts this file.
    env["ERP4US_EXECUTION_NATS_CONFIG"] = str(broker)
    return env


def reconcile_inventory(compose, env):
    credentials = dict(line.split("=", 1) for line in
                       Path(env["ERP4US_ENV_FILE"]).read_text().splitlines())
    password = credentials["DEV_INVENTORY_MONGO_PASSWORD"]
    uri = f"mongodb://inventory_app:{password}@mongo:27017/inventory?replicaSet=erp4us&readConcernLevel=majority"
    script = (ROOT / "tests/integration/verify_execution_inventory.js").read_text()
    run([*compose, "exec", "-T", "mongo", "mongosh", "--quiet", "--nodb",
         "--file", "/dev/stdin"], env, timeout=30,
        input=f"const inventoryUri = {json.dumps(uri)};\n{script}")


def main(check_only=False, browser="chromium"):
    if not check_only:
        fresh_ports()
    project = f"erp4us-execution-{uuid4().hex[:12]}"
    with TemporaryDirectory(prefix="erp4us-execution-") as raw_directory:
        directory = Path(raw_directory)
        env = fixture_environment(directory, project)
        compose = ["docker", "--context", "default", "compose", "-p", project,
                   "--env-file", env["ERP4US_ENV_FILE"]]
        for path in FILES:
            compose.extend(("-f", path))
        run([*compose, "config", "--quiet"], env, timeout=30)
        if check_only:
            return
        try:
            run([*compose, "up", "--build", "-d", "preview-identity"], env, timeout=2400)
            run(["python3", "scripts/preview-identity.py", "configure-execution",
                 env["ERP4US_IDENTITY_DIR"]], env, timeout=120)
            run([*compose, "up", "--build", "-d", "master-data", "manufacturing", "sales",
                 "sales-relay", "inventory", "procurement", "diagnostics", "article-relay"],
                env, timeout=4200)
            for seed in ("manufacturing-seed", "master-data-seed", "inventory-seed"):
                run([*compose, "run", "--rm", "-T", seed], env, timeout=120)
            run([*compose, "up", "--no-build", "-d", "inventory-worker", "inventory-plan-relay",
                 "procurement-worker", "manufacturing-completion-relay", "inventory-production-worker",
                 "sales-dispatch-relay", "inventory-dispatch-worker", "inventory-dispatch-result-relay",
                 "sales-dispatch-result-worker"], env, timeout=240)
            run(["npm", "--prefix", "ui", "run", "test:e2e", "--", "--workers=1",
                 "--browser", browser, "tests/preview-signin.spec.ts"], env, timeout=900)
            reconcile_inventory(compose, env)
        finally:
            run([*compose, "down", "--volumes"], env, timeout=180)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--check-config", action="store_true")
    parser.add_argument("--browser", choices=("chromium", "firefox"), default="chromium")
    args = parser.parse_args()
    signal.signal(signal.SIGTERM, signal.default_int_handler)
    main(check_only=args.check_config, browser=args.browser)
