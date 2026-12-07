#!/usr/bin/env python3
"""Opt-in joint restart proof on a disposable Linux host."""

from concurrent.futures import ThreadPoolExecutor
from contextlib import contextmanager
import fcntl
import json
import os
from pathlib import Path
import platform
import re
import shutil
import signal
import subprocess
import tempfile
import time
from uuid import uuid4

import identity_fixture


BACKEND = "49e501b426ec3da8ec6fb10c2880eee34583045d"
BACKEND_URL = "https://github.com/erp4us-org/erp4us.git"
PLATFORM = "4c07e9d44a9a5426033329b92a3ba1653fa13172"
PLATFORM_URL = "https://github.com/erp4us-org/erp4us-platform.git"
OVERLAY = Path(__file__).with_name("compose.diagnostics-restart.yaml").resolve()
DIAGNOSTICS_UID = 42001
RESTART_GRANT = {"platform_permissions": ["platform.service.restart"]}

# Execute clients inside the Diagnostics container: no published ports or test signer
# mounted in it. The Unix client is used only to check Platform's durable replay/expiry.
HTTP_CLIENT = """
import http.client, json, sys
route, token, body = json.load(sys.stdin)
conn = http.client.HTTPConnection("127.0.0.1", 8091, timeout=50)
headers = {"Content-Type": "application/json"}
if token is not None:
    headers["Authorization"] = "Bearer " + token
conn.request("GET" if body is None else "POST", route, body, headers)
response = conn.getresponse()
data = response.read(4096)
print(json.dumps([response.status, response.getheader("Cache-Control"),
                  json.loads(data) if data else None]))
"""
SOCKET_CLIENT = """
import json, socket, sys
with socket.socket(socket.AF_UNIX) as client:
    client.settimeout(45)
    client.connect("/fixture/socket/agent.sock")
    client.sendall(sys.stdin.buffer.read())
    client.shutdown(socket.SHUT_WR)
    with client.makefile("rb") as response:
        print(json.dumps(json.loads(response.read(1025))))
"""
PEER_UID = """
import os, socket, struct
with socket.socket(socket.AF_UNIX) as client:
    client.connect("/fixture/socket/agent.sock")
    _, uid, _ = struct.unpack("3i", client.getsockopt(socket.SOL_SOCKET, socket.SO_PEERCRED, 12))
    print(f"[{os.geteuid()}, {uid}]")
"""


def run(*args, timeout=90, **kwargs):
    return subprocess.run(args, check=True, text=True, timeout=timeout, **kwargs)


def output(*args, **kwargs):
    return run(*args, capture_output=True, **kwargs).stdout.strip()


def eventually(check, detail, seconds=15):
    deadline = time.monotonic() + seconds
    while not check():
        assert time.monotonic() < deadline, detail
        time.sleep(0.1)


def checkout_pin(directory, url, revision):
    env = {
        **os.environ,
        "GIT_CONFIG_GLOBAL": "/dev/null",
        "GIT_CONFIG_NOSYSTEM": "1",
        "GIT_TERMINAL_PROMPT": "0",
    }
    run("git", "init", "--quiet", directory, env=env)
    run("git", "-c", "credential.helper=", "-c", "core.askPass=", "fetch",
        "--no-tags", "--depth", "1", url, revision, cwd=directory, env=env)
    run("git", "checkout", "--quiet", "--detach", "FETCH_HEAD", cwd=directory, env=env)
    assert output("git", "rev-parse", "HEAD", cwd=directory, env=env) == revision


def build_pins(directory):
    backend = directory / "backend"
    platform_source = directory / "platform"
    checkout_pin(backend, BACKEND_URL, BACKEND)
    checkout_pin(platform_source, PLATFORM_URL, PLATFORM)
    print(f"Source pins: Diagnostics {BACKEND}, Platform {PLATFORM}", flush=True)
    target = Path(os.environ["CARGO_TARGET_DIR"])
    for source, package in ((backend, "diagnostics"), (platform_source, "erpctl")):
        run("cargo", "build", "--locked", "-p", package, "--target-dir", target,
            cwd=source, timeout=1200)
    return platform_source, target / "debug"


def identity(directory, shared, actor):
    identity_fixture.DIRECTORY = directory / "signer"
    identity_fixture.KEY = identity_fixture.DIRECTORY / "issuer-test.key"
    previous_umask = os.umask(0o077)
    try:
        identity_fixture.initialize()
    finally:
        os.umask(previous_umask)
    shared_auth = shared / "auth"
    shared_auth.mkdir(mode=0o755)
    source = identity_fixture.DIRECTORY
    shutil.copyfile(source / "issuer-jwks.json", shared_auth / "issuer-jwks.json")
    policy = json.loads((source / "identity-policy.json").read_text())
    policy["principals"].update({
        "restart-operator": {"actor_id": actor, "grants": [], **RESTART_GRANT},
        "other-operator": {"actor_id": str(uuid4()), "grants": [], **RESTART_GRANT},
    })
    (shared_auth / "identity-policy.json").write_text(json.dumps(policy))
    for path in shared_auth.iterdir():
        path.chmod(0o644)


def empty_project(project):
    for kind in ("container", "network", "volume"):
        flags = "-aq" if kind == "container" else "-q"
        assert not output("docker", kind, "ls", flags, "--filter",
                          f"label=com.docker.compose.project={project}"), (
            f"{kind} inventory for {project} is not empty"
        )


class Fixture:
    def __init__(self, directory, project, engine, platform, binaries):
        self.directory = directory
        self.root = directory / "demo"
        self.actor = str(uuid4())
        self.cli = (binaries / "erpctl", "--root", self.root, "--output", "json")
        deployment = json.loads(output(*self.cli, "init", "--profile", "demo"))
        self.target = {"deployment_id": deployment["deployment_id"], "service_id": "manufacturing"}
        self.shared = directory / "wire"
        self.shared.mkdir(mode=0o755)
        shutil.copyfile(binaries / "diagnostics", self.shared / "diagnostics")
        (self.shared / "diagnostics").chmod(0o755)
        identity(directory, self.shared, self.actor)
        socket_dir = self.shared / "socket"
        socket_dir.mkdir(mode=0o750)
        self.endpoint = socket_dir / "agent.sock"
        assert len(os.fsencode(self.endpoint)) < 108, "use a shorter TMPDIR for the Unix socket"
        self.env = {
            **os.environ,
            "RESTART_FIXTURE_UID": str(DIAGNOSTICS_UID),
            "RESTART_FIXTURE_GID": str(os.getegid()),
            "RESTART_FIXTURE_FILES": str(self.shared),
            "RESTART_FIXTURE_DEPLOYMENT": "",
            "RESTART_FIXTURE_AGENT_UID": "",
        }
        self.compose_dir = platform / "tests" / "integration"
        self.compose = (
            "docker", "compose", "--project-name", project, "--env-file", "/dev/null",
            "--project-directory", self.compose_dir, "-f",
            self.compose_dir / "compose.restart-agent.yaml", "-f", OVERLAY,
        )
        self.binding = {
            "project": project,
            "working_directory": str(self.compose_dir),
            "docker_socket": str(engine),
            "actor_id": self.actor,
        }

    def dc(self, *args, **kwargs):
        return run(*self.compose, *args, env=self.env, **kwargs)

    def check_compose(self):
        config = json.loads(self.dc("config", "--format", "json", capture_output=True).stdout)
        assert config["networks"]["default"]["internal"], "fixture network must be internal"
        for name, service in config["services"].items():
            assert not service.get("ports"), f"{name} must not publish ports"
            assert not service.get("privileged"), f"{name} must not use privileged mode"
            assert service.get("network_mode") in (None, "none"), f"unexpected network for {name}"

    @contextmanager
    def agent(self, client_uid=DIAGNOSTICS_UID):
        config = self.root / "restart-agent.json"
        config.touch(mode=0o600, exist_ok=True)
        config.write_text(json.dumps({**self.binding, "diagnostics_uid": client_uid}))
        with subprocess.Popen((*self.cli, "restart-agent", "serve", "--socket",
                               self.endpoint), env=self.env) as server:
            try:
                eventually(lambda: (self.endpoint.is_socket()
                                    and self.endpoint.stat().st_mode & 0o777 == 0o660)
                           or server.poll() is not None,
                           "restart agent did not open its socket")
                assert server.poll() is None, "restart agent exited at startup"
                yield server
            finally:
                server.kill()
                server.wait(timeout=5)
                self.endpoint.unlink(missing_ok=True)

    def diagnostics(self, agent_uid=None):
        self.env["RESTART_FIXTURE_DEPLOYMENT"] = (
            self.target["deployment_id"] if agent_uid is not None else ""
        )
        self.env["RESTART_FIXTURE_AGENT_UID"] = "" if agent_uid is None else str(agent_uid)
        self.dc("up", "-d", "--no-build", "--no-deps", "--force-recreate", "diagnostics")

        def live():
            try:
                return self.client(HTTP_CLIENT, ["/health/live", None, None])[0] == 204
            except subprocess.CalledProcessError:
                return False

        try:
            eventually(live, "Diagnostics did not reach HTTP liveness")
        except AssertionError:
            self.dc("logs", "--no-log-prefix", "diagnostics")
            raise
        # Assert the only mount is the read-only fixture; no daemon socket is
        # available at an alternate path either.
        cid = self.container("diagnostics")[0]
        mounts = json.loads(output("docker", "container", "inspect", "--format",
                                   "{{json .Mounts}}", cid))
        assert [(mount["Destination"], mount["RW"]) for mount in mounts] == [("/fixture", False)]

    def client(self, script, request):
        return json.loads(self.dc("exec", "-T", "diagnostics", "python", "-c", script,
                                  input=json.dumps(request), capture_output=True).stdout)

    def peer_uids(self):
        assert self.client(PEER_UID, None) == [DIAGNOSTICS_UID, os.geteuid()]

    def http(self, operation, body, status, *, subject="restart-operator", reason=None, **claims):
        path = f"/v1/admin/service-restarts:{operation}"
        token = identity_fixture.token(subject=subject, **claims) if subject else None
        actual, cache, data = self.client(HTTP_CLIENT, [path, token, json.dumps(body)])
        assert (actual, cache) == (status, "no-store"), (operation, subject, actual, data)
        if reason is not None:
            assert data == progress(reason), data
        return data

    def preview(self):
        preview = self.http("preview", self.target, 200)
        assert preview["target"] == self.target and preview["snapshot"]["state"] == "running"
        assert preview["expires_at_unix_ms"] > now_ms()
        return preview

    def execute(self, preview, status, reason, *, confirmed=True, **kwargs):
        return self.http("execute", {
            "target": self.target, "preview_id": preview["preview_id"],
            "confirm_restart": confirmed,
        }, status, reason=reason, **kwargs)

    def dispatch(self, preview):
        return {"actor_id": self.actor, "confirm_restart": True, "preview": preview}

    def platform_replay(self, preview, reason):
        assert self.client(SOCKET_CLIENT, {
            "operation": "execute", "dispatch": self.dispatch(preview),
        }) == progress(reason)

    def receipt(self, preview, reason):
        receipt = self.journal()["receipts"][preview["preview_id"]]
        assert receipt == {"dispatch": self.dispatch(preview), "reason": reason}, receipt

    def journal(self):
        return json.loads((self.root / "restart-receipts-v1.json").read_text())

    def container(self, service="manufacturing"):
        container = self.dc("ps", "-aq", service, capture_output=True).stdout.strip()
        return tuple(output("docker", "container", "inspect", "--format",
                            "{{.Id}} {{.State.StartedAt}}", container).split())

    def data(self, *args):
        return self.dc("exec", "-T", "manufacturing", *args, capture_output=True).stdout

    def healthy(self):
        return self.health() == "running healthy"

    def health(self):
        return output("docker", "container", "inspect", "--format",
                      "{{.State.Status}} {{.State.Health.Status}}",
                      self.container()[0])

    def manual_restart(self):
        with (self.root / "operation.lock").open("r+") as lock:
            fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
            self.dc("restart", "--timeout", "1", "manufacturing")
            eventually(self.healthy, "Manufacturing did not recover")


def now_ms():
    return time.time_ns() // 1_000_000


def progress(reason):
    return {"reason": reason, "state": {
        "restart_verified": "restarted", "recovery_required": "recovery_required",
    }.get(reason, "not_started")}


def verify_bindings(fixture):
    before = fixture.container()
    with fixture.agent():
        fixture.diagnostics()
        fixture.http("preview", fixture.target, 503, reason="host_unavailable")
        fixture.diagnostics(os.geteuid() + 1)
        fixture.peer_uids()
        fixture.http("preview", fixture.target, 503, reason="host_unavailable")
    with fixture.agent(client_uid=DIAGNOSTICS_UID + 1):
        fixture.diagnostics(os.geteuid())
        fixture.peer_uids()
        fixture.http("preview", fixture.target, 503, reason="host_unavailable")
    assert fixture.container() == before
    assert not (fixture.root / "restart-receipts-v1.json").exists()


def verify_confirmation(fixture):
    for subject, status, claims in (
        (None, 401, {}),
        ("restart-operator", 401, {"aud": "wrong-audience"}),
        ("synthetic-platform", 403, {}),
        ("synthetic-writer", 403, {}),
    ):
        fixture.http("preview", fixture.target, status, subject=subject, **claims)
    fixture.http("preview", {**fixture.target, "service_id": "unrelated"},
                 400, reason="invalid_request")
    fixture.http("preview", {**fixture.target, "deployment_id": str(uuid4())},
                 403, reason="target_denied")
    before = fixture.container()
    preview = fixture.preview()
    fixture.execute(preview, 403, None, subject="synthetic-platform")
    fixture.execute(preview, 410, "preview_gone", subject="other-operator")
    fixture.execute(preview, 400, "confirmation_required", confirmed=False)
    assert fixture.container() == before
    assert not (fixture.root / "restart-receipts-v1.json").exists()
    with ThreadPoolExecutor(max_workers=2) as pool:
        replies = [pool.submit(fixture.execute, preview, 200, "restart_verified")
                   for _ in range(2)]
        for reply in replies:
            reply.result()
    after = fixture.container()
    assert after[0] == before[0] and after[1] > before[1]
    assert fixture.healthy() and fixture.data("cat", "/data/boots") == "2"
    fixture.receipt(preview, "restart_verified")
    assert set(fixture.journal()["receipts"]) == {preview["preview_id"]}
    assert fixture.journal()["blocked"] is None
    logs = fixture.dc("logs", "--no-log-prefix", "diagnostics", capture_output=True).stdout
    actions = [json.loads(line)["fields"].get("action") for line in logs.splitlines()]
    assert actions.count("confirmation_accepted") == actions.count("dispatch_outcome") == 1
    assert actions.count("replay") == 1
    return preview, after


def verify_stale_and_expired(fixture):
    stale = fixture.preview()
    fixture.manual_restart()
    after = fixture.container()
    fixture.execute(stale, 409, "state_changed")
    fixture.receipt(stale, "state_changed")
    expired = fixture.preview()
    eventually(lambda: now_ms() >= expired["expires_at_unix_ms"],
               "owner preview did not expire", seconds=65)
    fixture.execute(expired, 410, "preview_gone")
    fixture.platform_replay(expired, "preview_gone")
    assert expired["preview_id"] not in fixture.journal()["receipts"]
    assert fixture.container() == after and fixture.data("cat", "/data/boots") == "3"


def interrupt(fixture, agent):
    fixture.data("touch", "/data/fail-next-start")
    preview = fixture.preview()
    before = fixture.container()
    with ThreadPoolExecutor(max_workers=1) as pool:
        confirmation = pool.submit(fixture.execute, preview, 503, "recovery_required")
        eventually(lambda: fixture.container()[1] != before[1],
                   "dispatch did not reach Docker before interruption")
        assert not confirmation.done(), "confirmation returned before the agent was interrupted"
        agent.kill()
        agent.wait(timeout=5)
        confirmation.result()
    return preview


def verify_recovery(fixture, preview):
    interrupted = fixture.container()
    operation = preview["preview_id"]
    fixture.execute(preview, 503, "recovery_required")
    fixture.platform_replay(preview, "recovery_required")
    fixture.receipt(preview, "recovery_required")
    assert fixture.journal()["blocked"]["operation_id"] == operation
    fixture.http("preview", fixture.target, 503, reason="recovery_required")
    assert fixture.container() == interrupted and fixture.data("cat", "/data/boots") == "4"
    eventually(lambda: fixture.health() == "running unhealthy",
               "interrupted container unexpectedly became ready")
    recover = (*fixture.cli, "restart-agent", "recover", "--operation-id")
    rejected = subprocess.run((*recover, operation), capture_output=True, timeout=10)
    assert rejected.returncode and fixture.journal()["blocked"]["operation_id"] == operation
    fixture.data("rm", "/data/fail-next-start")
    fixture.manual_restart()
    restored = fixture.container()
    assert restored[0] == interrupted[0] and restored[1] > interrupted[1]
    assert fixture.data("cat", "/data/boots") == "5"
    run(*recover, operation)
    assert fixture.journal()["blocked"] is None
    fixture.receipt(preview, "recovery_required")
    # A new owner loses the HTTP plan. Platform still retains the original result.
    fixture.diagnostics(os.geteuid())
    fixture.execute(preview, 410, "preview_gone")
    fixture.platform_replay(preview, "recovery_required")
    fixture.preview()
    assert fixture.container() == restored and fixture.healthy()
    assert fixture.data("cat", "/data/boots") == "5"


def rehearse(fixture):
    fixture.dc("up", "-d", "--no-build", "--wait", "--wait-timeout", "45",
               "nats", "manufacturing", "unrelated")
    fixture.data("sh", "-ec", "printf '%s' kept > /data/proof")
    original = fixture.container()
    unrelated = fixture.container("unrelated")
    verify_bindings(fixture)
    print("Disabled restart and both Unix peer UID mismatches denied", flush=True)
    with fixture.agent():
        confirmed, restarted = verify_confirmation(fixture)
    with fixture.agent() as agent:
        fixture.platform_replay(confirmed, "restart_verified")
        assert fixture.container() == restarted and fixture.data("cat", "/data/boots") == "2"
        assert fixture.container("unrelated") == unrelated
        assert fixture.data("cat", "/data/proof") == "kept"
        print("Signed HTTP authorization, single confirmation and durable replay verified", flush=True)
        verify_stale_and_expired(fixture)
        print("Stale and expired previews refused without restarting Manufacturing", flush=True)
        interrupted = interrupt(fixture, agent)
    with fixture.agent():
        verify_recovery(fixture, interrupted)
    assert fixture.container()[0] == original[0]
    assert fixture.container("unrelated") == unrelated
    assert fixture.data("cat", "/data/proof") == "kept"
    print("Interrupted dispatch reconciled without redispatch; other container and data preserved",
          flush=True)


def main():
    assert os.environ.get("ERP4US_RUN_DIAGNOSTICS_RESTART_FIXTURE") == "1", "explicit opt-in required"
    project = os.environ.get("COMPOSE_PROJECT_NAME", "")
    assert re.fullmatch(r"[a-z0-9][a-z0-9-]{0,62}", project), "invalid Platform Compose project"
    assert platform.system() == "Linux" and platform.machine() == "x86_64", "requires Linux amd64"
    assert Path(os.environ["CARGO_TARGET_DIR"]).is_absolute(), "use an absolute CARGO_TARGET_DIR"
    host = os.environ.get("DOCKER_HOST", "unix:///var/run/docker.sock")
    engine = Path(host.removeprefix("unix://"))
    assert host.startswith("unix://") and engine.is_absolute() and engine.is_socket(), (
        "requires an accessible local Docker Unix socket"
    )
    engine = engine.resolve()
    assert os.geteuid() not in (0, DIAGNOSTICS_UID), "run as a distinct non-root host operator"
    assert not os.environ.get("DOCKER_CONTEXT"), "use only the assigned local Docker socket"
    os.environ["DOCKER_HOST"] = f"unix://{engine}"
    security = json.loads(output("docker", "info", "--format", "{{json .SecurityOptions}}"))
    assert not any(item.split(",")[0] in ("name=rootless", "name=userns") for item in security), (
        "requires rootful local Docker with host UID mapping and bind mounts enabled"
    )
    assert engine.stat().st_uid == 0, "requires a root-owned Docker socket"
    docker_version = output("docker", "version", "--format", "{{.Server.Version}}")
    compose_version = output("docker", "compose", "version", "--short")
    print(f"Host prerequisites: Linux amd64, rootful Docker {docker_version}, "
          f"Compose {compose_version}, isolated project {project}", flush=True)
    empty_project(project)
    with tempfile.TemporaryDirectory(prefix="restart-") as scratch:
        directory = Path(scratch).resolve()
        platform_source, binaries = build_pins(directory)
        fixture = Fixture(directory, project, engine, platform_source, binaries)
        fixture.check_compose()
        empty_project(project)
        try:
            rehearse(fixture)
        finally:
            fixture.dc("down", "--volumes")
            empty_project(project)
            print(f"Scoped teardown verified: {project} has no containers, networks or volumes",
                  flush=True)
    print(f"Joint restart proof passed: Diagnostics {BACKEND}, Platform {PLATFORM}")


def terminate(signum, _frame):
    raise SystemExit(128 + signum)


if __name__ == "__main__":
    if not __debug__:
        raise SystemExit("fixture assertions must be enabled")
    signal.signal(signal.SIGTERM, terminate)
    main()
