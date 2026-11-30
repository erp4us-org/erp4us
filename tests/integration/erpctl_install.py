"""Rehearse the signed erpctl installation of a synthetic development stack."""

import argparse
import hashlib
import json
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


def registry_ready(address):
    deadline = time.monotonic() + 10
    while True:
        try:
            with urllib.request.urlopen(f"http://{address}/v2/", timeout=1) as response:
                if response.status == 200:
                    return
        except (urllib.error.URLError, TimeoutError) as error:
            if time.monotonic() >= deadline:
                raise RuntimeError("The disposable registry did not become ready") from error
        time.sleep(0.1)


def rehearse(cli, master_data):
    with TemporaryDirectory(prefix="erpctl-install-proof-") as directory:
        work = Path(directory)
        root = work / "deployment"
        result = json.loads(command(cli, "--root", root, "init", "--profile", "development", "--output", "json"))
        project = "erp4us-" + result["deployment_id"].replace("-", "")
        bearer = identity_fixture(root)
        registry = docker("run", "--detach", "--rm", "-p", "127.0.0.1::5000", REGISTRY)
        staged_image = None
        try:
            address = docker("port", registry, "5000/tcp")
            registry_ready(address)
            repository = f"{address}/erp4us-install-proof-master-data"
            staged_image = repository + ":proof"
            docker("image", "tag", master_data, staged_image)
            docker("image", "push", staged_image)
            request = urllib.request.Request(
                f"http://{address}/v2/erp4us-install-proof-master-data/manifests/proof",
                method="HEAD",
                headers={"Accept": ", ".join((
                    "application/vnd.oci.image.manifest.v1+json",
                    "application/vnd.oci.image.index.v1+json",
                    "application/vnd.docker.distribution.manifest.v2+json",
                    "application/vnd.docker.distribution.manifest.list.v2+json",
                ))},
            )
            with urllib.request.urlopen(request, timeout=5) as response:
                digest = response.headers["Docker-Content-Digest"]
            docker("image", "rm", staged_image)
            staged_image = None

            manifest = json.loads(FIXTURE.read_text())
            manifest["images"][0].update(repository=repository, digest=digest)
            manifest["images"].append({
                "service": "mongo", "service_version": "8.0.38",
                "repository": "docker.io/library/mongo", "digest": MONGO_DIGEST,
            })
            contents = json.dumps(manifest).encode()
            (work / "release.json").write_bytes(contents)
            (work / "message").write_bytes(
                b"erp4us-release-manifest-v1\0" + hashlib.sha256(contents).digest()
            )
            command("openssl", "genpkey", "-algorithm", "Ed25519", "-out", work / "key.pem")
            subprocess.run(
                ["openssl", "pkey", "-in", work / "key.pem", "-pubout", "-outform", "DER", "-out", work / "public.der"],
                check=True,
            )
            command(
                "openssl", "pkeyutl", "-sign", "-rawin", "-inkey", work / "key.pem",
                "-in", work / "message", "-out", work / "release.sig",
            )
            port = available_port()
            install = (
                cli, "--root", root, "install", "--output", "json",
                "--manifest", work / "release.json", "--signature", work / "release.sig",
                "--public-key", (work / "public.der").read_bytes()[-32:].hex(), "--port", port,
            )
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
            assert json.loads(command(*run, "stop"))["action"] == "stopped"
            assert json.loads(command(*run, "status"))["install"]["ready"] is False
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
        finally:
            try:
                if (root / "erpctl.env").is_file() and (root / "erpctl.compose.yaml").is_file():
                    docker(
                        "compose", "--project-directory", root, "--project-name", project,
                        "--env-file", root / "erpctl.env", "--file", root / "erpctl.compose.yaml",
                        "down", "--volumes",
                    )
                if staged_image:
                    docker("image", "rm", staged_image)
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
