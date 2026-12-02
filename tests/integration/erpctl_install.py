"""Rehearse signed erpctl installation and recovery of a synthetic development stack."""

import argparse
from contextlib import contextmanager
import hashlib
import json
import os
from pathlib import Path
import shutil
import socket
import subprocess
from tempfile import TemporaryDirectory
import time
import urllib.error
import urllib.request

from identity_fixture import ORGANIZATION, TENANT


REGISTRY = "docker.io/library/registry@sha256:52b489ad8e6f40d1a676702e3ce398ec796ce38f08fbb786e1f324baa12d84b8"
MONGO_DIGEST = "sha256:479e85ced54ffb8a40dade1dcde2da2a9ae858515b9415e9cc54bfb8f0575d01"
FIXTURE = Path(__file__).resolve().parents[2] / "crates/erpctl/tests/fixtures/nightly.json"


def command(*args, cwd=None, input=None):
    return subprocess.check_output(args, cwd=cwd, input=input).decode().strip()

def docker(*args):
    return command("docker", "--host", "unix:///var/run/docker.sock", *args)


def assert_cli_error(args, code):
    result = subprocess.run(args, capture_output=True, check=False)
    assert result.returncode != 0 and not result.stdout, result
    assert json.loads(result.stderr)["code"] == code, result.stderr


def remove_deployment(root, project):
    if (root / "erpctl.env").is_file() and (root / "erpctl.compose.yaml").is_file():
        docker(
            "compose", "--project-directory", root, "--project-name", project,
            "--env-file", root / "erpctl.env", "--file", root / "erpctl.compose.yaml",
            "down", "--volumes",
        )


def available_port():
    with socket.socket() as server:
        server.bind(("127.0.0.1", 0))
        return str(server.getsockname()[1])


def identity_fixture(root):
    fixture = str(Path(__file__).with_name("identity_fixture.py").resolve())
    subprocess.run(
        ["python3", fixture],
        cwd=root,
        check=True,
    )
    return command("python3", fixture, "token", cwd=root)


@contextmanager
def restore_target(cli, target, release_args):
    local = (cli, "--root", target, "--output", "json")
    identity = json.loads(command(*local, "init", "--profile", "development"))
    project = "erp4us-" + identity["deployment_id"].replace("-", "")
    bearer = identity_fixture(target)
    port = available_port()
    try:
        command(*local, "install", *release_args, "--port", port)
        yield local, port, bearer
    finally:
        remove_deployment(target, project)


def create_backup(cli, source):
    backup = (cli, "--root", source, "--output", "json", "backup")
    assert json.loads(command(*backup, "list")) == []
    created = json.loads(command(*backup, "create"))
    bundle = Path(created["bundle"])
    assert json.loads(command(*backup, "list")) == [created["metadata"]]
    assert json.loads(command(*backup, "verify", bundle)) == created["metadata"]
    assert_cli_error((*backup, "restore", bundle), "confirmation_required")
    assert_cli_error((*backup, "restore", bundle, "--yes"), "invalid_restore_target")
    return bundle, created["metadata"]


def rehearse_restore(cli, work, release_args, bundle, metadata, location, headers, article):
    verify = (cli, "--output", "json", "backup", "verify")
    corrupted = work / "corrupted" / bundle.name
    corrupted.parent.mkdir()
    shutil.copytree(bundle, corrupted)
    with (corrupted / "master-data.archive").open("r+b") as archive:
        original = archive.read(1)
        archive.seek(0)
        archive.write(bytes([original[0] ^ 1]))
    assert_cli_error((*verify, corrupted), "backup_integrity")

    with restore_target(cli, work / "restore-target", release_args) as (local, port, bearer):
        lookup = urllib.request.Request(
            f"http://127.0.0.1:{port}{location}",
            headers={**headers, "Authorization": "Bearer " + bearer},
        )
        try:
            urllib.request.urlopen(lookup, timeout=5).close()
            raise AssertionError("restore target already contained the source Article")
        except urllib.error.HTTPError as error:
            assert error.code == 404
            error.close()
        restore = (*local, "backup", "restore", bundle, "--yes")
        assert json.loads(command(*restore)) == metadata
        with urllib.request.urlopen(lookup, timeout=5) as response:
            assert json.load(response) == article
        assert_cli_error(restore, "invalid_restore_target")
        with urllib.request.urlopen(lookup, timeout=5) as response:
            assert json.load(response) == article
        print("Verified backup, rejected tampering, restored scoped Article into an empty peer and refused overwrite")

    # A matching checksum cannot prove that the bytes are a valid MongoDB archive.
    bad_metadata = {**metadata, "archive_sha256": hashlib.sha256(
        (corrupted / "master-data.archive").read_bytes()
    ).hexdigest()}
    (corrupted / "metadata.json").write_text(json.dumps(bad_metadata))
    assert json.loads(command(*verify, corrupted)) == bad_metadata
    with restore_target(cli, work / "failed-target", release_args) as (local, _, _):
        assert_cli_error((*local, "backup", "restore", corrupted, "--yes"), "recovery_required")
        status = json.loads(command(*local, "status"))["install"]
        assert status["phase"] == "recovery_required" and status["ready"] is False
        assert_cli_error((*local, "start"), "recovery_required")
        assert_cli_error((*local, "restart"), "recovery_required")
    print("A failed restore left only its own target stopped and marked for recovery")


def registry_ready(address):
    deadline = time.monotonic() + 10
    while True:
        try:
            with urllib.request.urlopen(f"http://{address}/v2/", timeout=1) as response:
                if response.status == 200:
                    return
        except (urllib.error.URLError, TimeoutError, ConnectionResetError) as error:
            if time.monotonic() >= deadline:
                raise RuntimeError("The disposable registry did not become ready") from error
        time.sleep(0.1)


def sign_release(work, name, manifest):
    path = work / f"{name}.json"
    signature = work / f"{name}.sig"
    contents = json.dumps(manifest).encode()
    path.write_bytes(contents)
    (work / "message").write_bytes(
        b"erp4us-release-manifest-v1\0" + hashlib.sha256(contents).digest()
    )
    command(
        "openssl", "pkeyutl", "-sign", "-rawin", "-inkey", work / "key.pem",
        "-in", work / "message", "-out", signature,
    )
    return (
        "--manifest", path, "--signature", signature,
        "--public-key", (work / "public.der").read_bytes()[-32:].hex(),
    )


def publish_image(address, name, image):
    repository = f"{address}/{name}"
    tagged = repository + ":proof"
    docker("image", "tag", image, tagged)
    try:
        docker("image", "push", tagged)
        request = urllib.request.Request(
            f"http://{address}/v2/{name}/manifests/proof",
            method="HEAD",
            headers={"Accept": ", ".join((
                "application/vnd.oci.image.manifest.v1+json",
                "application/vnd.oci.image.index.v1+json",
                "application/vnd.docker.distribution.manifest.v2+json",
                "application/vnd.docker.distribution.manifest.list.v2+json",
            ))},
        )
        with urllib.request.urlopen(request, timeout=5) as response:
            return repository, response.headers["Docker-Content-Digest"]
    finally:
        docker("image", "rm", tagged)


def rehearse_upgrade(run, work, address, root, source_args, previous, candidate, lookup, article, project):
    good = sign_release(work, "next-release", candidate)
    source = ("--source-manifest", source_args[1], "--source-signature", source_args[3])
    apply = (*run, "update", "install", *source)
    previous_record = (root / "installed.release").read_bytes()
    mongo_before = docker(
        "ps", "-q", "--filter", f"label=com.docker.compose.project={project}",
        "--filter", "label=com.docker.compose.service=mongo",
    )
    assert mongo_before
    assert_cli_error((*apply, *good), "confirmation_required")
    assert json.loads(command(*apply, *good, "--dry-run"))["action"] == "would_install"
    assert not (root / "update.incomplete").exists()
    incompatible = {**candidate, "database_schemas": [{"component": "master-data", "version": "2.0.0"}]}
    assert_cli_error((*apply, *sign_release(work, "schema-change", incompatible), "--dry-run"),
                     "incompatible_release")

    wrong_repo, wrong_digest = publish_image(address, "not-master-data", REGISTRY)
    bad = {**candidate, "images": [
        {**candidate["images"][0], "repository": wrong_repo, "digest": wrong_digest},
        *candidate["images"][1:],
    ]}
    assert_cli_error((*apply, *sign_release(work, "broken-release", bad), "--yes"), "recovery_required")
    assert (root / "installed.release").read_bytes() == previous_record
    failed = json.loads(command(*run, "status"))["install"]
    assert failed["phase"] == "recovery_required" and failed["ready"] is False
    observation = (*run, "update", "status", "--recovery")
    assert json.loads(command(*observation)) == {
        "release_record": "source", "platform_version": previous["platform_version"],
        "last_checkpoint": "verifying",
    }
    assert_cli_error((*run, "start"), "recovery_required")
    assert_cli_error((*run, "backup", "create"), "recovery_required")
    assert json.loads(command(*run, "update", "recover", "--yes")) == {
        "action": "recovered", "platform_version": previous["platform_version"],
    }
    assert json.loads(command(*observation)) is None
    with urllib.request.urlopen(lookup, timeout=5) as response:
        assert json.load(response) == article

    assert json.loads(command(*apply, *good, "--yes")) == {
        "action": "installed", "platform_version": candidate["platform_version"],
    }
    assert json.loads(command(*apply, *good, "--yes"))["action"] == "already_installed"
    marker = root / "update.incomplete"
    assert not marker.exists()
    # Recreate the durable state at the boundary between committing the new
    # release and clearing its marker. Recovery must keep the new release.
    committed = json.loads((root / "installed.release").read_bytes())
    with os.fdopen(os.open(marker, os.O_CREAT | os.O_EXCL | os.O_WRONLY, 0o600), "w") as stream:
        json.dump({
            "source": json.loads(previous_record)["manifest_sha256"],
            "target": committed["manifest_sha256"],
            "last_checkpoint": "committing",
        }, stream)
    assert json.loads(command(*observation)) == {
        "release_record": "target", "platform_version": candidate["platform_version"],
        "last_checkpoint": "committing",
    }
    assert json.loads(command(*run, "update", "recover", "--yes")) == {
        "action": "recovered", "platform_version": candidate["platform_version"],
    }
    assert not marker.exists()
    app = docker(
        "ps", "-q", "--filter", f"label=com.docker.compose.project={project}",
        "--filter", "label=com.docker.compose.service=master-data",
    )
    image = candidate["images"][0]
    assert docker("inspect", "--format", "{{.Config.Image}}", app) == (
        f"{image['repository']}@{image['digest']}"
    )
    assert docker(
        "ps", "-q", "--filter", f"label=com.docker.compose.project={project}",
        "--filter", "label=com.docker.compose.service=mongo",
    ) == mongo_before
    with urllib.request.urlopen(lookup, timeout=5) as response:
        assert json.load(response) == article
    print("Recovered a failed signed upgrade and applied a compatible newer release without replacing MongoDB")


def rehearse(cli, master_data):
    with TemporaryDirectory(prefix="erpctl-install-proof-") as directory:
        work = Path(directory)
        root = work / "deployment"
        result = json.loads(command(cli, "--root", root, "init", "--profile", "development", "--output", "json"))
        project = "erp4us-" + result["deployment_id"].replace("-", "")
        bearer = identity_fixture(root)
        registry = docker("run", "--detach", "--rm", "-p", "127.0.0.1::5000", REGISTRY)
        source_removed = False
        try:
            address = docker("port", registry, "5000/tcp")
            registry_ready(address)
            repository, digest = publish_image(address, "erp4us-install-proof-master-data", master_data)

            manifest = json.loads(FIXTURE.read_text())
            manifest["images"][0].update(repository=repository, digest=digest)
            manifest["images"].append({
                "service": "mongo", "service_version": "8.0.38",
                "repository": "docker.io/library/mongo", "digest": MONGO_DIGEST,
            })
            command("openssl", "genpkey", "-algorithm", "Ed25519", "-out", work / "key.pem")
            subprocess.run(
                ["openssl", "pkey", "-in", work / "key.pem", "-pubout", "-outform", "DER", "-out", work / "public.der"],
                check=True,
            )
            port = available_port()
            release_args = sign_release(work, "release", manifest)
            install = (cli, "--root", root, "install", "--output", "json", *release_args, "--port", port)
            planned = json.loads(command(*install, "--dry-run"))
            assert planned["deployment"]["action"] == "would_install"
            assert not (root / "install.intent").exists()
            installed = json.loads(command(*install))
            assert installed["deployment"] == {"action": "installed", "port": int(port), "project": project}
            origin = f"http://127.0.0.1:{port}"
            with urllib.request.urlopen(origin + "/health/ready", timeout=5) as response:
                assert response.status == 204
            headers = {
                "Authorization": "Bearer " + bearer,
                "Content-Type": "application/json",
                "X-Erp4us-Tenant": TENANT,
                "X-Erp4us-Organization": ORGANIZATION,
            }
            registration = urllib.request.Request(
                origin + "/v1/articles:register",
                data=b'{"sku":"INSTALL-PROOF","name":"Synthetic install proof"}',
                headers=headers,
            )
            with urllib.request.urlopen(registration, timeout=5) as response:
                assert response.status == 201
                article = json.load(response)
                location = response.headers["Location"]
            containers = docker(
                "ps", "-aq", "--filter", f"label=com.docker.compose.project={project}"
            ).splitlines()
            assert len(containers) == 3
            assert installed["release"]["master_data"].endswith("@" + digest)
            observed = json.loads(docker("inspect", *containers))
            assert {item["Config"]["Image"] for item in observed} == {
                repository + "@" + digest, "docker.io/library/mongo@" + MONGO_DIGEST,
            }
            run = (cli, "--root", root, "--output", "json")
            snapshot = (root / "installed.release").read_bytes()
            next_repo, next_digest = publish_image(address, "erp4us-upgrade-proof-master-data", master_data)
            next_release = {
                **manifest,
                "platform_version": "0.2.0-nightly.2",
                "images": [
                    {**manifest["images"][0], "repository": next_repo, "digest": next_digest},
                    *manifest["images"][1:],
                ],
                "upgrade_paths": [{"from": manifest["platform_version"], "migration": "none"}],
            }
            download = (*run, "update", "download", *sign_release(work, "next-release", next_release))
            assert json.loads(command(*download, "--dry-run"))["action"] == "would_download"
            downloaded = json.loads(command(*download))
            assert downloaded["action"] == "downloaded"
            assert json.loads(command(*run, "update", "status")) == {
                "phase": "downloaded",
                "from": manifest["platform_version"],
                "to": next_release["platform_version"],
                "manifest_sha256": downloaded["manifest_sha256"],
            }
            assert (root / "installed.release").read_bytes() == snapshot
            assert json.loads(command(*run, "status"))["install"]["platform_version"] == manifest["platform_version"]
            after_download = json.loads(docker("inspect", *containers))
            assert [item["State"]["StartedAt"] for item in after_download] == [
                item["State"]["StartedAt"] for item in observed
            ]
            print("Prefetched signed update digests without restarting the installed stack")
            observed_ready = json.loads(command(*run, "status", "--require-ready"))
            assert observed_ready["install"]["ready"] is True
            assert json.loads(command(*run, "stop"))["action"] == "stopped"
            assert json.loads(command(*run, "status"))["install"]["ready"] is False
            assert_cli_error((*run, "status", "--require-ready"), "deployment_not_ready")
            assert json.loads(command(*run, "start"))["action"] == "started"
            assert json.loads(command(*run, "restart"))["action"] == "restarted"
            after = docker("ps", "-aq", "--filter", f"label=com.docker.compose.project={project}").splitlines()
            assert set(after) == set(containers), "running lifecycle operations must not replace containers"
            volumes = docker("volume", "ls", "--quiet", "--filter", f"label=com.docker.compose.project={project}")
            assert volumes == project + "_mongo-data"
            lookup = urllib.request.Request(origin + location, headers=headers)
            with urllib.request.urlopen(lookup, timeout=5) as response:
                assert json.load(response) == article
            print("Signed install, stop, start and restart preserved a scoped synthetic Article")
            bundle, metadata = create_backup(cli, root)
            with urllib.request.urlopen(lookup, timeout=5) as response:
                assert json.load(response) == article
            rehearse_upgrade(run, work, address, root, release_args, manifest, next_release, lookup, article, project)
            # The disposable source is no longer needed. Rehearse on separate roots and
            # volumes without requiring multiple MongoDB replica sets to run concurrently.
            remove_deployment(root, project)
            source_removed = True
            rehearse_restore(cli, work, release_args, bundle, metadata, location, headers, article)
        finally:
            try:
                if not source_removed:
                    remove_deployment(root, project)
            finally:
                docker("stop", registry)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--erpctl", type=Path, required=True)
    parser.add_argument("--master-data-image", required=True, help="already-built disposable image")
    args = parser.parse_args()
    if not shutil.which("docker"):
        parser.error("Docker with the Compose plugin is required")
    rehearse(args.erpctl.resolve(), args.master_data_image)
