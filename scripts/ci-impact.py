"""Select the optional hosted Article benchmark from the tested PR diff."""

import sys


def classify(paths, same_repository):
    return same_repository and "tests/integration/article_baseline.py" in paths


def main():
    if sys.argv[1:] not in (["true"], ["false"]):
        sys.exit("Expected a boolean for same-repository impact")
    data = sys.stdin.buffer.read()
    if data and not data.endswith(b"\0"):
        raise ValueError("Expected NUL-terminated git diff paths")
    paths = data.decode(errors="surrogateescape").split("\0")[:-1]
    needed = classify(paths, sys.argv[1] == "true")
    print(f"article_baseline={str(needed).lower()}")


if __name__ == "__main__":
    main()
