"""Record, package or verify exact Linux amd64 backend OCI candidates."""

import argparse
import hashlib
import json
import os
import re
import tarfile
from pathlib import Path

from image_evidence import extract_evidence, read_blob, read_index, select_image
from service_catalog import read_catalog


SOURCE_FIELDS = {
    "repository": "GITHUB_REPOSITORY",
    "ref": "GITHUB_REF",
    "event": "GITHUB_EVENT_NAME",
    "commit": "GITHUB_SHA",
    "run_id": "GITHUB_RUN_ID",
    "run_attempt": "GITHUB_RUN_ATTEMPT",
}
ARCHIVE = "image.oci.tar"
SCAN = "trivy.json"
RECEIPT = "receipt.json"
INDEX = "candidate.json"
REUSE_ROLE = "diagnostics"
# Keep verification of historical push artifacts after the producer moves to full runs.
PRODUCER_EVENTS = {"push", "schedule", "workflow_dispatch"}
EVIDENCE_FILES = (ARCHIVE, SCAN, "source-commit.txt", "image-digest.txt",
                  "sbom.spdx.intoto.json", "provenance.intoto.json")


def source_context():
    source = {key: os.environ[var] for key, var in SOURCE_FIELDS.items()}
    if not re.fullmatch(r"[a-f0-9]{40}", source["commit"]):
        raise ValueError("Invalid source commit")
    for key in ("run_id", "run_attempt"):
        if not re.fullmatch(r"[1-9][0-9]*", source[key]):
            raise ValueError(f"Invalid {key}")
    return source


def require_main(source):
    if (source["repository"] != "erp4us-org/erp4us" or source["ref"] != "refs/heads/main"
            or source["event"] not in PRODUCER_EVENTS):
        raise ValueError("Expected canonical main CI (legacy push, schedule or dispatch)")


def check_reuse(role, build_source, selection, reuse):
    require_main(build_source)
    require_main(selection)
    if (role != REUSE_ROLE or set(build_source) != set(SOURCE_FIELDS)
            or not re.fullmatch(r"[a-f0-9]{40}", build_source["commit"])
            or any(not re.fullmatch(r"[1-9][0-9]*", build_source[key])
                   for key in ("run_id", "run_attempt"))
            or build_source["run_id"] == selection["run_id"]):
        raise ValueError("Unexpected original build source for reuse")
    if (set(reuse) != {"artifact_id", "artifact_digest", "build_inputs_digest"}
            or type(reuse["artifact_id"]) is not int or reuse["artifact_id"] < 1
            or any(not re.fullmatch(r"sha256:[a-f0-9]{64}", reuse[key])
                   for key in ("artifact_digest", "build_inputs_digest"))):
        raise ValueError("Invalid producer reuse evidence")


def read_json(path):
    return json.loads(path.read_text(encoding="utf-8"))


def write_json(path, value):
    with path.open("x", encoding="utf-8") as stream:
        stream.write(json.dumps(value, indent=2, sort_keys=True) + "\n")


def checksum(path):
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def inspect_runtime(path):
    with tarfile.open(path, "r:") as archive:
        manifests, index_ids = read_index(archive)
        image = select_image(manifests, "amd64")
        digest, statements = extract_evidence(archive, "amd64")
        if any(item != image and
               item.get("annotations", {}).get("vnd.docker.reference.type") != "attestation-manifest"
               for item in manifests):
            raise ValueError("Unexpected additional runnable image")
        manifest = read_blob(archive, image)
        config_digest = manifest["config"]["digest"]
        config = read_blob(archive, manifest["config"])

    if (config["os"], config["architecture"]) != ("linux", "amd64"):
        raise ValueError("Unexpected platform in OCI config")
    return digest, config_digest, config, index_ids, statements


def verify_scan(report, tag, image_ids, diff_ids):
    if (report["SchemaVersion"] != 2 or report["ArtifactType"] != "container_image"
            or report["ArtifactName"] != tag
            or report["Metadata"]["ImageID"] not in image_ids
            or report["Metadata"]["DiffIDs"] != diff_ids):
        raise ValueError("Scan does not describe the exact runtime image")
    results = report["Results"]
    if not any(result["Class"] == "os-pkgs" for result in results):
        raise ValueError("Scan is missing OS package results")
    if any(vuln.get("FixedVersion") for result in results
           for vuln in result.get("Vulnerabilities") or ()):
        raise ValueError("Scan failed the no-fixable-HIGH/CRITICAL policy")


def receipt(directory, role, source, prior=None):
    hashes = {name: checksum(directory / name) for name in EVIDENCE_FILES}
    if prior is not None and prior["sha256"] != hashes:
        raise ValueError("Archive or evidence checksum mismatch")

    digest, config_digest, config, index_ids, statements = inspect_runtime(directory / ARCHIVE)
    runtime = config["config"]
    if runtime["Entrypoint"] != [f"/usr/local/bin/{role}"] or runtime["User"] != "10001:10001":
        raise ValueError("Unexpected runtime role or user in OCI config")
    if (runtime["Labels"]["org.opencontainers.image.revision"] != source["commit"]
            or (directory / "source-commit.txt").read_text().strip() != source["commit"]):
        raise ValueError("Unexpected source commit")
    if (directory / "image-digest.txt").read_text().strip() != digest:
        raise ValueError("Manifest digest evidence mismatch")
    for name, statement in statements.items():
        if read_json(directory / name) != statement:
            raise ValueError(f"{name} differs from the OCI attestation")
    verify_scan(read_json(directory / SCAN), f"erp4us-ci-{role}:latest",
                index_ids | {digest, config_digest}, config["rootfs"]["diff_ids"])

    return {
        "source": source, "role": role, "platform": "linux/amd64",
        "manifest_digest": digest, "config_digest": config_digest, "sha256": hashes,
    }


def verify_role(directory, role, source, *, allow_reuse=False):
    try:
        prior = read_json(directory / RECEIPT)
        reuse = prior.get("reuse")
        if allow_reuse and reuse is not None:
            if prior["selection"] != source:
                raise ValueError("Selection run attempt mismatch")
            check_reuse(role, prior["source"], source, reuse)
            actual = receipt(directory, role, prior["source"], prior)
            actual.update(selection=source, reuse=reuse)
        elif prior["source"] == source and reuse is None:
            actual = receipt(directory, role, source, prior)
        else:
            raise ValueError("Source run attempt or role mismatch")
        if prior != actual:
            raise ValueError("Receipt does not match the archive and evidence")
        if {path.name for path in directory.iterdir()} != actual["sha256"].keys() | {RECEIPT}:
            raise ValueError("Unexpected files in the runtime input")
        return actual
    except (OSError, ValueError, KeyError, TypeError, tarfile.TarError) as error:
        raise ValueError(f"{role}: {error}") from error


def candidate(root, directories, source):
    images = [verify_role(root / name, role, source, allow_reuse=True)
              for role, name in directories.items()]
    return {"schema_version": 2 if any("reuse" in image for image in images) else 1,
            "source": source, "images": images}


def require_names(root, expected):
    if {path.name for path in root.iterdir()} != expected:
        raise ValueError(f"{root}: expected exactly {', '.join(sorted(expected))}")


def package(inputs, output, roles, source):
    require_main(source)
    directories = {role: f"backend-runtime-input-{source['run_attempt']}-{role}" for role in roles}
    reused = f"{directories[REUSE_ROLE]}-reused"
    if (inputs / reused).is_dir():
        directories[REUSE_ROLE] = reused
    require_names(inputs, set(directories.values()))
    index = candidate(inputs, directories, source)
    if (index["schema_version"] == 2) != (directories[REUSE_ROLE] == reused):
        raise ValueError("Staged artifact name does not match the producer selection")
    output.mkdir()
    for role, name in directories.items():
        (inputs / name).rename(output / role)
    write_json(output / INDEX, index)


def verify(bundle, roles, source):
    require_main(source)
    require_names(bundle, set(roles) | {INDEX})
    verified = candidate(bundle, {role: role for role in roles}, source)
    if read_json(bundle / INDEX) != verified:
        raise ValueError("Candidate index does not match the runtime receipts")
    return verified


def record_reuse(directory, role, source, metadata):
    prior = read_json(directory / RECEIPT)
    check_reuse(role, prior["source"], source, metadata)
    current = receipt(directory, role, prior["source"])
    original_hashes = current["sha256"] | {SCAN: prior["sha256"][SCAN]}
    if prior != current | {"sha256": original_hashes}:
        raise ValueError("Reused archive or build evidence changed during selection")
    (directory / RECEIPT).unlink()
    write_json(directory / RECEIPT, current | {"selection": source, "reuse": metadata})


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="command", required=True)
    record = commands.add_parser("record")
    record.add_argument("directory", type=Path)
    entries = read_catalog()
    roles = sorted(entry["service"] for entry in entries if not entry.get("optional"))
    optional_roles = sorted(entry["service"] for entry in entries if entry.get("optional"))
    record.add_argument("role", choices=sorted(roles + optional_roles))
    reused = commands.add_parser("record-reuse")
    reused.add_argument("directory", type=Path)
    reused.add_argument("role", choices=(REUSE_ROLE,))
    reused.add_argument("metadata", type=Path)
    pack = commands.add_parser("package")
    pack.add_argument("inputs", type=Path)
    pack.add_argument("output", type=Path)
    check = commands.add_parser("verify")
    check.add_argument("bundle", type=Path)
    check_role = commands.add_parser("verify-optional")
    check_role.add_argument("directory", type=Path)
    check_role.add_argument("role", choices=optional_roles)
    compose_role = commands.add_parser("verify-compose")
    compose_role.add_argument("directory", type=Path)
    compose_role.add_argument("role", choices=roles)
    args = parser.parse_args()
    try:
        source = source_context()
        if args.command == "record":
            write_json(args.directory / RECEIPT, receipt(args.directory, args.role, source))
        elif args.command == "record-reuse":
            record_reuse(args.directory, args.role, source, read_json(args.metadata))
        elif args.command == "package":
            package(args.inputs, args.output, roles, source)
        elif args.command == "verify-optional":
            require_main(source)
            verify_role(args.directory, args.role, source)
        elif args.command == "verify-compose":
            verify_role(args.directory, args.role, source, allow_reuse=True)
        else:
            verify(args.bundle, roles, source)
    except (OSError, ValueError, KeyError, TypeError, tarfile.TarError) as error:
        parser.exit(1, f"Runtime candidate {args.command}: {error}\n")


if __name__ == "__main__":
    main()
