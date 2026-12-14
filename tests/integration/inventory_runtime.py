"""Verify Inventory startup and HTTP health using the existing Mongo fixture."""
from contextlib import closing
import json
from http.client import HTTPConnection
from pathlib import Path
import signal
import socket
import subprocess
from tempfile import TemporaryDirectory

import identity_fixture as identity
from inventory_stock_threshold import inventory_http


def health(port, kind, expected):
    with closing(HTTPConnection("127.0.0.1", port, timeout=3)) as client:
        client.request("GET", f"/health/{kind}")
        response = client.getresponse()
        assert response.status == expected, (kind, response.status, expected)
        assert response.getheader("Cache-Control") == "no-store"
        data = response.read()
        if expected >= 400:
            assert response.getheader("Content-Type") == "application/problem+json"
            assert set(json.loads(data)) == {"type", "title", "status"}
        else:
            assert data == b""


def prove_runtime(inventory, env):
    with TemporaryDirectory() as directory:
        identity.DIRECTORY = Path(directory) / "identity"
        identity.KEY = identity.DIRECTORY / "issuer-test.key"
        identity.AUDIENCE = "erp4us-inventory-runtime-test"
        identity.initialize()
        env = env | {
            "ERP4US_IDENTITY_POLICY": str(identity.DIRECTORY / "identity-policy.json"),
            "ERP4US_ISSUER_JWKS": str(identity.DIRECTORY / "issuer-jwks.json"),
        }
        broken = subprocess.run(
            [inventory, "serve"], timeout=8, capture_output=True, text=True,
            env=env | {"INVENTORY_MONGO_URI": "bad://synthetic-uri-marker@localhost"},
        )
        assert broken.returncode == 1
        assert "invalid MongoDB client configuration" in broken.stderr
        assert "synthetic-uri-marker" not in broken.stdout + broken.stderr

        with inventory_http(inventory, env, shutdown_signal=signal.SIGTERM) as port:
            health(port, "live", 204)
            health(port, "ready", 204)

        # A listener that never replies to Mongo's handshake keeps the driver's
        # server-selection wait longer than the HTTP readiness deadline.
        with socket.socket() as stalled:
            stalled.bind(("127.0.0.1", 0))
            stalled.listen()
            mongo_port = stalled.getsockname()[1]
            uri = f"mongodb://127.0.0.1:{mongo_port}/?serverSelectionTimeoutMS=10000"
            with inventory_http(
                inventory, env | {"INVENTORY_MONGO_URI": uri}, shutdown_signal=signal.SIGINT,
            ) as port:
                health(port, "ready", 503)
                health(port, "live", 204)
    print("Inventory startup redaction, bounded readiness, liveness and signal shutdown passed")
