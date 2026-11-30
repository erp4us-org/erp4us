"""Run the Manufacturing owner persistence proofs in separate disposable databases."""

import os
import subprocess
from urllib.parse import urlsplit
from uuid import uuid4

from fixture_mongo import fixture_replica_set


def main():
    tests = (
        "run_release::store::tests::mongo_serializes_release_and_recovers_the_original_instruction",
        "run_release::completion::store::tests::mongo_records_actuals_and_exact_pending_fact_together",
        "run_release::http::tests::mongo_http_reopens_original_release_and_completion",
    )
    cargo = ["cargo", "test", "--locked", "-p", "manufacturing"]
    ignored = subprocess.check_output(
        [*cargo, "--", "--ignored", "--list"], text=True, timeout=120,
    ).splitlines()
    for test in tests:
        if f"{test}: test" not in ignored:
            raise RuntimeError(f"expected ignored Manufacturing test not found: {test}")
    for test in tests:
        database = f"manufacturing_release_test_{uuid4().hex}"
        with fixture_replica_set(database) as (uri, _, _):
            scoped_uri = urlsplit(uri)._replace(path=f"/{database}").geturl()
            env = dict(os.environ, MANUFACTURING_RELEASE_TEST_MONGO_URI=scoped_uri)
            subprocess.run(
                [*cargo, "--", "--ignored", "--exact", test], env=env, check=True, timeout=120,
            )


if __name__ == "__main__":
    main()
