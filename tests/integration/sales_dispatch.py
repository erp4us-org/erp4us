"""Exercise the Sales dispatch outbox on an authenticated disposable replica set."""
import os
import subprocess
from urllib.parse import parse_qsl, urlencode, urlsplit
from uuid import uuid4

from fixture_mongo import fixture_replica_set


def main():
    cargo = ["cargo", "test", "--locked", "-p", "sales"]
    test = ("store::dispatch::persistence::tests::"
            "mongo_commits_one_pending_dispatch_and_recovers_after_an_uncertain_insert")
    ignored = subprocess.check_output(
        [*cargo, "--", "--ignored", "--list"], text=True, timeout=120,
    ).splitlines()
    if f"{test}: test" not in ignored:
        raise RuntimeError(f"expected ignored Sales test not found: {test}")
    database = f"sales_dispatch_test_{uuid4().hex}"
    with fixture_replica_set(database) as (uri, _, _):
        endpoint = urlsplit(uri)
        query = urlencode([*parse_qsl(endpoint.query), ("replicaSet", "fixture")])
        scoped = endpoint._replace(path=f"/{database}", query=query).geturl()
        env = dict(os.environ, SALES_DISPATCH_TEST_MONGO_URI=scoped)
        subprocess.run([*cargo, "--", "--ignored", "--exact", test], env=env, check=True, timeout=120)


if __name__ == "__main__":
    main()
