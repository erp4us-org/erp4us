"""Verify reviewed backend and UI runtime candidates offline and write a handoff."""

import argparse
import hashlib
import json
import re
import shutil
import stat
import tarfile
from datetime import datetime, timezone
from pathlib import Path
from tempfile import TemporaryDirectory
from zipfile import BadZipFile, ZipFile

import runtime_candidate as backend


BACKEND_ROLES = ("article-delivery", "diagnostics", "inventory", "manufacturing",
                 "master-data", "procurement", "sales")
UI_ROLE = "workspace-ui"
REGISTRY_ROLE = "registry"
ROLES = {*BACKEND_ROLES, UI_ROLE}
BACKEND_WORKFLOW = ("erp4us-org/erp4us", ".github/workflows/ci.yml")
PRODUCERS = {
    "backend": (*BACKEND_WORKFLOW, ("compose", "quality-gate", "backend-runtime-candidate")),
    REGISTRY_ROLE: (*BACKEND_WORKFLOW, ("quality-gate", "registry-image")),
    "ui": ("erp4us-org/erp4us-ui", ".github/workflows/backend-compatibility.yml",
           ("runtime-image", "runtime-verification", "manufacturing-sales-procurement (static-runtime)",
            "real-oidc (static-runtime)", "backend-compatibility-gate", "main-runtime-candidate")),
}
UI_IDENTITIES = {"image-digest.txt", "image-config-digest.txt", "source-commit.txt"}
UI_MEMBERS = (
    {f"runtime/{name}" for name in UI_IDENTITIES | {
        "ui.oci.tar", "archive.sha256", "sbom.spdx.intoto.json", "provenance.intoto.json",
    }}
    | {f"scan/{name}" for name in UI_IDENTITIES | {"trivy.json"}}
    | {"workflow-run.txt"}
)
BACKEND_MEMBERS = {backend.INDEX} | {
    f"{role}/{name}" for role in BACKEND_ROLES for name in (*backend.EVIDENCE_FILES, backend.RECEIPT)
}
DIGEST = r"sha256:[a-f0-9]{64}"
DESTINATION = r"[a-z0-9]+(?:[.-][a-z0-9]+)+(?::[0-9]+)?(?:/[a-z0-9]+(?:[._-][a-z0-9]+)*)+"


def unique_object(pairs):
    result = {}
    for key, value in pairs:
        if key in result:
            raise ValueError(f"Duplicate JSON key: {key}")
        result[key] = value
    return result


def reviewed_destinations(path, expected_digest, roles=ROLES):
    raw = path.read_bytes()
    if "sha256:" + hashlib.sha256(raw).hexdigest() != expected_digest:
        raise ValueError("Destination mapping differs from the reviewed digest")
    mapping = json.loads(raw, object_pairs_hook=unique_object)
    if set(mapping) != roles:
        raise ValueError("Destination mapping must cover exactly the reviewed roles")
    if any(not re.fullmatch(DESTINATION, repository) for repository in mapping.values()):
        raise ValueError("Expected untagged, fully qualified destination repositories")
    if len(set(mapping.values())) != len(roles):
        raise ValueError("Each role must have a separate destination repository")
    return mapping


def require_fields(actual, expected, context):
    for key, value in expected.items():
        if actual[key] != value or type(actual[key]) is not type(value):
            raise ValueError(f"{context}: unexpected {key}")


def timestamp(value):
    return datetime.strptime(value, "%Y-%m-%dT%H:%M:%SZ").replace(tzinfo=timezone.utc)


def validate_identity(reviewed, kind):
    if set(reviewed) != {"run_id", "run_attempt", "artifact_id", "commit", "event", "artifact_digest"}:
        raise ValueError("Unexpected or missing fields in reviewed artifact identity")
    run_id, attempt, artifact_id = (reviewed[key] for key in ("run_id", "run_attempt", "artifact_id"))
    commit, event, digest = (reviewed[key] for key in ("commit", "event", "artifact_digest"))
    if any(type(number) is not int or number < 1 for number in (run_id, attempt, artifact_id)):
        raise ValueError("Expected positive run, attempt and artifact IDs")
    allowed_events = {"push", "workflow_dispatch"} if kind == "ui" else backend.PRODUCER_EVENTS
    if (not re.fullmatch(r"[a-f0-9]{40}", commit) or not re.fullmatch(DIGEST, digest)
            or event not in allowed_events):
        raise ValueError("Invalid reviewed commit, artifact digest or event")


def verify_metadata(kind, reviewed, inputs, now):
    return verify_attempt(
        kind, reviewed, backend.read_json(inputs / f"{kind}-run.json"),
        backend.read_json(inputs / f"{kind}-jobs.json"),
        backend.read_json(inputs / f"{kind}-artifact.json"), now,
    )


def verify_attempt(kind, reviewed, run, jobs, artifact, now, *, staged_role=None):
    validate_identity(reviewed, kind)
    repository, workflow, job_names = PRODUCERS[kind]
    if staged_role is not None:
        if kind != "backend" or staged_role != backend.REUSE_ROLE:
            raise ValueError("Unexpected staged role for producer reuse")
        job_names += (f"compose-images ({staged_role})",)
    run_id, attempt, artifact_id = (reviewed[key] for key in ("run_id", "run_attempt", "artifact_id"))
    commit, event, digest = (reviewed[key] for key in ("commit", "event", "artifact_digest"))
    successful = {"status": "completed", "conclusion": "success"}
    require_fields(run, successful | {
        "id": run_id, "run_attempt": attempt, "event": event, "path": workflow,
        "head_branch": "main", "head_sha": commit,
    }, "Run attempt")
    repo_id = run["repository"]["id"]
    for key in ("repository", "head_repository"):
        require_fields(run[key], {"id": repo_id, "full_name": repository}, key)

    qualified = {}
    for name in job_names:
        matches = [job for job in jobs if job["name"] == name]
        if len(matches) != 1:
            raise ValueError(f"Expected exactly one {name} job in the reviewed attempt")
        job = matches[0]
        require_fields(job, successful | {
            "run_id": run_id, "run_attempt": attempt, "head_sha": commit,
        }, name)
        qualified[name] = job

    name = (f"ui-runtime-candidate-linux-amd64-{commit}" if kind == "ui"
            else f"{kind}-runtime-linux-amd64-{commit}-{attempt}")
    if staged_role is not None:
        name = f"backend-runtime-input-{attempt}-{staged_role}"
    require_fields(artifact, {"id": artifact_id, "name": name, "digest": digest}, "Artifact")
    require_fields(artifact["workflow_run"], {
        "id": run_id, "repository_id": repo_id, "head_repository_id": repo_id,
        "head_branch": "main", "head_sha": commit,
    }, "Artifact workflow run")
    expires, created = (timestamp(artifact[key]) for key in ("expires_at", "created_at"))
    if artifact["expired"] is not False or not created <= now < expires:
        raise ValueError("Artifact is expired or has an invalid lifetime")
    producer = qualified[job_names[-1]]
    if not timestamp(producer["started_at"]) <= created <= timestamp(producer["completed_at"]):
        raise ValueError("Artifact was not created during the reviewed producer job")

    source = {
        "repository": repository, "ref": "refs/heads/main", "event": event,
        "commit": commit, "run_id": str(run_id), "run_attempt": str(attempt),
    }
    return source, {
        "source": source, "workflow": workflow, "name": name, "id": artifact_id, "digest": digest,
        "expires_at": artifact["expires_at"], "jobs": {name: job["id"] for name, job in qualified.items()},
    }


def unpack(path, expected_digest, expected_members, output):
    """Only materialize known regular files after checking the original ZIP bytes."""
    with path.open("rb") as stream:
        if "sha256:" + hashlib.file_digest(stream, "sha256").hexdigest() != expected_digest:
            raise ValueError("Artifact ZIP digest mismatch")
        stream.seek(0)
        with ZipFile(stream) as archive:
            files = [item for item in archive.infolist() if not item.is_dir()]
            if len(files) != len(expected_members) or {item.filename for item in files} != expected_members:
                raise ValueError("Unexpected, missing or duplicate files in artifact ZIP")
            for item in files:
                if stat.S_IFMT(item.external_attr >> 16) not in (0, stat.S_IFREG):
                    raise ValueError("Artifact ZIP must contain regular files")
                target_path = output / item.filename
                target_path.parent.mkdir(parents=True, exist_ok=True)
                with archive.open(item) as source, target_path.open("xb") as target:
                    shutil.copyfileobj(source, target)


def verify_backend(root, source, artifact):
    verified = backend.verify(root, BACKEND_ROLES, source)
    artifact["candidate_index_sha256"] = backend.checksum(root / backend.INDEX)
    return [backend_image(root, Path(image["role"]), image) for image in verified["images"]]


def backend_image(root, directory, image):
    hashes = {str(directory / name): digest for name, digest in image["sha256"].items()}
    receipt = str(directory / backend.RECEIPT)
    hashes[receipt] = backend.checksum(root / receipt)
    result = {
        "role": image["role"], "platform": image["platform"],
        "manifest_digest": image["manifest_digest"], "config_digest": image["config_digest"],
        "archive": str(directory / backend.ARCHIVE), "sha256": hashes,
    }
    if "reuse" in image:
        result.update(build_source=image["source"], selection=image["selection"], reuse=image["reuse"])
    return result


def verify_ui(root, source):
    repository, run, attempt = (source[key] for key in ("repository", "run_id", "run_attempt"))
    url = f"https://github.com/{repository}/actions/runs/{run}/attempts/{attempt}"
    if (root / "workflow-run.txt").read_text().strip() != url:
        raise ValueError("UI workflow run attempt mismatch")
    runtime = root / "runtime"
    archive = runtime / "ui.oci.tar"
    archive_hash = backend.checksum(archive)
    if (runtime / "archive.sha256").read_text().split() != [archive_hash, archive.name]:
        raise ValueError("UI OCI archive checksum mismatch")
    digest, config_digest, config, index_ids, statements = backend.inspect_runtime(archive)
    settings = config["config"]
    if settings["User"] != "101:101" or settings["Entrypoint"] != ["nginx"]:
        raise ValueError("Unexpected UI runtime entrypoint or user")
    if settings["Labels"]["org.opencontainers.image.revision"] != source["commit"]:
        raise ValueError("Unexpected UI OCI revision")
    identities = {
        "image-digest.txt": digest, "image-config-digest.txt": config_digest,
        "source-commit.txt": source["commit"],
    }
    for name, value in identities.items():
        for directory in (runtime, root / "scan"):
            if (directory / name).read_text().strip() != value:
                raise ValueError(f"UI identity mismatch: {directory.name}/{name}")
    for name, statement in statements.items():
        if backend.read_json(runtime / name) != statement:
            raise ValueError(f"UI {name} differs from the OCI attestation")
    backend.verify_scan(backend.read_json(root / "scan/trivy.json"), "erp4us-ci-workspace-ui:latest",
                        index_ids | {digest, config_digest}, config["rootfs"]["diff_ids"])
    return {
        "role": UI_ROLE, "platform": "linux/amd64", "manifest_digest": digest,
        "config_digest": config_digest, "archive": "runtime/ui.oci.tar",
        "sha256": {name: archive_hash if name == "runtime/ui.oci.tar" else backend.checksum(root / name)
                   for name in UI_MEMBERS},
    }


def preflight(review, destination_path, inputs, now):
    if set(review) != {"schema_version", "backend", "ui", "destinations_digest"}:
        raise ValueError("Unexpected or missing fields in review")
    require_fields(review, {"schema_version": 1}, "Review")
    destinations = reviewed_destinations(destination_path, review["destinations_digest"])
    artifacts = {}
    image_records = []
    for kind, members in (("backend", BACKEND_MEMBERS), ("ui", UI_MEMBERS)):
        try:
            source, artifact = verify_metadata(kind, review[kind], inputs, now)
            with TemporaryDirectory(prefix="runtime-promotion-") as directory:
                root = Path(directory)
                unpack(inputs / f"{kind}.zip", artifact["digest"], members, root)
                if kind == "backend":
                    images = verify_backend(root, source, artifact)
                else:
                    images = [verify_ui(root, source)]
        except (OSError, ValueError, KeyError, TypeError, tarfile.TarError, BadZipFile) as error:
            raise ValueError(f"{kind}: {error}") from error
        artifacts[kind] = artifact
        for image in images:
            destination = destinations[image["role"]]
            image_records.append(image | {
                "artifact": kind, "destination_repository": destination,
                "expected_reference": f"{destination}@{image['manifest_digest']}",
            })

    return {
        "schema_version": 1, "disposition": "preflight-only", "artifacts": artifacts,
        "destinations_digest": review["destinations_digest"], "images": image_records,
        "excluded_roles": {"registry": "Not supplied by these producers; separate qualification required"},
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--review", type=Path, required=True)
    parser.add_argument("--destinations", type=Path, required=True)
    parser.add_argument("--inputs", type=Path, required=True)
    parser.add_argument("--output", type=Path, required=True)
    args = parser.parse_args()
    try:
        review = json.loads(args.review.read_bytes(), object_pairs_hook=unique_object)
        handoff = preflight(review, args.destinations, args.inputs, datetime.now(timezone.utc))
        # Publish a complete record without clobbering a previous review.
        with TemporaryDirectory(prefix=".handoff-", dir=args.output.parent) as directory:
            staged = Path(directory) / "handoff.json"
            backend.write_json(staged, handoff)
            args.output.hardlink_to(staged)
    except (OSError, ValueError, KeyError, TypeError) as error:
        parser.exit(1, f"Runtime promotion preflight: {error}\n")


if __name__ == "__main__":
    main()
