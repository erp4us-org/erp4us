import json
import os
import shutil
import subprocess
import sys
import tarfile
import tempfile
import unittest
from pathlib import Path

from test_image_evidence import build_archive, evidence


ROOT = Path(__file__).resolve().parents[2]
SCRIPT = ROOT / "scripts/quality/runtime-candidate.py"
ROLES = sorted(entry["service"] for entry in json.loads(
    (ROOT / "services/catalog.json").read_text()
) if not entry.get("optional"))
SOURCE = "1" * 40
DIFF_IDS = ["sha256:" + "2" * 64]


class RuntimeCandidateTest(unittest.TestCase):
    def setUp(self):
        work = tempfile.TemporaryDirectory()
        self.addCleanup(work.cleanup)
        self.root = Path(work.name)
        self.inputs = self.root / "inputs"
        self.inputs.mkdir()
        self.bundle = self.root / "bundle"
        self.context = {
            "GITHUB_REPOSITORY": "erp4us-org/erp4us",
            "GITHUB_REF": "refs/heads/main",
            "GITHUB_EVENT_NAME": "push",
            "GITHUB_SHA": SOURCE,
            "GITHUB_RUN_ID": "42",
            "GITHUB_RUN_ATTEMPT": "3",
        }

    def invoke(self, *args, error=None, **context):
        result = subprocess.run(
            [sys.executable, "-B", SCRIPT, *args],
            env=os.environ | self.context | context, capture_output=True, text=True,
        )
        if error is None:
            self.assertEqual(result.returncode, 0, result.stderr)
        else:
            self.assertEqual(result.returncode, 1, result.stderr)
            self.assertIn(error, result.stderr)

    def input_for(self, role, **fixture):
        directory = self.inputs / f"backend-runtime-input-3-{role}"
        directory.mkdir()
        self.write_fixture(directory, role, **fixture)
        return directory

    def write_fixture(self, directory, role, *, arch="amd64", revision=SOURCE,
                      executable=None, scan_id=None, diff_ids=DIFF_IDS, findings=None):
        archive, digest = build_archive(arch=arch, config={
            "os": "linux", "architecture": arch, "rootfs": {"diff_ids": DIFF_IDS},
            "config": {
                "Entrypoint": [f"/usr/local/bin/{executable or role}"],
                "User": "10001:10001",
                "Labels": {"org.opencontainers.image.revision": revision},
            },
        })
        (directory / "image.oci.tar").write_bytes(archive.getvalue())
        with tarfile.open(fileobj=archive) as image:
            _, statements = evidence.extract_evidence(image, arch)
            _, index_ids = evidence.read_index(image)
        (directory / "image-digest.txt").write_text(digest + "\n")
        (directory / "source-commit.txt").write_text(SOURCE + "\n")
        for name, statement in statements.items():
            (directory / name).write_text(json.dumps(statement))
        (directory / "trivy.json").write_text(json.dumps({
            "SchemaVersion": 2, "ArtifactType": "container_image",
            "ArtifactName": f"erp4us-ci-{role}:latest",
            "Metadata": {"ImageID": scan_id or sorted(index_ids)[0], "DiffIDs": diff_ids},
            "Results": [{"Class": "os-pkgs", "Vulnerabilities": findings or []}],
        }))

    def record_all(self, **context):
        for role in ROLES:
            directory = self.input_for(role)
            self.invoke("record", directory, role, **context)

    def test_packages_exactly_seven_roles_and_verifies_download(self):
        self.assertEqual(len(ROLES), 7)
        self.record_all()
        self.invoke("package", self.inputs, self.bundle)
        self.invoke("verify", self.bundle)
        index = json.loads((self.bundle / "candidate.json").read_text())
        self.assertEqual([image["role"] for image in index["images"]], ROLES)
        self.assertEqual(index["source"]["commit"], SOURCE)
        self.assertEqual(index["source"]["run_attempt"], "3")
        self.assertTrue(all(image["platform"] == "linux/amd64" for image in index["images"]))
        scan = self.bundle / ROLES[0] / "trivy.json"
        scan.write_text(scan.read_text() + " ")
        self.invoke("verify", self.bundle, error="evidence checksum mismatch")

    def test_denies_non_candidate_events_and_untrusted_repository(self):
        for override in (
            {"GITHUB_EVENT_NAME": "pull_request"}, {"GITHUB_EVENT_NAME": "merge_group"},
            {"GITHUB_EVENT_NAME": "schedule", "GITHUB_REF": "refs/heads/feature"},
            {"GITHUB_EVENT_NAME": "workflow_dispatch", "GITHUB_REF": "refs/heads/feature"},
            {"GITHUB_REPOSITORY": "fork/erp4us"},
        ):
            with self.subTest(override=override):
                self.invoke("package", self.inputs, self.bundle, error="Expected canonical main CI",
                            **override)
                self.assertFalse(self.bundle.exists())

    def test_packages_and_verifies_a_main_nightly(self):
        context = {"GITHUB_EVENT_NAME": "schedule"}
        self.record_all(**context)
        self.invoke("package", self.inputs, self.bundle, **context)
        self.invoke("verify", self.bundle, **context)
        self.invoke("verify", self.bundle, GITHUB_EVENT_NAME="workflow_dispatch",
                    error="Source run attempt or role mismatch")

    def test_optional_registry_is_verified_separately_from_the_business_bundle(self):
        registry = self.input_for("registry")
        self.invoke("record", registry, "registry")
        self.invoke("verify-optional", registry, "registry")
        self.invoke("verify-optional", registry, "registry",
                    GITHUB_RUN_ATTEMPT="4", error="Source run attempt or role mismatch")
        self.invoke("verify-optional", registry, "registry",
                    GITHUB_EVENT_NAME="pull_request", error="Expected canonical main CI")
        self.record_all()
        self.invoke("package", self.inputs, self.bundle, error="expected exactly")

    def test_rejects_missing_extra_and_previous_attempt_inputs(self):
        self.record_all()
        first = self.inputs / f"backend-runtime-input-3-{ROLES[0]}"
        extra = self.inputs / "backend-runtime-input-3-extra"
        shutil.copytree(first, extra)
        self.invoke("package", self.inputs, self.bundle, error="expected exactly")
        shutil.rmtree(extra)
        self.invoke("package", self.inputs, self.bundle, error="expected exactly",
                    GITHUB_RUN_ATTEMPT="4")
        shutil.rmtree(first)
        self.invoke("package", self.inputs, self.bundle, error="expected exactly")
        self.assertFalse(self.bundle.exists())

    def test_rejects_receipts_from_another_attempt_run_or_source(self):
        for override in ({"GITHUB_RUN_ATTEMPT": "2"}, {"GITHUB_RUN_ID": "41"},
                         {"GITHUB_EVENT_NAME": "workflow_dispatch"}):
            with self.subTest(override=override):
                directory = self.input_for(ROLES[0])
                self.invoke("record", directory, ROLES[0], **override)
                for role in ROLES[1:]:
                    self.invoke("record", self.input_for(role), role)
                self.invoke("package", self.inputs, self.bundle, error="Source run attempt or role mismatch")
                self.assertFalse(self.bundle.exists())
                shutil.rmtree(self.inputs)
                self.inputs.mkdir()
        self.record_all()
        self.invoke("package", self.inputs, self.bundle, error="Source run attempt or role mismatch",
                    GITHUB_SHA="3" * 40)

    def test_rejects_wrong_role_revision_platform_and_scan(self):
        for fixture, error in (
            ({"executable": ROLES[1]}, "runtime role or user"),
            ({"revision": "0" * 40}, "Unexpected source commit"),
            ({"arch": "arm64"}, "exactly one linux/amd64"),
            ({"scan_id": "sha256:" + "0" * 64}, "Scan does not describe"),
            ({"diff_ids": ["sha256:" + "0" * 64]}, "Scan does not describe"),
            ({"findings": [{"Severity": "HIGH", "FixedVersion": "1.2.3"}]}, "Scan failed"),
        ):
            with self.subTest(fixture=fixture):
                directory = self.input_for(ROLES[0], **fixture)
                self.invoke("record", directory, ROLES[0], error=error)
                self.assertFalse((directory / "receipt.json").exists())
                shutil.rmtree(directory)

    def test_rejects_detached_attestation_and_changed_archive(self):
        directory = self.input_for(ROLES[0])
        sbom = directory / "sbom.spdx.intoto.json"
        original = sbom.read_text()
        sbom.write_text("{}")
        self.invoke("record", directory, ROLES[0], error="differs from the OCI attestation")
        sbom.write_text(original)
        self.invoke("record", directory, ROLES[0])
        with (directory / "image.oci.tar").open("ab") as archive:
            archive.write(b"changed")
        for role in ROLES[1:]:
            self.invoke("record", self.input_for(role), role)
        self.invoke("package", self.inputs, self.bundle, error="Archive or evidence checksum mismatch")
        self.assertFalse(self.bundle.exists())

    def test_reused_diagnostics_keeps_original_archive_and_records_current_attempt(self):
        self.record_all()
        directory = self.inputs / "backend-runtime-input-3-diagnostics"
        receipt_path = directory / "receipt.json"
        previous = "3" * 40
        shutil.rmtree(directory)
        directory = self.input_for("diagnostics", revision=previous)
        (directory / "source-commit.txt").write_text(previous + "\n")
        self.invoke("record", directory, "diagnostics", GITHUB_RUN_ID="41", GITHUB_RUN_ATTEMPT="1",
                    GITHUB_SHA=previous)
        original = json.loads(receipt_path.read_text())
        scan = directory / "trivy.json"
        report = scan.read_text()
        metadata = self.root / "reuse.json"
        metadata.write_text(json.dumps({
            "artifact_id": 25, "artifact_digest": "sha256:" + "4" * 64,
            "build_inputs_digest": "sha256:" + "5" * 64,
        }))

        rejected_scan = json.loads(report)
        rejected_scan["Results"][0]["Vulnerabilities"] = [{"Severity": "HIGH", "FixedVersion": "1.2.3"}]
        scan.write_text(json.dumps(rejected_scan))
        self.invoke("record-reuse", directory, "diagnostics", metadata, error="Scan failed")
        scan.write_text(report + "\n")
        self.invoke("record-reuse", directory, "diagnostics", metadata,
                    GITHUB_EVENT_NAME="pull_request", error="Expected canonical main CI")
        self.invoke("record-reuse", directory, "diagnostics", metadata)
        self.invoke("verify-compose", directory, "diagnostics")
        self.invoke("verify-compose", directory, "diagnostics", GITHUB_RUN_ATTEMPT="4",
                    error="Selection run attempt mismatch")
        self.invoke("package", self.inputs, self.bundle, error="Staged artifact name")
        directory.rename(directory.with_name(directory.name + "-reused"))
        self.invoke("package", self.inputs, self.bundle)
        self.invoke("verify", self.bundle)
        index = json.loads((self.bundle / "candidate.json").read_text())
        reused = next(image for image in index["images"] if image["role"] == "diagnostics")
        self.assertEqual(index["schema_version"], 2)
        self.assertEqual(reused["selection"], index["source"])
        self.assertEqual(reused["source"], original["source"])
        for field in ("manifest_digest", "config_digest"):
            self.assertEqual(reused[field], original[field])
        self.assertEqual(reused["sha256"]["image.oci.tar"], original["sha256"]["image.oci.tar"])
        self.assertNotEqual(reused["sha256"]["trivy.json"], original["sha256"]["trivy.json"])
