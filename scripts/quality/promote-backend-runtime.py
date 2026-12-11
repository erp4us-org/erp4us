"""Verify, rescan or promote reviewed backend OCI archives without rebuilding."""

import argparse
import hashlib
import json
import os
import re
import shutil
import subprocess
import tarfile
from datetime import datetime, timezone
from pathlib import Path
from zipfile import BadZipFile

import runtime_promotion as promotion
from image_evidence import read_blob, read_index, select_image
from runtime_candidate import checksum, read_json, require_main, verify_role, verify_scan, write_json
from runtime_inputs import same_build_inputs


REGISTRY = promotion.REGISTRY_ROLE
MEMBERS = {
    "backend": promotion.BACKEND_MEMBERS,
    REGISTRY: {*promotion.backend.EVIDENCE_FILES, promotion.backend.RECEIPT},
}
REUSE = "reuse_backend"
DESTINATIONS = {
    role: f"ghcr.io/erp4us-org/erp4us-runtime-{role}"
    for role in (*promotion.BACKEND_ROLES, REGISTRY)
}
OCI_MANIFEST = "application/vnd.oci.image.manifest.v1+json"


def digest_file(path):
    return "sha256:" + checksum(path)


def digest_bytes(data):
    return "sha256:" + hashlib.sha256(data).hexdigest()


def now():
    return datetime.now(timezone.utc)


def workflow_run():
    return {key: os.environ[f"GITHUB_{key.upper()}"] for key in
            ("repository", "workflow_ref", "sha", "run_id", "run_attempt")}


def read_review(path):
    review = json.loads(path.read_bytes(), object_pairs_hook=promotion.unique_object)
    required = {"schema_version", "backend", "destinations_digest"}
    allowed = required | {REGISTRY, REUSE}
    if not required <= review.keys() <= allowed:
        raise ValueError("Unexpected or missing fields in backend promotion review")
    promotion.require_fields(review, {"schema_version": 2 if REUSE in review else 1}, "Review")
    for kind in { *MEMBERS, REUSE } & review.keys():
        promotion.validate_identity(review[kind])
    if REUSE in review and (
        review[REUSE]["event"] != "push" or review["backend"]["event"] != "push"
        or review[REUSE]["commit"] == review["backend"]["commit"]
    ):
        raise ValueError("Incremental selection requires distinct canonical main push revisions")
    return review


def inputs_match(review):
    return REUSE in review and same_build_inputs(review[REUSE]["commit"], review["backend"]["commit"])


def fetch(review, inputs):
    """Fetch exact original ZIP bytes and fresh Actions metadata, by ID."""
    inputs.mkdir()
    for key in (*MEMBERS, *((REUSE,) if inputs_match(review) else ())):
        if key not in review:
            continue
        identity = review[key]
        kind = "backend" if key == REUSE else key
        target_dir = inputs / REUSE if key == REUSE else inputs
        target_dir.mkdir(exist_ok=True)
        api = f"repos/{promotion.PRODUCERS[kind][0]}/actions"
        attempt = f"{api}/runs/{identity['run_id']}/attempts/{identity['run_attempt']}"
        artifact = f"{api}/artifacts/{identity['artifact_id']}"
        for suffix, endpoint in (("-run.json", attempt), ("-artifact.json", artifact),
                                 (".zip", artifact + "/zip")):
            with (target_dir / f"{kind}{suffix}").open("xb") as target:
                subprocess.run(["gh", "api", endpoint], stdout=target, check=True)
        pages = subprocess.check_output(["gh", "api", "--paginate", attempt + "/jobs"])
        jobs = subprocess.check_output(["jq", "-es", "[.[].jobs[]]"], input=pages)
        (target_dir / f"{kind}-jobs.json").write_bytes(jobs)


def runnable_layout(archive_path, destination, manifest_digest, config_digest):
    """Create a single-manifest OCI layout using only the verified blob bytes."""
    destination.mkdir(parents=True)
    blobs = destination / "blobs/sha256"
    blobs.mkdir(parents=True)
    with tarfile.open(archive_path, "r") as archive:
        manifests, _ = read_index(archive)
        image = select_image(manifests, "amd64")
        promotion.require_fields(image, {"digest": manifest_digest, "mediaType": OCI_MANIFEST}, "OCI image")
        manifest = read_blob(archive, image)
        promotion.require_fields(manifest["config"], {"digest": config_digest}, "OCI config")
        for descriptor in (image, manifest["config"], *manifest["layers"]):
            digest = descriptor["digest"]
            if not re.fullmatch(promotion.DIGEST, digest):
                raise ValueError("Invalid OCI blob digest")
            name = digest.removeprefix("sha256:")
            member = archive.getmember(f"blobs/sha256/{name}")
            if not member.isfile() or member.size != descriptor["size"]:
                raise ValueError(f"Unexpected size or type for OCI blob {digest}")
            target = blobs / name
            if not target.exists():
                with archive.extractfile(member) as source, target.open("xb") as output:
                    shutil.copyfileobj(source, output)
                if digest_file(target) != digest:
                    raise ValueError(f"OCI blob does not match {digest}")
    write_json(destination / "oci-layout", {"imageLayoutVersion": "1.0.0"})
    write_json(destination / "index.json", {"schemaVersion": 2, "manifests": [image]})


def image_records(key, identity, inputs, work):
    kind = "backend" if key == REUSE else key
    source, artifact = promotion.verify_metadata(kind, identity, inputs, now())
    root = work / key
    promotion.unpack(inputs / f"{kind}.zip", artifact["digest"], MEMBERS[kind], root)
    if kind == "backend":
        images = promotion.verify_backend(root, source, artifact)
    else:
        require_main(source)
        images = [promotion.backend_image(root, Path("."), verify_role(root, REGISTRY, source))]
    tag = f"dev-{source['commit']}-run-{source['run_id']}-{source['run_attempt']}"
    records = {}
    for image in images:
        role = image["role"]
        destination = DESTINATIONS[role]
        records[role] = image | {
            "artifact": key, "optional": role == REGISTRY, "destination_repository": destination,
            "expected_reference": f"{destination}@{image['manifest_digest']}", "candidate_tag": tag,
        }
    return artifact, records


def runtime_config(archive_path):
    with tarfile.open(archive_path, "r") as archive:
        manifests, _ = read_index(archive)
        manifest = read_blob(archive, select_image(manifests, "amd64"))
        config = read_blob(archive, manifest["config"])
    # Keep rootfs diff IDs and every runtime field. Only attribution and
    # non-runtime build timestamps/history can differ from the tested image.
    config.pop("created", None)
    config.pop("history", None)
    config["config"]["Labels"].pop("org.opencontainers.image.revision")
    return config


def prepare(review, destination_path, inputs, work):
    destinations = promotion.reviewed_destinations(destination_path, review["destinations_digest"], set(DESTINATIONS))
    if destinations != DESTINATIONS:
        raise ValueError("Destination is outside the canonical backend GHCR role mapping")
    artifacts = {}
    records = {}
    for kind in MEMBERS.keys() & review.keys():
        artifacts[kind], images = image_records(kind, review[kind], inputs, work)
        records.update(images)
    selection = {}
    if REUSE in review:
        matches = inputs_match(review)
        previous = {}
        if matches:
            artifacts[REUSE], previous = image_records(REUSE, review[REUSE], inputs / REUSE, work)
        for role in promotion.BACKEND_ROLES:
            tested = records[role]
            old = previous.get(role)
            equivalent = old is not None and runtime_config(work / REUSE / old["archive"]) == runtime_config(
                work / "backend" / tested["archive"])
            if equivalent:
                records[role] = old
            selection[role] = {
                "selected_attempt_manifest_digest": tested["manifest_digest"],
                "decision": ("reuse" if equivalent else "runtime-differs" if matches else "inputs-differ"),
            }
    ordered = [records[role] for role in (*promotion.BACKEND_ROLES, REGISTRY) if role in records]
    for image in ordered:
        runnable_layout(work / image["artifact"] / image["archive"], work / "oci" / image["role"],
                        image["manifest_digest"], image["config_digest"])
    handoff = {
        "schema_version": review["schema_version"], "disposition": "backend-preflight-only",
        "artifacts": artifacts, "images": ordered, "destinations_digest": review["destinations_digest"],
        "excluded_roles": {} if REGISTRY in artifacts else {REGISTRY: "No separately reviewed candidate supplied"},
    }
    if selection:
        handoff["candidate_selection"] = {
            "source": artifacts["backend"]["source"], "requested_previous": review[REUSE], "roles": selection,
        }
    write_json(work / "handoff.json", handoff)
    return handoff


def scan(work, handoff, scanner, evidence):
    evidence.mkdir()
    shutil.copyfile(work / "handoff.json", evidence / "handoff.json")
    reports = {}
    trivy_version = subprocess.check_output([scanner, "--version"], text=True).splitlines()[0]
    for image in handoff["images"]:
        role = image["role"]
        root = work / image["artifact"]
        retained = evidence / "producer-evidence" / role
        retained.mkdir(parents=True)
        for path in image["sha256"].keys() - {image["archive"]}:
            shutil.copyfile(root / path, retained / Path(path).name)
        layout = work / "oci" / role
        config_digest = image["config_digest"]
        config = read_json(layout / "blobs/sha256" / config_digest.removeprefix("sha256:"))
        path = evidence / f"{role}.trivy.json"
        subprocess.run(["sh", Path(__file__).with_name("scan-runtime-image.sh"), "--oci-layout",
                        scanner, layout, path], check=True)
        verify_scan(read_json(path), str(layout), {config_digest}, config["rootfs"]["diff_ids"])
        reports[path.name] = digest_file(path)
    write_json(evidence / "qualification.json", {
        "schema_version": 1, "handoff_digest": digest_file(work / "handoff.json"),
        "scanner": trivy_version, "completed_at": now().isoformat(), "reports": reports,
        "workflow_run": workflow_run(),
    })


def skopeo(*args):
    return subprocess.run(["skopeo", *args], stdout=subprocess.PIPE, stderr=subprocess.PIPE, check=False)


def require_skopeo(result, context):
    if result.returncode:
        raise ValueError(f"Skopeo failed to {context} (exit {result.returncode})")
    return result.stdout


def tag_present(image):
    tag = f"{image['destination_repository']}:{image['candidate_tag']}"
    result = skopeo("inspect", "--raw", f"docker://{tag}")
    if result.returncode:
        # An auth, transport or unrecognized registry error is not proof of absence.
        if re.search(rb": (manifest unknown|name unknown)(?:[: .]|\\?\")", result.stderr.lower()):
            return False
        require_skopeo(result, f"check candidate tag {tag}")
    if digest_bytes(result.stdout) != image["manifest_digest"]:
        raise ValueError(f"Candidate tag collision: {tag}")
    return True


def readback(image):
    reference = image["expected_reference"]
    remote = f"docker://{reference}"
    manifest = require_skopeo(skopeo("inspect", "--raw", remote), f"read manifest {reference}")
    config = require_skopeo(skopeo("inspect", "--raw", "--config", remote), f"read config {reference}")
    if (digest_bytes(manifest) != image["manifest_digest"]
            or json.loads(manifest)["config"]["digest"] != image["config_digest"]
            or digest_bytes(config) != image["config_digest"]):
        raise ValueError(f"Registry readback mismatch for {reference}")
    return {"reference": reference, "manifest_digest": digest_bytes(manifest), "config_digest": digest_bytes(config)}


def require_unexpired(handoff):
    if any(now() >= promotion.timestamp(artifact["expires_at"]) for artifact in handoff["artifacts"].values()):
        raise ValueError("Reviewed artifact expired during promotion")


def publish(work, handoff, approved_digest, evidence, qualification_digest, output):
    if digest_file(work / "handoff.json") != approved_digest:
        raise ValueError("Preflight differs from the explicitly approved handoff digest")
    qualification_path = evidence / "qualification.json"
    if digest_file(qualification_path) != qualification_digest:
        raise ValueError("Qualification differs from the read-only verification job")
    qualification = read_json(qualification_path)
    promotion.require_fields(qualification, {
        "schema_version": 1, "handoff_digest": approved_digest, "workflow_run": workflow_run(),
    }, "Qualification")
    reports = qualification["reports"]
    if (set(reports) != {f"{image['role']}.trivy.json" for image in handoff["images"]}
            or any(digest_file(evidence / name) != digest for name, digest in reports.items())):
        raise ValueError("Fresh scan reports are incomplete or differ from qualification evidence")
    require_unexpired(handoff)
    # Check every tag before writing any package. The workflow serializes publishers.
    present = {image["role"]: tag_present(image) for image in handoff["images"]}
    verified = []
    for image in handoff["images"]:
        require_unexpired(handoff)
        role = image["role"]
        if not present[role]:
            target = f"{image['destination_repository']}:{image['candidate_tag']}"
            require_skopeo(skopeo("copy", "--preserve-digests", f"oci:{work / 'oci' / role}", f"docker://{target}"),
                           f"copy {role} to {target}")
        observed = readback(image)
        if not tag_present(image):
            raise ValueError(f"Candidate tag disappeared for {role}")
        verified.append(image | {"registry_readback": observed})
    require_unexpired(handoff)
    write_json(output, handoff | {
        "disposition": "development-backend-ghcr-readback",
        "images": verified, "handoff_digest": approved_digest, "qualification_digest": qualification_digest,
        "qualification": qualification, "readback_completed_at": now().isoformat(),
        "promotion": workflow_run(),
    })


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="command", required=True)
    prepare_cli = commands.add_parser("prepare")
    prepare_cli.add_argument("--review", type=Path, required=True)
    prepare_cli.add_argument("--destinations", type=Path, required=True)
    prepare_cli.add_argument("--inputs", type=Path, required=True)
    prepare_cli.add_argument("--fetch", action="store_true")
    prepare_cli.add_argument("work", type=Path)
    scan_cli = commands.add_parser("scan")
    scan_cli.add_argument("work", type=Path)
    scan_cli.add_argument("scanner", type=Path)
    scan_cli.add_argument("evidence", type=Path)
    publish_cli = commands.add_parser("publish")
    publish_cli.add_argument("work", type=Path)
    publish_cli.add_argument("evidence", type=Path)
    publish_cli.add_argument("output", type=Path)
    args = parser.parse_args()
    try:
        if args.command == "prepare":
            review = read_review(args.review)
            if args.fetch:
                fetch(review, args.inputs)
            args.work.mkdir()
            prepare(review, args.destinations, args.inputs, args.work)
        elif args.command == "scan":
            scan(args.work, read_json(args.work / "handoff.json"), args.scanner, args.evidence)
        else:
            if (os.environ["GITHUB_REPOSITORY"] != promotion.PRODUCERS["backend"][0]
                    or os.environ["GITHUB_REF"] != "refs/heads/main"
                    or os.environ["GITHUB_EVENT_NAME"] != "workflow_dispatch"):
                raise ValueError("Publication requires a canonical main workflow dispatch")
            publish(args.work, read_json(args.work / "handoff.json"), os.environ["APPROVED_HANDOFF"],
                    args.evidence, os.environ["QUALIFICATION_DIGEST"], args.output)
    except (OSError, ValueError, KeyError, TypeError, tarfile.TarError, BadZipFile,
            subprocess.CalledProcessError) as error:
        parser.exit(1, f"Backend runtime {args.command}: {error}\n")


if __name__ == "__main__":
    main()
