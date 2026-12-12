"""Exercise Sales confirmation, dispatch persistence and relay in disposable dependencies."""
from contextlib import nullcontext
import os
import subprocess
from urllib.parse import parse_qsl, urlencode, urlsplit
from uuid import uuid4

from fixture_mongo import fixture_replica_set
from fixture_nats import fixture_jetstream


def main():
    cargo = ["cargo", "test", "--locked", "-p", "sales"]
    persistence = ("store::dispatch::persistence::tests::"
                   "mongo_commits_one_pending_dispatch_and_recovers_after_an_uncertain_insert")
    relay = ("store::dispatch::persistence::relay::tests::"
             "relay_keeps_pending_until_expected_ack_and_replays_after_restart")
    numbering = ("store::dispatch::persistence::tests::numbers::"
                 "mongo_allocates_scoped_order_numbers_atomically")
    tests = (numbering, persistence, relay)
    ignored = subprocess.check_output(
        [*cargo, "--", "--ignored", "--list"], text=True, timeout=120,
    ).splitlines()
    for test in tests:
        if f"{test}: test" not in ignored:
            raise RuntimeError(f"expected ignored Sales test not found: {test}")
    for test in tests:
        database = f"sales_dispatch_test_{uuid4().hex}"
        broker = fixture_jetstream() if test == relay else nullcontext()
        with broker as port, fixture_replica_set(database) as (uri, _, _):
            endpoint = urlsplit(uri)
            query = urlencode([*parse_qsl(endpoint.query), ("replicaSet", "fixture")])
            scoped = endpoint._replace(path=f"/{database}", query=query).geturl()
            env = dict(os.environ, SALES_DISPATCH_TEST_MONGO_URI=scoped)
            if port is not None:
                env["SALES_DISPATCH_TEST_NATS_PORT"] = port
            subprocess.run([*cargo, "--", "--ignored", "--exact", test], env=env, check=True, timeout=120)


if __name__ == "__main__":
    main()
