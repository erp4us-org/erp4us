"""Select one freshly built, qualified OCI input for the standard Diagnostics row."""

import argparse
import json
import subprocess
import tarfile
from datetime import datetime, timezone
from pathlib import Path
from tempfile import TemporaryDirectory
from zipfile import BadZipFile

import runtime_candidate as candidate
import runtime_promotion as promotion
from runtime_inputs import backend_build_inputs, matching_build_inputs


ROLE = candidate.REUSE_ROLE
API = f"repos/{promotion.BACKEND_WORKFLOW[0]}/actions"


def gh(endpoint):
    return json.loads(subprocess.check_output(["gh", "api", f"{API}/{endpoint}"]))


def select(source, output):
    candidate.require_main(source)
    if subprocess.check_output(["git", "rev-parse", "HEAD"], text=True).strip() != source["commit"]:
        raise ValueError("Checkout does not match the selected revision")
    if backend_build_inputs(source["commit"]) is None:
        return False
    # Fast pushes no longer stage OCI inputs. Search the full producer events
    # directly so intervening pushes cannot hide an unexpired nightly.
    runs = [
        run
        for event in ("schedule", "workflow_dispatch")
        for run in gh(f"workflows/ci.yml/runs?branch=main&status=success&event={event}&per_page=5")["workflow_runs"]
    ]
    runs.sort(key=lambda run: run["created_at"], reverse=True)
    for run in runs:
        run_id = run["id"]
        attempt = run["run_attempt"]
        if str(run_id) == source["run_id"] or run["event"] not in candidate.PRODUCER_EVENTS:
            continue
        # A shallow or unrelated history, unfamiliar context, or changed recipe is a miss.
        if not (inputs := matching_build_inputs(run["head_sha"], source["commit"])):
            continue
        name = f"backend-runtime-input-{attempt}-{ROLE}"
        artifacts = gh(f"runs/{run_id}/artifacts?name={name}")["artifacts"]
        if not artifacts:
            # Reused images are staged under a different name. Never extend the
            # original artifact's lifetime by selecting a copy from another run.
            continue
        if len(artifacts) != 1:
            raise ValueError("Ambiguous staged artifact")
        artifact = artifacts[0]
        if artifact["expired"]:
            continue
        attempt_endpoint = f"runs/{run_id}/attempts/{attempt}"
        identity = {
            "run_id": run_id, "run_attempt": attempt, "artifact_id": artifact["id"],
            "commit": run["head_sha"], "event": run["event"], "artifact_digest": artifact["digest"],
        }
        # Only accept staging from a completed, same-attempt canonical producer.
        # The verified candidate job read this exact staged name before packaging.
        jobs = gh(f"{attempt_endpoint}/jobs?per_page=100")
        if jobs["total_count"] != len(jobs["jobs"]):
            raise ValueError("Incomplete attempt job list")
        build_source, _ = promotion.verify_attempt(
            "backend", identity, gh(attempt_endpoint), jobs["jobs"], artifact,
            datetime.now(timezone.utc), staged_role=ROLE,
        )
        with TemporaryDirectory(prefix="diagnostics-reuse-", dir=output.parent) as temp:
            root = Path(temp)
            archive = root / "input.zip"
            with archive.open("xb") as target:
                subprocess.run(["gh", "api", f"{API}/artifacts/{artifact['id']}/zip"],
                               stdout=target, check=True)
            role_dir = root / ROLE
            promotion.unpack(archive, artifact["digest"],
                             {*candidate.EVIDENCE_FILES, candidate.RECEIPT}, role_dir)
            image = candidate.verify_role(role_dir, ROLE, build_source)
            tag = f"erp4us-ci-{ROLE}:latest"
            subprocess.run(["docker", "image", "load", "--input", role_dir / candidate.ARCHIVE],
                           check=True)
            loaded = subprocess.check_output(
                ["docker", "image", "inspect", "--platform", "linux/amd64", "--format", "{{.Id}}", tag],
                text=True,
            ).strip()
            if loaded != image["manifest_digest"]:
                raise ValueError("Loaded image does not match the qualified manifest")
            if datetime.now(timezone.utc) >= promotion.timestamp(artifact["expires_at"]):
                raise ValueError("Qualified input expired during selection")
            candidate.write_json(root / "reuse.json", {
                "artifact_id": artifact["id"], "artifact_digest": artifact["digest"],
                "build_inputs_digest": inputs,
            })
            (root / "reuse.json").rename(output.parent / "diagnostics-reuse.json")
            role_dir.rename(output)
        print(f"Selected {ROLE} {loaded} from run {run_id}/{attempt}, artifact {artifact['id']}")
        return True
    return False


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("output", type=Path)
    args = parser.parse_args()
    try:
        if select(candidate.source_context(), args.output):
            return
        parser.exit(1, "No unchanged, qualified Diagnostics input found\n")
    except (OSError, ValueError, KeyError, TypeError, subprocess.CalledProcessError,
            BadZipFile, tarfile.TarError) as error:
        parser.exit(1, f"Diagnostics reuse unavailable: {error}\n")


if __name__ == "__main__":
    main()
