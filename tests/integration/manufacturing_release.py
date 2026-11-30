"""Run Manufacturing owner persistence and relay proofs with disposable dependencies."""

from contextlib import nullcontext
import os
import subprocess
from urllib.parse import urlsplit
from uuid import uuid4

from fixture_mongo import fixture_replica_set
from fixture_nats import fixture_jetstream


def main():
    relay = ("run_release::completion::store::relay::tests::"
             "relay_keeps_pending_until_ack_and_recovers_duplicate_after_restart")
    tests = (
        "run_release::store::tests::mongo_serializes_release_and_recovers_the_original_instruction",
        "run_release::completion::store::tests::mongo_records_actuals_and_exact_pending_fact_together",
        "run_release::http::tests::mongo_http_reopens_original_release_and_completion",
        relay,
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
        broker = fixture_jetstream() if test == relay else nullcontext()
        with broker as port, fixture_replica_set(database) as (uri, _, _):
            scoped_uri = urlsplit(uri)._replace(path=f"/{database}").geturl()
            env = dict(os.environ, MANUFACTURING_RELEASE_TEST_MONGO_URI=scoped_uri)
            if port is not None:
                env["MANUFACTURING_COMPLETION_TEST_NATS_PORT"] = port
            subprocess.run(
                [*cargo, "--", "--ignored", "--exact", test], env=env, check=True, timeout=120,
            )


if __name__ == "__main__":
    main()
