"""Start a pinned, empty JetStream fixture for loopback-only owner tests."""

from contextlib import contextmanager
import subprocess

from fixture_mongo import output


@contextmanager
def fixture_jetstream(config=None):
    image = output("docker", "compose", "--env-file", "tests/quality/compose.env",
                   "-f", "compose.yaml", "-f", "compose.delivery.yaml", "config", "--images", "nats")
    command = ["docker", "run", "-d", "--rm", "-p", "127.0.0.1::4222"]
    if config is not None:
        command.extend(("--mount", f"type=bind,source={config},target=/etc/nats/fixture.conf,readonly"))
    command.extend((image, "-js"))
    if config is not None:
        command.extend(("-c", "/etc/nats/fixture.conf"))
    nats = output(*command)
    try:
        host, port = output("docker", "port", nats, "4222/tcp").split(":")
        if host != "127.0.0.1" or not port.isdigit():
            raise RuntimeError("Test broker must be bound to loopback")
        yield port
    finally:
        subprocess.run(["docker", "stop", nats], stdout=subprocess.DEVNULL,
                       check=True, timeout=30)
