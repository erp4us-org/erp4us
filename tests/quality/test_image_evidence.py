import importlib.util
import io
import json
import tarfile
import unittest
from hashlib import sha256
from pathlib import Path


SCRIPT = Path(__file__).resolve().parents[2] / "scripts/quality/image_evidence.py"
SPEC = importlib.util.spec_from_file_location("image_evidence", SCRIPT)
evidence = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(evidence)


def build_archive(*, omit_sbom=False, wrong_subject=False, arch="arm64", config=None):
    buffer = io.BytesIO()
    with tarfile.open(fileobj=buffer, mode="w") as archive:
        def add(name, raw):
            member = tarfile.TarInfo(name)
            member.size = len(raw)
            archive.addfile(member, io.BytesIO(raw))

        def blob(document, media_type="application/vnd.oci.image.manifest.v1+json"):
            raw = json.dumps(document).encode()
            digest = sha256(raw).hexdigest()
            add(f"blobs/sha256/{digest}", raw)
            return {"digest": f"sha256:{digest}", "mediaType": media_type, "size": len(raw)}

        manifest = {"schemaVersion": 2, "layers": []}
        if config is not None:
            manifest["config"] = blob(config, "application/vnd.oci.image.config.v1+json")
        image = blob(manifest)
        image["platform"] = {"os": "linux", "architecture": arch}
        digest = image["digest"]
        predicates = ["https://slsa.dev/provenance/v1"]
        if not omit_sbom:
            predicates.append("https://spdx.dev/Document")
        subject = {"sha256": "0" * 64 if wrong_subject else digest.removeprefix("sha256:")}
        layers = [
            blob({"predicateType": kind, "predicate": {"fixture": True},
                  "subject": [{"digest": subject}]}, "application/vnd.in-toto+json")
            for kind in predicates
        ]
        attestations = blob({"layers": layers})
        attestations["annotations"] = {
            "vnd.docker.reference.type": "attestation-manifest",
            "vnd.docker.reference.digest": digest,
        }
        index = blob({"manifests": [image, attestations]}, "application/vnd.oci.image.index.v1+json")
        add("index.json", json.dumps({"manifests": [index]}).encode())
    return io.BytesIO(buffer.getvalue()), digest


class ImageEvidenceTest(unittest.TestCase):
    def test_extracts_sbom_and_provenance_for_native_manifest(self):
        blob, expected_digest = build_archive()
        with tarfile.open(fileobj=blob) as archive:
            digest, statements = evidence.extract_evidence(archive, "arm64")
            self.assertEqual(digest, expected_digest)
            self.assertEqual(set(statements), {"sbom.spdx.intoto.json", "provenance.intoto.json"})
            with self.assertRaisesRegex(ValueError, "exactly one linux/amd64 image"):
                evidence.extract_evidence(archive, "amd64")

    def test_rejects_missing_or_mismatched_evidence(self):
        for fixture, error in (({"omit_sbom": True}, "Missing SBOM"),
                               ({"wrong_subject": True}, "does not describe")):
            with self.subTest(fixture=fixture):
                blob, _ = build_archive(**fixture)
                with tarfile.open(fileobj=blob) as archive, self.assertRaisesRegex(ValueError, error):
                    evidence.extract_evidence(archive, "arm64")
