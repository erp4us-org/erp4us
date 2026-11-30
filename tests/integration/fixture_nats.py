"""Start a pinned, empty JetStream fixture for loopback-only owner tests."""

from contextlib import contextmanager
import subprocess

from fixture_mongo import output


@contextmanager
def fixture_jetstream():
    image = output("docker", "compose", "--env-file", "tests/quality/compose.env",
                   "-f", "compose.yaml", "-f", "compose.delivery.yaml", "config", "--images", "nats")
    nats = output("docker", "run", "-d", "--rm", "-p", "127.0.0.1::4222", image, "-js")
    try:
        host, port = output("docker", "port", nats, "4222/tcp").split(":")
        if host != "127.0.0.1" or not port.isdigit():
            raise RuntimeError("Test broker must be bound to loopback")
        yield port
    finally:
        subprocess.run(["docker", "stop", nats], stdout=subprocess.DEVNULL,
                       check=True, timeout=30)
