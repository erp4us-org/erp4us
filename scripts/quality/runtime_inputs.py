"""Conservative source identity for the standard amd64 Backend Docker builds."""

import hashlib
import re
import subprocess


# A root not tracked by Git (for example .git) cannot be proven by a tree hash.
CONTEXT_ROOTS = {"Cargo.toml", "Cargo.lock", "rust-toolchain.toml", "compose.yaml",
                 "third-party", "infrastructure", "crates", "services"}


def git(*args):
    return subprocess.check_output(["git", *args])


def backend_build_inputs(commit):
    """Include every tree that can enter COPY . ., plus the CI build recipes.

    The Dockerfiles build from the workspace root: workspace manifests, the
    lockfile, transitive path crates and the local patch are all inputs. Hashing
    whole top-level trees can cause a needless rebuild, but avoids assuming
    that Cargo is the only reader of those files.
    """
    if not git("ls-tree", commit, "--", ".dockerignore"):
        return None
    ignore = git("show", f"{commit}:.dockerignore").decode(errors="replace").splitlines()
    if not ignore or ignore[0] != "**":
        return None
    recipes = git("ls-tree", "-r", "--name-only", "-z", commit, "--", "services").split(b"\0")
    if any(path.endswith(b"/Dockerfile.dockerignore") for path in recipes):
        return None
    paths = {".dockerignore", ".gitattributes", ".github", "scripts/quality",
             "scripts/install-dependency-scanner.sh"}
    for line in ignore[1:]:
        if not line or line.startswith("#"):
            continue
        # This repository only re-includes literal paths and their subtrees.
        # An unfamiliar Docker pattern disables reuse until it is reviewed.
        if not re.fullmatch(r"![A-Za-z0-9_.-]+(?:/[A-Za-z0-9_.-]+)*(?:/|/\*\*)?", line):
            return None
        components = line[1:].rstrip("/").split("/")
        if components[0] not in CONTEXT_ROOTS or "." in components or ".." in components:
            return None
        paths.add(components[0])
    tree = git("ls-tree", "-z", commit, "--", *sorted(paths))
    return "sha256:" + hashlib.sha256(tree).hexdigest()


def matching_build_inputs(previous, selected):
    # Resolve exact commits, and never reuse from an unrelated or newer branch.
    if subprocess.run(["git", "merge-base", "--is-ancestor", previous, selected], check=False).returncode:
        return None
    previous_inputs = backend_build_inputs(previous)
    if previous_inputs is not None and previous_inputs == backend_build_inputs(selected):
        return previous_inputs
    return None
