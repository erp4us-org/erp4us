#!/usr/bin/env python3
"""Publish sanitized diagnostics for one disposable project on the local Docker host."""

import argparse
from collections import deque
from datetime import datetime, timedelta, timezone
import fcntl
import json
import os
from pathlib import Path
import re
import selectors
import signal
import subprocess
import time
from uuid import uuid4


SERVICES = ("master-data", "manufacturing", "article-relay")
STATES = {"running": "present_running", "exited": "present_exited"}
DIAGNOSTICS = {
    "manufacturing": {
        b"erp4us-diagnostic-v1 manufacturing_listening": ("info", "manufacturing_listening"),
        b"erp4us-diagnostic-v1 plan_read_unavailable": ("error", "plan_read_unavailable"),
    },
    "article-relay": {
        b"erp4us-diagnostic-v1 relay_connected": ("info", "relay_connected"),
        b"erp4us-diagnostic-v1 relay_delivery_delayed": ("warning", "relay_delivery_delayed"),
    },
}
POLL_SECONDS = 5
DAY_MS = 24 * 60 * 60 * 1000
ARTIFACT_BYTES = 5 * 1024 * 1024
MAX_LOG_LINES = 2000
EPOCH = datetime(1970, 1, 1, tzinfo=timezone.utc)
STAMP = re.compile(rb"[0-9]{4}-[0-9]{2}-[0-9]{2}T[0-9]{2}:[0-9]{2}:[0-9]{2}(?:\.[0-9]{1,9})?Z")
PROJECT = re.compile(r"[a-z0-9][a-z0-9_-]{0,62}")
FORMAT = ('{{.ID}}\t{{.Label "com.docker.compose.project"}}'
          '\t{{.Label "com.docker.compose.service"}}'
          '\t{{.Label "com.docker.compose.oneoff"}}\t{{.State}}')


class ObservationFailed(Exception):
    """A Docker query could not deliver a complete bounded observation."""


def docker(args, byte_limit, *, logs=False):
    # Accept a host-local socket only (the disposable CI engine has its own).
    host = os.getenv("DOCKER_HOST", "unix:///var/run/docker.sock")
    if not host.startswith("unix:///"):
        raise ObservationFailed
    # Raw output stays in bounded memory, including stderr from container logs.
    with subprocess.Popen(
        ["docker", "--host", host, *args],
        stdout=subprocess.PIPE,
        stderr=subprocess.STDOUT if logs else subprocess.DEVNULL,
        env={key: value for key, value in os.environ.items()
             if key not in {"DOCKER_CONTEXT", "DOCKER_HOST", "DOCKER_TLS", "DOCKER_TLS_VERIFY"}},
    ) as process:
        deadline = time.monotonic() + 3
        data = bytearray()
        try:
            with selectors.DefaultSelector() as selector:
                selector.register(process.stdout, selectors.EVENT_READ)
                while True:
                    remaining = deadline - time.monotonic()
                    if remaining <= 0 or not selector.select(remaining):
                        raise ObservationFailed
                    chunk = os.read(process.stdout.fileno(), min(65536, byte_limit + 1 - len(data)))
                    if not chunk:
                        break
                    data.extend(chunk)
                    if len(data) > byte_limit:
                        raise ObservationFailed
            if process.wait(timeout=max(0, deadline - time.monotonic())) != 0:
                raise ObservationFailed
        except subprocess.TimeoutExpired as error:
            raise ObservationFailed from error
        finally:
            if process.poll() is None:
                process.kill()
    return bytes(data)


def inventory(project):
    output = docker(["ps", "--all", "--no-trunc", "--filter",
                     f"label=com.docker.compose.project={project}", "--format", FORMAT], 65536)
    services = dict.fromkeys(SERVICES, "absent")
    containers = {}
    for line in output.decode("utf-8").splitlines():
        identifier, source, service, oneoff, state = line.split("\t")
        if source != project or service not in services or oneoff.lower() == "true":
            continue
        if (oneoff.lower() != "false" or service in containers
                or not re.fullmatch(r"[a-f0-9]{64}", identifier) or state not in STATES):
            raise ObservationFailed
        containers[service] = identifier
        services[service] = STATES[state]
    return services, containers


def wire_time(ms):
    return (EPOCH + timedelta(milliseconds=ms)).isoformat(timespec="milliseconds").replace("+00:00", "Z")


def diagnostic(service, line, since, until):
    if len(line) > 160:
        return None
    stamp, _, message = line.partition(b" ")
    event = DIAGNOSTICS[service].get(message)
    if event is None or STAMP.fullmatch(stamp) is None:
        return None
    try:
        ms = (datetime.fromisoformat(stamp.decode("ascii")) - EPOCH) // timedelta(milliseconds=1)
    except ValueError:
        return None
    if not since <= ms < until:
        return None
    severity, code = event
    return {"observed_at_unix_ms": ms, "service": service, "severity": severity, "code": code}


def new_records(containers, since, until):
    records = []
    for service in DIAGNOSTICS.keys() & containers.keys():
        output = docker(["logs", "--timestamps", "--since", wire_time(max(0, since - 1)),
                         "--until", wire_time(until),
                         containers[service]], 2 * 1024 * 1024, logs=True)
        lines = output.removesuffix(b"\n").split(b"\n")
        if len(lines) > MAX_LOG_LINES:
            raise ObservationFailed
        records.extend(record for line in lines if (record := diagnostic(service, line, since, until)))
    return sorted(records, key=lambda record: (record["observed_at_unix_ms"], record["service"]))


def encode(value):
    return json.dumps(value, separators=(",", ":"), ensure_ascii=True).encode("ascii")


class Window:
    def __init__(self):
        self.generation = uuid4().hex
        self.first = 0
        self.records = deque()
        self.record_bytes = 0

    def add(self, records, now):
        for record in records:
            encoded = encode(record)
            self.records.append((record["observed_at_unix_ms"], encoded))
            self.record_bytes += len(encoded) + 1
        # Reserve enough room for the fixed artifact metadata, along with separators.
        while self.records and (self.records[0][0] <= now - DAY_MS
                                or self.record_bytes > ARTIFACT_BYTES - 1024):
            _, expired = self.records.popleft()
            self.record_bytes -= len(expired) + 1
            self.first += 1

    def encode(self):
        # The beginning of any retained generation is an explicit history boundary.
        metadata = encode({"generation": self.generation, "first": self.first})
        records = b",".join(encoded for _, encoded in self.records)
        return metadata[:-1] + b',"records":[' + records + b"]}"


def publish(directory, project, now, services, window):
    metadata = encode({"version": 1, "project": project,
                       "observed_at_unix_ms": now, "services": services})
    payload = metadata[:-1] + b',"logs":' + (window.encode() if window else b"null") + b"}"
    if len(payload) > ARTIFACT_BYTES:
        raise ObservationFailed
    pending = directory / "observation.next"
    pending.unlink(missing_ok=True)
    with pending.open("xb") as file:
        file.write(payload)
        file.flush()
        os.fchmod(file.fileno(), 0o444)
    pending.replace(directory / "observation-v1.json")


def observe(directory, project):
    previous = None
    previous_containers = {}
    window = Window()
    while True:
        now = time.time_ns() // 1_000_000
        since = max(0, now - DAY_MS) if previous is None else previous
        if previous is not None and not 0 < now - previous < 30_000:
            window = Window()
            since = now
        services = None
        try:
            services, containers = inventory(project)
            # A removed or replaced source may have uncollected entries. Never bridge it.
            if any(containers.get(name) != identifier for name, identifier in previous_containers.items()
                   if name in DIAGNOSTICS):
                window = Window()
            previous_containers = containers
            window.add(new_records(containers, since, now), now)
        except (ObservationFailed, OSError, ValueError):
            publish(directory, project, now, services, None)
            window = Window()
        else:
            publish(directory, project, now, services, window)
        previous = now
        time.sleep(POLL_SECONDS)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--project", required=True)
    parser.add_argument("--directory", type=Path, required=True)
    args = parser.parse_args()
    if not PROJECT.fullmatch(args.project) or args.project in {"erp4us", "erp4us-preview"}:
        parser.error("Select a named disposable Compose project")
    directory = args.directory
    try:
        metadata = directory.lstat()
        if (directory.is_symlink() or not directory.is_dir()
                or metadata.st_uid != os.getuid() or metadata.st_mode & 0o022):
            parser.error("Use a dedicated operator-owned directory not writable by other users")
        descriptor = os.open(directory / ".observer.lock",
                             os.O_CREAT | os.O_WRONLY | os.O_NOFOLLOW, 0o600)
        with os.fdopen(descriptor, "w") as lock:
            fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
            # Treat an orderly process stop like Ctrl-C. An abrupt stop instead
            # leaves the last atomic report for Diagnostics to expire.
            signal.signal(signal.SIGTERM, stop)
            try:
                observe(directory, args.project)
            finally:
                (directory / "observation.next").unlink(missing_ok=True)
                (directory / "observation-v1.json").unlink(missing_ok=True)
    except KeyboardInterrupt:
        return
    except (OSError, ObservationFailed):
        parser.exit(1, "Observer cannot publish to the dedicated directory or it is already in use\n")


def stop(_signum, _frame):
    raise KeyboardInterrupt


if __name__ == "__main__":
    main()
