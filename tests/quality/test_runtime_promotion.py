import importlib.util
import json
import shutil
import subprocess
import sys
import tempfile
import unittest
from contextlib import chdir
from datetime import datetime, timedelta, timezone
from pathlib import Path
from unittest.mock import patch
from zipfile import ZipFile

from test_image_evidence import build_archive


SCRIPT = Path(__file__).resolve().parents[2] / "scripts/quality/runtime-promotion.py"
SPEC = importlib.util.spec_from_file_location("runtime_promotion", SCRIPT.with_name("runtime_promotion.py"))
promotion = importlib.util.module_from_spec(SPEC)
PUBLISH_SPEC = importlib.util.spec_from_file_location(
    "promote_backend_runtime", SCRIPT.with_name("promote-backend-runtime.py"),
)
publisher = importlib.util.module_from_spec(PUBLISH_SPEC)
SELECT_SPEC = importlib.util.spec_from_file_location(
    "select_runtime_reuse", SCRIPT.with_name("select-runtime-reuse.py"),
)
selector = importlib.util.module_from_spec(SELECT_SPEC)
sys.path.insert(0, str(SCRIPT.parent))
try:
    SPEC.loader.exec_module(promotion)
    PUBLISH_SPEC.loader.exec_module(publisher)
    SELECT_SPEC.loader.exec_module(selector)
    import runtime_inputs
finally:
    sys.path.pop(0)
backend = promotion.backend


def json_file(path, data):
    path.write_text(json.dumps(data), encoding="utf-8")


class RuntimePromotionTest(unittest.TestCase):
    def setUp(self):
        work = tempfile.TemporaryDirectory()
        self.addCleanup(work.cleanup)
        self.root = Path(work.name)
        self.now = datetime.now(timezone.utc).replace(microsecond=0)
        self.destinations = self.root / "destinations.json"
        self.mapping = {role: f"registry.example.invalid/candidates/{role}" for role in promotion.ROLES}
        json_file(self.destinations, self.mapping)
        self.review = {"schema_version": 1, "destinations_digest": self.digest(self.destinations)}
        self.output = self.root / "handoff.json"
        self.build_inputs()

    @staticmethod
    def digest(path):
        return "sha256:" + backend.checksum(path)

    def time(self, seconds):
        return (self.now + timedelta(seconds=seconds)).strftime("%Y-%m-%dT%H:%M:%SZ")

    def test_selects_only_verified_fresh_canonical_diagnostics_staging(self):
        role = backend.REUSE_ROLE
        source_dir = self.root / "backend" / role
        staged_receipt = backend.read_json(source_dir / backend.RECEIPT)
        staged_receipt["source"]["event"] = "schedule"
        json_file(source_dir / backend.RECEIPT, staged_receipt)
        zip_path = self.root / "stage.zip"
        with ZipFile(zip_path, "w") as archive:
            for path in source_dir.iterdir():
                archive.write(path, path.name)

        run = backend.read_json(self.root / "backend-run.json") | {"event": "schedule", "created_at": self.time(-300)}
        artifact = backend.read_json(self.root / "backend-artifact.json")
        artifact.update(name=f"backend-runtime-input-3-{role}", digest=self.digest(zip_path))
        jobs = backend.read_json(self.root / "backend-jobs.json")
        jobs.append(jobs[-1] | {"id": 8, "name": f"compose-images ({role})"})
        source = staged_receipt["source"] | {"run_id": "43", "run_attempt": "1", "commit": "3" * 40}
        run_path = "runs/42/attempts/3"
        responses = {
            "workflows/ci.yml/runs?branch=main&status=success&event=schedule&per_page=5": {"workflow_runs": [run]},
            "workflows/ci.yml/runs?branch=main&status=success&event=workflow_dispatch&per_page=5": {"workflow_runs": []},
            f"runs/42/artifacts?name={artifact['name']}": {"artifacts": [artifact]},
            f"{run_path}/jobs?per_page=100": {"total_count": len(jobs), "jobs": jobs},
            run_path: run,
        }

        def commands(args, **kwargs):
            if args[0] == "gh":
                with zip_path.open("rb") as stream:
                    shutil.copyfileobj(stream, kwargs["stdout"])
            else:
                self.assertEqual(args[:4], ["docker", "image", "load", "--input"])

        output = self.root / "selected"
        with patch.object(selector, "gh", side_effect=responses.__getitem__) as api, \
                patch.object(selector, "backend_build_inputs", return_value=self.digest(zip_path)), \
                patch.object(selector, "matching_build_inputs", return_value=None) as matching, \
                patch.object(selector.subprocess, "run", side_effect=commands) as command, \
                patch.object(selector.subprocess, "check_output",
                             side_effect=[source["commit"], source["commit"], source["commit"],
                                          source["commit"], source["commit"],
                                          staged_receipt["manifest_digest"]]):
            self.assertFalse(selector.select(source, output))
            self.assertEqual(api.call_count, 2)
            matching.return_value = self.digest(zip_path)
            responses[f"runs/42/artifacts?name={artifact['name']}"]["artifacts"] = []
            self.assertFalse(selector.select(source, output))
            responses[f"runs/42/artifacts?name={artifact['name']}"]["artifacts"] = [artifact]
            artifact["expired"] = True
            self.assertFalse(selector.select(source, output))
            artifact["expired"] = False
            jobs[1]["run_attempt"] = 2
            with self.assertRaisesRegex(ValueError, "unexpected run_attempt"):
                selector.select(source, output)
            jobs[1]["run_attempt"] = 3
            command.assert_not_called()
            self.assertFalse(output.exists())
            self.assertTrue(selector.select(source, output))
        self.assertEqual((output / backend.ARCHIVE).read_bytes(), (source_dir / backend.ARCHIVE).read_bytes())

    def test_promotion_keeps_the_build_tag_for_a_producer_reused_image(self):
        role = backend.REUSE_ROLE
        bundle = self.root / "backend"
        image_dir = bundle / role
        selection = backend.read_json(bundle / backend.INDEX)["source"]
        build = selection | {"commit": "3" * 40, "run_id": "41", "run_attempt": "1"}
        shutil.rmtree(image_dir)
        self.make_image(bundle, role, build)
        backend.record_reuse(image_dir, role, selection, {
            "artifact_id": 98, "artifact_digest": "sha256:" + "4" * 64,
            "build_inputs_digest": "sha256:" + "5" * 64,
        })
        json_file(bundle / backend.INDEX, backend.candidate(
            bundle, {role: role for role in promotion.BACKEND_ROLES}, selection,
        ))
        self.pack("backend")

        work = self.root / "work"
        work.mkdir()
        with patch.object(publisher, "now", return_value=self.now):
            artifact, images = publisher.image_records("backend", self.review["backend"], self.root, work)
        self.assertEqual(artifact["source"], selection)
        self.assertEqual(images[role]["build_source"], build)
        self.assertEqual(images[role]["selection"], selection)
        self.assertEqual(images[role]["candidate_tag"], f"dev-{build['commit']}-run-41-1")

    def build_inputs(self, *, backend_commit="1" * 40, changed_role=None, run_id=42, artifact_id=99):
        for kind, (repo, workflow, names) in promotion.PRODUCERS.items():
            if kind == "registry":
                continue
            sha = backend_commit if kind == "backend" else "2" * 40
            bundle = self.root / kind
            bundle.mkdir()
            source = {"repository": repo, "ref": "refs/heads/main", "event": "push",
                      "commit": sha, "run_id": str(run_id), "run_attempt": "3"}
            artifact_name = f"ui-runtime-candidate-linux-amd64-{sha}"
            if kind == "backend":
                artifact_name = f"backend-runtime-linux-amd64-{sha}-3"
                for role in promotion.BACKEND_ROLES:
                    self.make_image(bundle, role, source, changed_runtime=role == changed_role)
                index = backend.candidate(bundle, {role: role for role in promotion.BACKEND_ROLES}, source)
                json_file(bundle / backend.INDEX, index)
            else:
                self.make_image(bundle, promotion.UI_ROLE, source)

            self.review[kind] = {"run_id": run_id, "run_attempt": 3, "artifact_id": artifact_id,
                                 "event": "push", "commit": sha}
            successful = {"status": "completed", "conclusion": "success"}
            origin = {"id": 13, "full_name": repo}
            json_file(self.root / f"{kind}-run.json", successful | {
                "id": run_id, "run_attempt": 3, "path": workflow, "head_branch": "main",
                "head_sha": sha, "event": "push", "repository": origin, "head_repository": origin,
            })
            json_file(self.root / f"{kind}-jobs.json", [
                successful | {"id": i, "name": name, "run_id": run_id, "run_attempt": 3, "head_sha": sha,
                              "started_at": self.time(-300), "completed_at": self.time(-10)}
                for i, name in enumerate(names, 1)
            ])
            json_file(self.root / f"{kind}-artifact.json", {
                "id": artifact_id, "name": artifact_name, "expired": False, "created_at": self.time(-20),
                "expires_at": self.time(3600), "workflow_run": {
                    "id": run_id, "repository_id": 13, "head_repository_id": 13,
                    "head_branch": "main", "head_sha": sha,
                },
            })
            self.pack(kind)

    def make_image(self, root, role, source, *, changed_runtime=False):
        ui = role == promotion.UI_ROLE
        runtime = root / ("runtime" if ui else role)
        runtime.mkdir()
        scan = root / "scan" if ui else runtime
        scan.mkdir(exist_ok=True)
        tar = runtime / ("ui.oci.tar" if ui else backend.ARCHIVE)
        diff_ids = ["sha256:" + ("4" if changed_runtime else "3") * 64]
        archive, _ = build_archive(arch="amd64", config={
            "os": "linux", "architecture": "amd64", "rootfs": {"diff_ids": diff_ids},
            "config": {"User": "101:101" if ui else "10001:10001",
                       "Entrypoint": ["nginx" if ui else f"/usr/local/bin/{role}"],
                       "Labels": {"org.opencontainers.image.revision": source["commit"]}},
        })
        tar.write_bytes(archive.getvalue())
        digest, config_digest, _, _, statements = backend.inspect_runtime(tar)
        for key, value in (("image-digest.txt", digest), ("source-commit.txt", source["commit"])):
            (runtime / key).write_text(value + "\n")
        for name, statement in statements.items():
            json_file(runtime / name, statement)
        json_file(scan / "trivy.json", {
            "SchemaVersion": 2, "ArtifactType": "container_image", "ArtifactName": f"erp4us-ci-{role}:latest",
            "Metadata": {"ImageID": config_digest, "DiffIDs": diff_ids}, "Results": [{"Class": "os-pkgs"}],
        })
        if ui:
            (runtime / "image-config-digest.txt").write_text(config_digest + "\n")
            for name in promotion.UI_IDENTITIES:
                (scan / name).write_bytes((runtime / name).read_bytes())
            (runtime / "archive.sha256").write_text(f"{backend.checksum(tar)}  {tar.name}\n")
            (root / "workflow-run.txt").write_text(
                f"https://github.com/erp4us-org/erp4us-ui/actions/runs/{source['run_id']}/attempts/3\n")
        else:
            json_file(runtime / backend.RECEIPT, backend.receipt(runtime, role, source))

    def pack(self, kind):
        bundle = self.root / kind
        zip_path = self.root / f"{kind}.zip"
        with ZipFile(zip_path, "w") as archive:
            for path in sorted(bundle.rglob("*")):
                if path.is_file():
                    archive.write(path, path.relative_to(bundle))
        digest = self.digest(zip_path)
        self.review[kind]["artifact_digest"] = digest
        self.change_metadata(kind, "artifact", digest=digest)

    def change_metadata(self, kind, file, **changes):
        path = self.root / f"{kind}-{file}.json"
        json_file(path, backend.read_json(path) | changes)

    def invoke(self, error=None, *, existing_output=False):
        policy = self.root / "review.json"
        json_file(policy, self.review)
        result = subprocess.run(
            [sys.executable, "-B", SCRIPT, "--review", policy,
             "--destinations", self.destinations, "--inputs", self.root, "--output", self.output],
            capture_output=True, text=True,
        )
        self.assertEqual(result.returncode, 1 if error else 0, result.stderr)
        if error:
            self.assertIn(error, result.stderr)
            self.assertEqual(self.output.exists(), existing_output)

    def test_exact_images_and_evidence_in_handoff(self):
        self.invoke()
        data = backend.read_json(self.output)
        self.assertEqual(data["disposition"], "preflight-only")
        self.assertEqual(set(data["excluded_roles"]), {"registry"})
        self.assertEqual({image["role"] for image in data["images"]}, promotion.ROLES)
        for image in data["images"]:
            bundle = self.root / image["artifact"]
            archive = bundle / image["archive"]
            manifest, config, *_ = backend.inspect_runtime(archive)
            self.assertEqual(image["manifest_digest"], manifest)
            self.assertEqual(image["config_digest"], config)
            self.assertEqual(image["expected_reference"], f"{self.mapping[image['role']]}@{manifest}")
            self.assertEqual(image["sha256"][image["archive"]], backend.checksum(archive))
            for path, digest in image["sha256"].items():
                self.assertEqual(digest, backend.checksum(bundle / path))
        original = self.output.read_bytes()
        self.invoke("File exists", existing_output=True)
        self.assertEqual(self.output.read_bytes(), original)

    def test_rejects_bad_attempt_and_expiry(self):
        self.change_metadata("ui", "run", conclusion="failure")
        self.invoke("unexpected conclusion")
        self.change_metadata("ui", "run", conclusion="success", run_attempt=2)
        self.invoke("unexpected run_attempt")
        self.change_metadata("ui", "run", run_attempt=3)
        jobs_path = self.root / "ui-jobs.json"
        jobs = backend.read_json(jobs_path)
        json_file(jobs_path, [jobs[0] | {"run_attempt": 2}, *jobs[1:]])
        self.invoke("runtime-image: unexpected run_attempt")
        json_file(jobs_path, jobs)
        self.change_metadata("ui", "artifact", created_at=self.time(-400))
        self.invoke("not created during")
        self.change_metadata("ui", "artifact", created_at=self.time(-20), expires_at=self.time(-1))
        self.invoke("Artifact is expired")

    def test_backend_requires_the_protected_compose_check_from_the_reviewed_attempt(self):
        jobs_path = self.root / "backend-jobs.json"
        jobs = backend.read_json(jobs_path)
        compose, = [job for job in jobs if job["name"] == "compose"]
        other_jobs = [job for job in jobs if job["name"] != "compose"]
        json_file(jobs_path, other_jobs)
        self.invoke("Expected exactly one compose job")
        for field, value in (("conclusion", "failure"), ("run_attempt", 2), ("head_sha", "0" * 40)):
            json_file(jobs_path, [compose | {field: value}, *other_jobs])
            self.invoke(f"compose: unexpected {field}")

    def test_rejects_tampered_zip_and_missing_role(self):
        with (self.root / "backend.zip").open("ab") as stream:
            stream.write(b"changed")
        self.invoke("Artifact ZIP digest mismatch")
        (self.root / "backend/sales/receipt.json").unlink()
        self.pack("backend")
        self.invoke("missing or duplicate files")

    def test_rejects_ui_attempt_and_scan_mismatch(self):
        workflow = self.root / "ui/workflow-run.txt"
        original = workflow.read_text()
        workflow.write_text(original.replace("/attempts/3", "/attempts/2"))
        self.pack("ui")
        self.invoke("UI workflow run attempt mismatch")
        workflow.write_text(original)
        (self.root / "ui/scan/image-config-digest.txt").write_text("sha256:" + "a" * 64)
        self.pack("ui")
        self.invoke("UI identity mismatch: scan/image-config-digest.txt")

    def test_rejects_unreviewed_destination_and_incomplete_mapping(self):
        self.mapping["sales"] = "other.example.invalid/candidates/sales"
        json_file(self.destinations, self.mapping)
        self.invoke("Destination mapping differs from the reviewed digest")
        del self.mapping["sales"]
        json_file(self.destinations, self.mapping)
        self.review["destinations_digest"] = self.digest(self.destinations)
        self.invoke("Destination mapping must cover exactly")

    def backend_review(self, *kinds):
        json_file(self.destinations, publisher.DESTINATIONS)
        return {"schema_version": 1, "destinations_digest": self.digest(self.destinations)} | {
            kind: self.review[kind] for kind in kinds
        }

    def add_registry(self):
        source, _ = promotion.verify_metadata("backend", self.review["backend"], self.root, self.now)
        self.make_image(self.root, "registry", source)
        self.review["registry"] = self.review["backend"] | {"artifact_id": 100}
        for name in ("run", "jobs", "artifact"):
            data = backend.read_json(self.root / f"backend-{name}.json")
            json_file(self.root / f"registry-{name}.json", data)
        jobs = self.root / "registry-jobs.json"
        json_file(jobs, [job | {"name": "registry-image"} if job["name"] == "backend-runtime-candidate" else job
                         for job in backend.read_json(jobs)])
        self.change_metadata("registry", "artifact", id=100,
                             name=f"registry-runtime-linux-amd64-{source['commit']}-3")
        self.pack("registry")

    def prepare_backend(self, *kinds, directory="verified"):
        work = self.root / directory
        work.mkdir()
        return work, publisher.prepare(self.backend_review(*kinds), self.destinations, self.root, work)

    def test_backend_dry_run_and_separate_optional_registry(self):
        _, standard = self.prepare_backend("backend")
        self.assertEqual(len(standard["images"]), 7)
        self.assertEqual(standard["schema_version"], 1)
        self.assertNotIn("candidate_selection", standard)
        self.assertEqual(set(standard["excluded_roles"]), {"registry"})
        self.add_registry()
        work, full = self.prepare_backend("backend", "registry", directory="with-registry")
        registry = next(image for image in full["images"] if image["optional"])
        self.assertEqual((registry["role"], registry["artifact"]), ("registry", "registry"))
        self.assertEqual(standard["destinations_digest"], full["destinations_digest"])
        self.assertNotEqual(full["artifacts"]["backend"]["id"], full["artifacts"]["registry"]["id"])
        for image in full["images"]:
            layout = work / "oci" / image["role"]
            manifests = backend.read_json(layout / "index.json")["manifests"]
            self.assertEqual([manifest["digest"] for manifest in manifests], [image["manifest_digest"]])
            for key in ("manifest_digest", "config_digest"):
                self.assertEqual(image[key], self.digest(layout / "blobs/sha256" / image[key][7:]))

    def incremental_review(self):
        previous = self.root / publisher.REUSE
        previous.mkdir()
        with patch.object(self, "root", previous), patch.object(self, "review", {}):
            self.build_inputs(backend_commit="0" * 40, changed_role="sales", run_id=41, artifact_id=98)
            old_identity = self.review["backend"]
        return publisher.validate_review(self.backend_review("backend") | {
            "schema_version": 2, publisher.REUSE: old_identity,
        })

    def test_incremental_reuses_only_equivalent_runtime_with_distinct_attribution(self):
        review = self.incremental_review()
        work = self.root / "verified"
        fingerprint = "sha256:" + "a" * 64
        with patch.object(publisher, "matching_build_inputs", return_value=fingerprint):
            handoff = publisher.prepare(review, self.destinations, self.root, work)
        selected = handoff["candidate_selection"]
        self.assertEqual(selected["source"]["commit"], review["backend"]["commit"])
        self.assertEqual(selected["matching_build_inputs_digest"], fingerprint)
        self.assertNotEqual(handoff["artifacts"]["backend"]["id"], handoff["artifacts"][publisher.REUSE]["id"])
        for image in handoff["images"]:
            role = image["role"]
            original = handoff["artifacts"][image["artifact"]]["source"]
            tested, *_ = backend.inspect_runtime(self.root / "backend" / role / backend.ARCHIVE)
            self.assertEqual(selected["roles"][role]["selected_attempt_manifest_digest"], tested)
            if role == "sales":
                self.assertEqual(selected["roles"][role]["decision"], "runtime-differs")
                self.assertEqual(image["manifest_digest"], tested)
                self.assertEqual(original["commit"], review["backend"]["commit"])
                self.assertEqual(original["run_id"], "42")
            else:
                self.assertEqual(selected["roles"][role]["decision"], "reuse")
                self.assertNotEqual(image["manifest_digest"], tested)
                self.assertEqual(original["commit"], review[publisher.REUSE]["commit"])
                self.assertEqual(image["candidate_tag"], f"dev-{original['commit']}-run-41-3")

    def test_incremental_falls_back_without_opening_previous_archive_on_input_change(self):
        review = self.incremental_review()
        (self.root / publisher.REUSE / "backend.zip").unlink()
        with patch.object(publisher, "matching_build_inputs", return_value=None):
            handoff = publisher.prepare(review, self.destinations, self.root, self.root / "verified")
        self.assertNotIn(publisher.REUSE, handoff["artifacts"])
        self.assertEqual({image["artifact"] for image in handoff["images"]}, {"backend"})
        self.assertEqual({record["decision"] for record in handoff["candidate_selection"]["roles"].values()},
                         {"inputs-differ"})

    def test_incremental_denies_stale_evidence_and_untrusted_producers(self):
        review = self.incremental_review()
        with patch.object(self, "root", self.root / publisher.REUSE):
            self.change_metadata("backend", "artifact", expires_at=self.time(-1))
        with patch.object(publisher, "matching_build_inputs", return_value="sha256:" + "a" * 64):
            with self.assertRaisesRegex(ValueError, "Artifact is expired"):
                publisher.prepare(review, self.destinations, self.root, self.root / "verified-1")
            self.change_metadata("backend", "run", head_branch="feature")
            with self.assertRaisesRegex(ValueError, "unexpected head_branch"):
                publisher.prepare(review, self.destinations, self.root, self.root / "verified-2")
        with self.assertRaisesRegex(ValueError, "distinct canonical main revisions"):
            publisher.validate_review(review | {
                publisher.REUSE: review["backend"] | {"event": "workflow_dispatch"},
            })
        publisher.validate_review(review | {
            "backend": review["backend"] | {"event": "schedule"},
            publisher.REUSE: review[publisher.REUSE] | {"event": "workflow_dispatch"},
        })

    def test_nightly_producer_needs_exact_successful_main_attempt(self):
        run = backend.read_json(self.root / "backend-run.json") | {"event": "schedule"}
        artifact = backend.read_json(self.root / "backend-artifact.json")
        jobs = backend.read_json(self.root / "backend-jobs.json")
        reviewed = self.review["backend"] | {"event": "schedule"}
        source, _ = promotion.verify_attempt("backend", reviewed, run, jobs, artifact, self.now)
        self.assertEqual(source["event"], "schedule")
        for override in ({"head_branch": "feature"}, {"run_attempt": 2}, {"conclusion": "cancelled"}):
            with self.subTest(override=override), self.assertRaises(ValueError):
                promotion.verify_attempt("backend", reviewed, run | override, jobs, artifact, self.now)

    def test_select_resolves_exact_attempt_and_rejects_ambiguous_artifact(self):
        run = backend.read_json(self.root / "backend-run.json")
        artifact = backend.read_json(self.root / "backend-artifact.json")
        jobs = backend.read_json(self.root / "backend-jobs.json")
        extra_attempt = artifact | {"id": 98, "name": artifact["name"][:-1] + "2"}
        with patch.object(publisher, "gh_json", side_effect=[run, artifact]) as gh:
            with patch.object(publisher, "gh_pages", side_effect=[jobs, [extra_attempt, artifact]]):
                self.assertEqual(publisher.select_attempt(42, 3, ("backend",)),
                                 {"backend": self.review["backend"]})
            self.assertTrue(gh.call_args_list[0].args[0].endswith("/runs/42/attempts/3"))
            self.assertTrue(gh.call_args_list[1].args[0].endswith("/artifacts/99"))
        with patch.object(publisher, "gh_json", return_value=run), \
                patch.object(publisher, "gh_pages", side_effect=[jobs, [artifact, artifact]]):
            with self.assertRaisesRegex(ValueError, "Expected exactly one artifact"):
                publisher.select_attempt(42, 3, ("backend",))

    def test_rejects_unqualified_optional_registry_and_off_map_destination(self):
        self.add_registry()
        self.change_metadata("registry", "artifact", expires_at=self.time(-1))
        with self.assertRaisesRegex(ValueError, "Artifact is expired"):
            self.prepare_backend("backend", "registry")
        review = self.backend_review("backend")
        mapping = backend.read_json(self.destinations)
        json_file(self.destinations, mapping | {"sales": "elsewhere.example.invalid/erp4us/sales"})
        with self.assertRaisesRegex(ValueError, "outside the canonical"):
            publisher.prepare(review | {"destinations_digest": self.digest(self.destinations)},
                              self.destinations, self.root, self.root / "verified")

    def test_registry_probe_fails_closed_on_collision_or_denied_lookup(self):
        _, handoff = self.prepare_backend("backend")
        image = handoff["images"][0]
        for status, stdout, stderr, expected in (
            (1, b"", b'Error: manifest unknown: manifest unknown', None),
            (1, b"", b'Error: denied: requested access to the resource is denied', "Skopeo failed"),
            (0, b"wrong bytes", b"", "tag collision"),
        ):
            result = subprocess.CompletedProcess("skopeo", status, stdout, stderr)
            with self.subTest(expected=expected), patch.object(publisher, "skopeo", return_value=result):
                if expected:
                    with self.assertRaisesRegex(ValueError, expected):
                        publisher.tag_present(image)
                else:
                    self.assertFalse(publisher.tag_present(image))

    def test_publish_requires_matching_evidence_and_all_readbacks(self):
        work, handoff = self.prepare_backend("backend")
        handoff_digest = self.digest(work / "handoff.json")
        evidence = self.root / "qualification"
        evidence.mkdir()
        reports = {}
        for image in handoff["images"]:
            report = evidence / f"{image['role']}.trivy.json"
            json_file(report, {"fixture": True})
            reports[report.name] = self.digest(report)
        qualification = evidence / "qualification.json"
        json_file(qualification, {"schema_version": 1, "handoff_digest": handoff_digest,
                                  "workflow_run": {}, "reports": reports})
        qualification_digest = self.digest(qualification)
        args = (work, handoff, handoff_digest, evidence, qualification_digest, self.output)
        with patch.object(publisher, "workflow_run", return_value={}), patch.object(publisher, "skopeo") as registry:
            with self.assertRaisesRegex(ValueError, "explicitly approved handoff"):
                publisher.publish(work, handoff, "sha256:" + "0" * 64, evidence, qualification_digest, self.output)
            registry.assert_not_called()
            report.write_text("changed")
            with self.assertRaisesRegex(ValueError, "Fresh scan reports"):
                publisher.publish(*args)
            registry.assert_not_called()
            json_file(report, {"fixture": True})
            with patch.object(publisher, "tag_present", side_effect=[False, ValueError("tag collision")]):
                with self.assertRaisesRegex(ValueError, "tag collision"):
                    publisher.publish(*args)
            registry.assert_not_called()
            with patch.object(publisher, "tag_present", return_value=True):
                registry.return_value = subprocess.CompletedProcess("skopeo", 0, b"{}", b"")
                with self.assertRaisesRegex(ValueError, "Registry readback mismatch"):
                    publisher.publish(*args)
            self.assertFalse(self.output.exists())
            with patch.object(publisher, "tag_present", return_value=True), \
                    patch.object(publisher, "readback", side_effect=lambda image: {
                        "reference": image["expected_reference"], "manifest_digest": image["manifest_digest"],
                        "config_digest": image["config_digest"],
                    }) as readback:
                registry.reset_mock()
                publisher.publish(*args)
                registry.assert_not_called()
                self.assertEqual(readback.call_count, 7)
                self.assertEqual(len(backend.read_json(self.output)["images"]), 7)


class RuntimeBuildInputsTest(unittest.TestCase):
    def test_source_comparison_includes_workspace_inputs_and_policy(self):
        with tempfile.TemporaryDirectory() as directory, chdir(directory):
            def commit(files):
                for name, value in files.items():
                    path = Path(name)
                    path.parent.mkdir(parents=True, exist_ok=True)
                    path.write_text(value)
                runtime_inputs.git("add", ".")
                runtime_inputs.git("-c", "user.name=Fixture", "-c", "user.email=fixture@example.invalid",
                                   "-c", "commit.gpgsign=false", "commit", "-qm", "Synthetic input")
                return runtime_inputs.git("rev-parse", "HEAD").decode().strip()

            runtime_inputs.git("init", "-q")
            context = "**\n!Cargo.lock\n!Cargo.toml\n!services/\n!crates/\n!third-party/\n"
            original = commit({
                ".dockerignore": context,
                "crates/transitive/src/lib.rs": "// transitive dependency",
                "crates/erp4us-messaging/src/lib.rs": "// retained SDK snapshot",
                "Cargo.lock": "locked crates",
                "Cargo.toml": "# workspace manifest",
                "services/diagnostics/Cargo.toml": "# role manifest",
                "services/sales/src/main.rs": "// isolated service source",
                "services/sales/Dockerfile": "FROM pinned-base\n",
                "third-party/patch/lib.rs": "// local patch",
                ".github/workflows/ci.yml": "# builder pin",
            })
            exclusions = "crates/erp4us-identity\ncrates/erp4us-messaging\n"
            narrowed = commit({".dockerignore": context + exclusions})
            self.assertIsNone(runtime_inputs.matching_build_inputs(original, narrowed))
            snapshot_only = commit({
                "crates/erp4us-identity/Cargo.toml": "# retained SDK snapshot",
                "crates/erp4us-messaging/src/lib.rs": "// changed retained SDK snapshot",
            })
            self.assertEqual(runtime_inputs.matching_build_inputs(narrowed, snapshot_only),
                             runtime_inputs.backend_build_inputs(narrowed))
            docs_only = commit({"docs/notes.md": "notes"})
            self.assertEqual(runtime_inputs.matching_build_inputs(snapshot_only, docs_only),
                             runtime_inputs.backend_build_inputs(snapshot_only))
            self.assertIsNone(runtime_inputs.matching_build_inputs(docs_only, original))
            previous = docs_only
            for path in ("services/sales/src/main.rs", "crates/transitive/src/lib.rs",
                         "Cargo.lock", "Cargo.toml", "services/diagnostics/Cargo.toml",
                         "services/sales/Dockerfile", ".github/actions/runtime-image/action.yml",
                         "third-party/patch/lib.rs", ".github/workflows/ci.yml"):
                selected = commit({path: "changed input"})
                with self.subTest(path=path):
                    self.assertIsNone(runtime_inputs.matching_build_inputs(previous, selected))
                previous = selected
            reintroduced = commit({".dockerignore": context + exclusions + "!crates/erp4us-messaging/src/**\n"})
            self.assertIsNone(runtime_inputs.backend_build_inputs(reintroduced))
            recipe_ignore = commit({".dockerignore": context + exclusions,
                                    "services/diagnostics/Dockerfile.dockerignore": "**\n"})
            self.assertIsNone(runtime_inputs.backend_build_inputs(recipe_ignore))
            unknown = commit({".dockerignore": "**\n!*/extra/**\n"})
            later = commit({"docs/notes.md": "more notes"})
            self.assertIsNone(runtime_inputs.matching_build_inputs(unknown, later))
            git_context = commit({".dockerignore": "**\n!.git/**\n"})
            self.assertIsNone(runtime_inputs.backend_build_inputs(git_context))
