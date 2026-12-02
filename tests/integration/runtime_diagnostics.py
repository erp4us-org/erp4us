"""Disposable Compose proof of live runtime and redacted diagnostic logs."""

from contextlib import contextmanager
import json
import os
from pathlib import Path
import signal
import subprocess
import sys
from tempfile import TemporaryDirectory
from time import monotonic, sleep, time_ns
from urllib.error import HTTPError, URLError
from urllib.request import Request, urlopen
from uuid import uuid4

from diagnostics import COMPOSE, ORIGIN, wait as wait_health
from identity_fixture import token


RUNTIME = "/v1/admin/runtime"
LOGS = "/v1/admin/diagnostic-logs"
CANARIES = (b"synthetic-fixture-credential-122", b"synthetic-fixture-payload-122",
            b"unknown_code", b"0" * 100)


def request(path, credential=None, scope_header=False):
    headers = {} if credential is None else {"Authorization": f"Bearer {credential}"}
    if scope_header:
        headers["X-Erp4us-Tenant"] = "unused-fixture-selector"
    try:
        response = urlopen(Request(ORIGIN + path, headers=headers), timeout=5)
    except HTTPError as error:
        response = error
    with response:
        assert response.headers["Cache-Control"] == "no-store"
        data = response.read(65537)
        assert len(data) <= 65536
        assert all(canary not in data for canary in CANARIES)
        return response.status, json.loads(data) if data else None


def wait(path, credential, match):
    deadline = monotonic() + 40
    while monotonic() < deadline:
        try:
            status, body = request(path, credential)
            if status == 200 and match(body):
                return body
        except URLError:
            pass
        sleep(0.5)
    raise AssertionError(f"Expected diagnostics observation did not arrive: {path.split('?')[0]}")


def compose(command, *args, **kwargs):
    return subprocess.run([*command, *args], check=True, timeout=60, **kwargs)


@contextmanager
def observer(directory, project, *, failed=False):
    env = {**os.environ, "PATH": ""} if failed else None
    child = subprocess.Popen([sys.executable, "scripts/observe-preview-runtime.py",
                              "--directory", str(directory), "--project", project], env=env)
    try:
        yield child
    finally:
        if child.poll() is None:
            child.terminate()
            child.send_signal(signal.SIGCONT)
        child.wait(timeout=10)


def runtime_state(credential, expected, *, since=0):
    return wait(RUNTIME, credential, lambda report: report["state"] == "fresh"
                and report["observed_at_unix_ms"] >= since
                and report["services"]["manufacturing"] == expected)


def has_log(report, code):
    return report["state"] == "available" and any(
        entry["code"] == code for entry in report["page"]["records"])


def assert_access(runtime, logs):
    tenant = token(subject="synthetic-tenant-admin")
    monitor = token(subject="synthetic-platform")
    for path in (RUNTIME, LOGS):
        assert request(path)[0] == 401
        assert request(path, tenant)[0] == 403
        assert request(path, monitor)[0] == 403
    assert request(RUNTIME, logs)[0] == 403
    assert request(LOGS, runtime)[0] == 403
    assert request(RUNTIME, token(subject="synthetic-runtime", aud="irrelevant"))[0] == 401
    assert request(RUNTIME + "?project=other", runtime)[0] == 400
    assert request(RUNTIME, runtime, scope_header=True)[0] == 400
    for query in ("limit=101", "limit=0", "limit=1&limit=2", "container=other", "cursor=x"):
        assert request(f"{LOGS}?{query}", logs)[0] == 400


def run(directory, project):
    env = {**os.environ, "ERP4US_DIAGNOSTICS_ARTIFACT_DIR": str(directory)}
    overlay = [*COMPOSE, "-f", "compose.diagnostics-observer.yaml",
               "-f", "tests/integration/compose.diagnostics-proof.yaml"]
    runtime = token(subject="synthetic-runtime")
    logs = token(subject="synthetic-logs")
    monitor = token(subject="synthetic-platform")
    decoys = []
    try:
        compose(overlay, "up", "--no-build", "--no-deps", "--force-recreate",
                "-d", "diagnostics", "manufacturing", "article-relay", env=env)
        wait(RUNTIME, runtime, lambda report: report["state"] == "unavailable")
        wait_health(monitor, {"manufacturing": "ready", "jetstream": "ready"})
        assert request(LOGS, logs) == (200, {"state": "unavailable", "page": None})
        raw = compose(overlay, "logs", "--no-color", "manufacturing", env=env,
                      stdout=subprocess.PIPE, stderr=subprocess.PIPE).stdout
        assert all(canary in raw for canary in CANARIES), "Fixture canary was not emitted"

        with observer(directory, project) as collector:
            report = runtime_state(runtime, "present_running")
            assert report["services"] == dict.fromkeys(
                ("master-data", "manufacturing", "article-relay"), "present_running")
            history = wait(LOGS, logs, lambda report: has_log(report, "manufacturing_listening")
                           and has_log(report, "relay_connected"))["page"]
            after = history["after_cursor"]
            assert request(f"{LOGS}?cursor={after}", token(subject="synthetic-second-logs"))[0] == 410
            assert_access(runtime, logs)

            compose(overlay, "stop", "manufacturing", env=env)
            runtime_state(runtime, "present_exited")
            wait_health(monitor, {"manufacturing": "unreachable", "master-data": "ready"})
            compose(overlay, "start", "manufacturing", env=env)
            runtime_state(runtime, "present_running")
            wait_health(monitor, {"manufacturing": "ready"})
            live = wait(f"{LOGS}?cursor={after}", logs,
                        lambda report: has_log(report, "manufacturing_listening"))["page"]
            assert min(entry["observed_at_unix_ms"] for entry in live["records"]) >= max(
                entry["observed_at_unix_ms"] for entry in history["records"])
            status, next_page = request(f"{LOGS}?cursor={live['after_cursor']}", logs)
            assert status == 200 and not has_log(next_page, "manufacturing_listening")

            subprocess.run(["npm", "run", "test:e2e", "--", "diagnostics-observer.spec.ts"],
                           cwd="ui", check=True, timeout=120)
            payload = (directory / "observation-v1.json").read_bytes()
            assert len(payload) <= 5 * 1024 * 1024 and all(canary not in payload for canary in CANARIES)
            assert any(row["code"] == "manufacturing_listening" for row in json.loads(payload)["logs"]["records"])

            compose(overlay, "stop", "manufacturing", env=env)
            compose(overlay, "rm", "-f", "manufacturing", env=env)
            for decoy_project, oneoff in ((f"{project}-foreign", "False"), (project, "True")):
                name = f"diagnostics-decoy-{uuid4().hex[:12]}"
                subprocess.run([
                    "docker", "run", "--pull", "never", "--network", "none", "--read-only",
                    "--cap-drop", "ALL", "--security-opt", "no-new-privileges", "-d", "--name", name,
                    "--label", f"com.docker.compose.project={decoy_project}",
                    "--label", "com.docker.compose.service=manufacturing",
                    "--label", f"com.docker.compose.oneoff={oneoff}",
                    "--entrypoint", "/bin/sleep", f"{project}-manufacturing", "120",
                ], check=True, timeout=15, stdout=subprocess.DEVNULL)
                decoys.append(name)
            runtime_state(runtime, "absent", since=time_ns() // 1_000_000)
            assert request(f"{LOGS}?cursor={live['after_cursor']}", logs)[0] == 410
            collector.send_signal(signal.SIGSTOP)
            stale = wait(RUNTIME, runtime, lambda report: report["state"] == "stale")
            assert stale["observed_at_unix_ms"] is not None and stale["services"] is None
            assert request(LOGS, logs) == (200, {"state": "unavailable", "page": None})

        with observer(directory, project, failed=True):
            deadline = monotonic() + 10
            while not (directory / "observation-v1.json").exists() and monotonic() < deadline:
                sleep(0.1)
            failed_scan = json.loads((directory / "observation-v1.json").read_bytes())
            assert failed_scan["services"] is None and failed_scan["logs"] is None
            status, unavailable = request(RUNTIME, runtime)
            assert status == 200 and unavailable["state"] == "unavailable"
            assert unavailable["observed_at_unix_ms"] is None and unavailable["services"] is None
        compose(overlay, "up", "--no-build", "--no-deps", "-d", "manufacturing", env=env)
        with observer(directory, project):
            runtime_state(runtime, "present_running")
            wait_health(monitor, {"manufacturing": "ready"})
            assert wait(LOGS, logs, lambda report: has_log(report, "manufacturing_listening"))["page"]["gap_before"]
    finally:
        try:
            if decoys:
                subprocess.run(["docker", "rm", "-f", *decoys], check=True, timeout=20)
        finally:
            # Revert the disposable fixture containers to their ordinary config.
            compose(COMPOSE, "up", "--no-build", "--no-deps", "--force-recreate",
                    "-d", "diagnostics", "manufacturing", "article-relay")


if __name__ == "__main__":
    project = os.environ.get("COMPOSE_PROJECT_NAME", "")
    if (project != "erp4us-ci" and not project.startswith("erp4us-diagnostics-")
            or os.environ.get("ERP4US_RUNTIME_DIAGNOSTICS_E2E") != "1"):
        sys.exit("This proof requires an explicitly opted-in, disposable Compose project")
    with TemporaryDirectory(prefix="erp4us-runtime-proof-") as root:
        directory = Path(root) / "artifact"
        directory.mkdir(mode=0o755)
        run(directory, project)
