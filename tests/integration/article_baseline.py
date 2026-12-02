"""Repeat the synthetic Article workload on four disposable loopback Compose stacks."""

import argparse
from collections import Counter
from concurrent.futures import ThreadPoolExecutor, wait
from functools import partial
from http.client import HTTPConnection, HTTPException
import json
import math
import os
from pathlib import Path
import platform
import re
import subprocess
from tempfile import TemporaryDirectory
from time import monotonic, sleep
from uuid import uuid4

from identity_fixture import ORGANIZATION, TENANT


COUNT = 100
CONCURRENCIES = (1, 8)
TRIALS = (1, 2)
TIMEOUT = 7
SAMPLE_INTERVAL = 0.01
REGISTER = "/v1/articles:register"
ARTICLE_PATH = re.compile(r"/v1/articles/[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}")
COUNTS = "print(JSON.stringify({articles: db.articles.countDocuments({}), outbox: db.outbox.countDocuments({})}))"
SERVICES = ("master-data", "mongo")
CGROUP = Path("/sys/fs/cgroup")


def command(stage, *args, timeout=30, **options):
    # Docker diagnostics, rendered config and subprocess arguments are not evidence.
    try:
        return subprocess.check_output(
            args, text=True, stderr=subprocess.DEVNULL, timeout=timeout, **options,
        ).strip()
    except (OSError, subprocess.SubprocessError):
        raise RuntimeError(f"{stage} failed") from None


def exchange(port, path, *, bearer=None, data=None, expected):
    headers = {"Accept": "application/json"}
    if bearer is not None:
        headers.update({
            "Authorization": f"Bearer {bearer}", "X-Erp4us-Tenant": TENANT,
            "X-Erp4us-Organization": ORGANIZATION,
        })
    if data is not None:
        headers["Content-Type"] = "application/json"
    connection = HTTPConnection("127.0.0.1", port, timeout=TIMEOUT)
    started = monotonic()
    try:
        connection.request("GET" if data is None else "POST", path, data, headers)
        with connection.getresponse() as response:
            while response.read(8192):
                pass
            elapsed_ms = (monotonic() - started) * 1000
            if response.length:
                return "incomplete_response", None, None
            if response.status != expected:
                return f"http_{response.status}", None, None
            return None, elapsed_ms, response.getheader("Location")
    except TimeoutError:
        return "timeout", None, None
    except (OSError, HTTPException):
        return "transport_error", None, None
    finally:
        connection.close()


def article_payload(prefix, index):
    return json.dumps({"sku": f"{prefix}-{index:03d}", "name": "Synthetic baseline Article"}).encode()


def cgroup_for(container, pid):
    for line in Path(f"/proc/{int(pid)}/cgroup").read_text().splitlines():
        if line.startswith("0::") and container in line:
            return CGROUP / line.removeprefix("0::/")
    raise RuntimeError("Cannot locate the local container's cgroup v2 counters")


def cpu_usec(group):
    return int(dict(line.split() for line in (group / "cpu.stat").read_text().splitlines())["usage_usec"])


def run_phase(operation, workload, concurrency, groups):
    cpu_start = {service: cpu_usec(group) for service, group in groups.items()}
    peak = {service: int((group / "memory.current").read_text()) for service, group in groups.items()}
    with ThreadPoolExecutor(max_workers=concurrency) as pool:
        pending = [pool.submit(call) for call in workload]
        while True:
            _, unfinished = wait(pending, timeout=SAMPLE_INTERVAL)
            for service, group in groups.items():
                peak[service] = max(peak[service], int((group / "memory.current").read_text()))
            if not unfinished:
                break
    resources = {
        service: {"cpu_usec": cpu_usec(group) - cpu_start[service],
                  "sampled_peak_bytes": peak[service]}
        for service, group in groups.items()
    }

    results = [future.result() for future in pending]
    failures = Counter(error for error, _, _ in results if error is not None)
    latencies = sorted(elapsed for error, elapsed, _ in results if error is None)
    return {
        "operation": operation, "attempted": len(results), "succeeded": len(latencies),
        "failed": sum(failures.values()), "failure_kinds": dict(sorted(failures.items())),
        "p50_ms": percentile(latencies, 0.50), "p95_ms": percentile(latencies, 0.95),
        "resources": resources,
    }


def percentile(sorted_samples, fraction):
    if not sorted_samples:
        return None
    return round(sorted_samples[math.ceil(fraction * len(sorted_samples)) - 1], 3)


def measure(project, trial, concurrency, writer, reader):
    project("Start disposable Compose stack", "up", "--no-build", "--pull", "never",
            "--wait", "--wait-timeout", "90", timeout=120)
    address = project("Read loopback port", "port", "master-data", "8080")
    match = re.fullmatch(r"127\.0\.0\.1:(\d+)", address)
    if not match:
        raise RuntimeError("Compose did not publish exactly one IPv4 loopback endpoint")
    port = int(match[1])
    deadline = monotonic() + 60
    while exchange(port, "/health/ready", expected=204)[0] is not None:
        if monotonic() >= deadline:
            raise RuntimeError("Master Data did not become ready")
        sleep(0.25)

    groups = {}
    images = {}
    for service in SERVICES:
        container = project("Identify container", "ps", "-q", service)
        container_id, pid, image_id, image_reference = command(
            "Identify running container", "docker", "inspect", "-f",
            "{{.Id}} {{.State.Pid}} {{.Image}} {{.Config.Image}}", container,
        ).split()
        groups[service] = cgroup_for(container_id, pid)
        images[service] = {"id": image_id}
        if service == "mongo":
            images[service]["reference"] = image_reference

    def counts():
        return json.loads(project(
            "Count Articles and outbox entries", "exec", "-T", "mongo", "sh", "-ec",
            'exec mongosh --quiet --norc --username "$MONGO_INITDB_ROOT_USERNAME" '
            '--password "$MONGO_INITDB_ROOT_PASSWORD" --authenticationDatabase admin '
            '"mongodb://mongo:27017/master_data?replicaSet=erp4us" --eval "$1"',
            "article-baseline-counts", COUNTS,
        ))

    initial = counts()
    if initial != {"articles": 0, "outbox": 0}:
        raise RuntimeError("Expected an empty disposable Article dataset")
    paths = []
    for index in range(COUNT):
        error, _, location = exchange(
            port, REGISTER, data=article_payload("SEED", index), bearer=writer, expected=201,
        )
        if error or not ARTICLE_PATH.fullmatch(location or ""):
            raise RuntimeError("Could not seed the disposable Article dataset")
        paths.append(location)
    if len(set(paths)) != COUNT:
        raise RuntimeError("Seed registrations did not return distinct Article locations")

    reads = [partial(exchange, port, path, bearer=reader, expected=200) for path in paths]
    registrations = [
        partial(exchange, port, REGISTER, data=article_payload("NEW", index), bearer=writer, expected=201)
        for index in range(COUNT)
    ]
    phases = [
        run_phase("read", reads, concurrency, groups),
        run_phase("register", registrations, concurrency, groups),
    ]
    lifetime_peak = {name: int((group / "memory.peak").read_text()) for name, group in groups.items()}

    # This intentionally denied operation is outside the timed sample. Its
    # client diagnostic joins by a synthetic ID; it does not collect server logs.
    probe_id = uuid4().hex
    denial, _, _ = exchange(
        port, REGISTER, data=article_payload("DENIED", 0), bearer=reader, expected=403,
    )
    return {
        "trial": trial, "concurrency": concurrency, "images": images,
        "initial_counts": initial, "final_counts": counts(), "phases": phases,
        "container_lifetime_peak_bytes_before_probe": lifetime_peak,
        "denial_probe": {"request": {"correlation_id": probe_id, "expected_status": 403},
                         "diagnostic": {"correlation_id": probe_id, "result": denial or "http_403"}},
    }


def host_envelope():
    cpu_info = Path("/proc/cpuinfo").read_text().splitlines()
    memory = Path("/proc/meminfo").read_text().splitlines()
    return {
        "kernel": platform.release(), "architecture": platform.machine(),
        "cpu_model": next((line.split(":", 1)[1].strip() for line in cpu_info
                           if line.startswith("model name")), None),
        "logical_cpus_available": len(os.sched_getaffinity(0)),
        "host_memory_kib": int(next(line.split()[1] for line in memory if line.startswith("MemTotal:"))),
        "runner_image": os.getenv("ImageVersion"),
    }


def baseline(prebuilt_image, manifest_digest):
    host = os.getenv("DOCKER_HOST")
    if not host or os.getenv("DOCKER_CONTEXT"):
        host = command("Identify Docker endpoint", "docker", "context", "inspect",
                       "--format", '{{ (index .Endpoints "docker").Host }}')
    if not host.startswith("unix://") or not (CGROUP / "cgroup.controllers").is_file():
        raise RuntimeError("Use a local Linux Docker Engine with readable cgroup v2 counters")
    engine = command("Connect to local Docker Engine", "docker", "version", "-f", "{{.Server.Version}}")
    if int(engine.split(".", 1)[0]) < 28:
        raise RuntimeError("Use Docker Engine 28 or later for loopback port isolation")
    compose_version = command("Read Compose version", "docker", "compose", "version", "--short")
    revision = command("Identify source commit", "git", "rev-parse", "HEAD")
    project_name = f"article-baseline-{uuid4().hex}"
    report = {
        "manifest_version": 1, "source_commit": revision, "docker_engine": engine,
        "compose_version": compose_version, "host": host_envelope(),
        "master_data_oci_manifest_digest": manifest_digest,
        "workload": {
            "compose": "compose.yaml", "api_major": 1, "transport": "IPv4 loopback HTTP/1.1",
            "tenants": 1, "organizations": 1, "seed_articles_per_stack": COUNT,
            "operations_per_phase": COUNT, "concurrencies": CONCURRENCIES, "trials": len(TRIALS),
            "socket_timeout_seconds": TIMEOUT, "sample_interval_seconds": SAMPLE_INTERVAL,
            "retries": 0, "connection_reuse": False, "percentile_method": "nearest_rank_successes",
        },
        "samples": [],
    }
    with TemporaryDirectory(prefix="erp4us-article-baseline-") as directory:
        archive = Path(directory) / "source.tar"
        command("Archive committed benchmark sources", "git", "archive", "-o", str(archive), revision)
        command("Extract committed benchmark sources", "tar", "-xf", str(archive), "-C", directory)
        archive.unlink()
        env = {key: value for key, value in os.environ.items()
               if not key.startswith(("COMPOSE_", "ERP4US_", "DEV_"))}
        image = prebuilt_image or f"{project_name}-master-data"
        env.update(ERP4US_PORT="0", ERP4US_MASTER_DATA_IMAGE=image)
        run = partial(command, cwd=directory, env=env)
        run("Create disposable Compose fixture", "sh", "scripts/init-dev.sh")
        run("Create disposable identity fixture", "python3", "tests/integration/identity_fixture.py")

        def bearer(subject):
            return run(
                "Issue a disposable identity token", "python3", "-c",
                "import sys; sys.path.insert(0, 'tests/integration'); "
                "from identity_fixture import token; print(token(subject=sys.argv[1]))",
                subject,
            )

        def project(stage, *args, **options):
            return run(stage, "docker", "compose", "-f", "compose.yaml", "-p", project_name, *args, **options)

        project("Pull pinned MongoDB image", "pull", "mongo", "mongo-init", timeout=300)
        try:
            if not prebuilt_image:
                project("Build Master Data image", "build", "master-data", timeout=1200)
            master_id = command("Identify Master Data image", "docker", "image", "inspect", "-f", "{{.Id}}", image)
            if prebuilt_image and command(
                "Read image source revision", "docker", "image", "inspect", "-f",
                '{{index .Config.Labels "org.opencontainers.image.revision"}}', image,
            ) != revision:
                raise RuntimeError("Prebuilt image revision does not match the benchmark checkout")
            for trial in TRIALS:
                for concurrency in CONCURRENCIES:
                    try:
                        report["samples"].append(measure(
                            project, trial, concurrency, bearer("synthetic-writer"), bearer("synthetic-reader"),
                        ))
                    finally:
                        project("Remove disposable stack and its volumes", "down", "-v", timeout=90)
        finally:
            if not prebuilt_image:
                subprocess.run(["docker", "image", "rm", image], stdout=subprocess.DEVNULL,
                               stderr=subprocess.DEVNULL, timeout=30, check=False)

    first_images = report["samples"][0]["images"]
    report["same_images"] = first_images["master-data"]["id"] == master_id and all(
        sample["images"] == first_images for sample in report["samples"]
    )
    report["counts_and_failures_match"] = all(
        repeat_signature(first) == repeat_signature(second)
        for first, second in zip(report["samples"][:2], report["samples"][2:], strict=True)
    )
    report["passed"] = report["same_images"] and report["counts_and_failures_match"] and all(
        sample["final_counts"] == {"articles": 2 * COUNT, "outbox": 2 * COUNT}
        and sample["denial_probe"]["diagnostic"]["result"] == "http_403"
        and all(phase["attempted"] == phase["succeeded"] == COUNT for phase in sample["phases"])
        for sample in report["samples"]
    )
    return report


def repeat_signature(sample):
    return sample["initial_counts"], sample["final_counts"], [
        (phase["attempted"], phase["succeeded"], phase["failure_kinds"]) for phase in sample["phases"]
    ]


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--prebuilt-image", help="Local Master Data image labelled with this checkout's commit")
    parser.add_argument("--manifest-digest-file", type=Path, help="OCI manifest digest from the hosted image build")
    args = parser.parse_args()
    try:
        digest = None
        if args.manifest_digest_file:
            digest = args.manifest_digest_file.read_text().strip()
            if not args.prebuilt_image or not re.fullmatch(r"sha256:[0-9a-f]{64}", digest):
                raise RuntimeError("Manifest evidence requires a prebuilt image and a SHA-256 digest")
        report = baseline(args.prebuilt_image, digest)
    except RuntimeError as error:
        parser.exit(1, f"Article baseline: {error}\n")
    except (OSError, ValueError, KeyError, subprocess.SubprocessError):
        parser.exit(1, "Article baseline: could not read local runtime metadata or counters\n")
    print(json.dumps(report, indent=2))
    return 0 if report["passed"] else 1


if __name__ == "__main__":
    raise SystemExit(main())
