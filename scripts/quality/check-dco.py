#!/usr/bin/env python3
"""Check DCO trailers for all non-merge commits introduced by a branch."""
import subprocess
import sys


def git(*args):
    return subprocess.check_output(["git", *args], text=True, encoding="utf-8")


def main():
    if len(sys.argv) != 3:
        print("Usage: check-dco.py BASE HEAD", file=sys.stderr)
        return 2
    base, head = sys.argv[1:]
    try:
        for ref in (base, head):
            git("rev-parse", "--verify", "--end-of-options", ref + "^{commit}")
        commits = git("rev-list", "--no-merges", base + ".." + head, "--").splitlines()
        failures = []
        for sha in commits:
            name, email, body = git("show", "-s", "--format=%an%x00%ae%x00%B", sha).split("\0", 2)
            trailers = subprocess.check_output(
                ["git", "interpret-trailers", "--parse"], input=body,
                text=True, encoding="utf-8",
            )
            expected = f"{name} <{email}>"
            if not any(
                key.lower() == "signed-off-by" and value.strip() == expected
                for key, sep, value in (line.partition(":") for line in trailers.splitlines())
                if sep
            ):
                failures.append(sha)
        for sha in failures:
            print(f"Missing author DCO sign-off: {sha}", file=sys.stderr)
        print(f"DCO: {len(commits) - len(failures)}/{len(commits)} contribution commits passed")
        return int(bool(failures))
    except (subprocess.CalledProcessError, ValueError, OSError) as exc:
        print(f"DCO check could not run: {exc}", file=sys.stderr)
        return 2


if __name__ == "__main__":
    sys.exit(main())
