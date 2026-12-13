"""Extract BuildKit's SBOM and provenance statements for one OCI runtime variant."""

import argparse
import hashlib
import json
import tarfile
from pathlib import Path


PREDICATES = {
    "https://spdx.dev/Document": "sbom.spdx.intoto.json",
    "https://slsa.dev/provenance/v0.2": "provenance.intoto.json",
    "https://slsa.dev/provenance/v1": "provenance.intoto.json",
}


def read_member(archive, name):
    member = archive.getmember(name)
    if not member.isfile():
        raise ValueError(f"{name} must be a regular archive member")
    with archive.extractfile(member) as stream:
        return stream.read()


def read_blob(archive, descriptor):
    digest = descriptor["digest"].removeprefix("sha256:")
    if descriptor["digest"] != f"sha256:{digest}" or len(digest) != 64 or any(
        char not in "0123456789abcdef" for char in digest
    ):
        raise ValueError(f"Invalid SHA-256 descriptor: {descriptor['digest']}")
    raw = read_member(archive, f"blobs/sha256/{digest}")
    if hashlib.sha256(raw).hexdigest() != digest:
        raise ValueError(f"OCI blob does not match {descriptor['digest']}")
    return json.loads(raw)


def read_index(archive):
    raw = read_member(archive, "index.json")
    index = json.loads(raw)
    index_digests = {f"sha256:{hashlib.sha256(raw).hexdigest()}"}
    # The OCI exporter wraps the image index in a descriptor carrying the image name.
    if len(index["manifests"]) == 1:
        named = index["manifests"][0]
        if named["mediaType"] == "application/vnd.oci.image.index.v1+json":
            index = read_blob(archive, named)
            index_digests.add(named["digest"])
    return index["manifests"], index_digests


def select_image(manifests, arch):
    images = [item for item in manifests
              if item.get("platform", {}).get("os") == "linux"
              and item["platform"].get("architecture") == arch]
    if len(images) != 1:
        raise ValueError(f"Expected exactly one linux/{arch} image")
    return images[0]


def extract_evidence(archive, arch):
    manifests, _ = read_index(archive)
    image = select_image(manifests, arch)
    read_blob(archive, image)
    digest = image["digest"]
    evidence = {}
    for item in manifests:
        annotations = item.get("annotations", {})
        if (annotations.get("vnd.docker.reference.type") != "attestation-manifest"
                or annotations.get("vnd.docker.reference.digest") != digest):
            continue
        for layer in read_blob(archive, item)["layers"]:
            if layer["mediaType"] != "application/vnd.in-toto+json":
                continue
            statement = read_blob(archive, layer)
            filename = PREDICATES.get(statement["predicateType"])
            if filename is None:
                continue
            subjects = statement["subject"]
            if not any(subject["digest"].get("sha256") == digest.removeprefix("sha256:")
                       for subject in subjects):
                raise ValueError(f"{filename} does not describe {digest}")
            if filename in evidence or not statement["predicate"]:
                raise ValueError(f"Duplicate or empty {filename}")
            evidence[filename] = statement
    if evidence.keys() != set(PREDICATES.values()):
        raise ValueError(f"Missing SBOM or provenance for {digest}")
    return digest, evidence


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("archive", type=Path)
    parser.add_argument("arch", choices=("amd64", "arm64"))
    parser.add_argument("output", type=Path)
    args = parser.parse_args()
    with tarfile.open(args.archive, "r:") as archive:
        digest, evidence = extract_evidence(archive, args.arch)
    args.output.mkdir()
    (args.output / "image-digest.txt").write_text(f"{digest}\n", encoding="utf-8")
    for filename, statement in evidence.items():
        (args.output / filename).write_text(json.dumps(statement, indent=2) + "\n", encoding="utf-8")


if __name__ == "__main__":
    main()
