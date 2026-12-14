"""Provision an isolated, real S3-compatible object store (Garage) for integration tests.

The image is digest pinned. The store runs as one local container with a private
bucket and a random fixture key. `Store` also reads objects through its own small
SigV4 client, so tests can verify what the service stored without using the
service's S3 library.
"""
from contextlib import contextmanager
from datetime import datetime, timezone
from hashlib import sha256
import hmac
from http.client import HTTPConnection
import re
import secrets
import socket
import subprocess
from tempfile import TemporaryDirectory
from time import monotonic, sleep
from pathlib import Path
from urllib.parse import quote
from xml.etree import ElementTree

IMAGE = "dxflrs/garage@sha256:a5706cf1f3d7b349ac5133ec59ad8181b709270b75e5f2fa7b3e1a5c07d67137"
REGION = "garage"
CONFIG = """metadata_dir = "/tmp/meta"
data_dir = "/tmp/data"
db_engine = "sqlite"
replication_factor = 1
rpc_bind_addr = "127.0.0.1:3901"
rpc_public_addr = "127.0.0.1:3901"
rpc_secret = "{rpc}"

[s3_api]
s3_region = "{region}"
api_bind_addr = "0.0.0.0:3900"
"""


def run(*args, **kwargs):
    return subprocess.check_output(args, text=True, timeout=120, stderr=subprocess.STDOUT, **kwargs).strip()


def free_port():
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        return sock.getsockname()[1]


class Store:
    def __init__(self, container, port, bucket, access_key, secret_key):
        self.container, self.port, self.bucket = container, port, bucket
        self.access_key, self.secret_key = access_key, secret_key
        self.endpoint = f"http://127.0.0.1:{port}"

    def _signed(self, method, path, query="", body=b""):
        now = datetime.now(timezone.utc)
        stamp, day = now.strftime("%Y%m%dT%H%M%SZ"), now.strftime("%Y%m%d")
        host = f"127.0.0.1:{self.port}"
        empty = sha256(body).hexdigest()
        headers = {"host": host, "x-amz-content-sha256": empty, "x-amz-date": stamp}
        signed = ";".join(sorted(headers))
        canonical = "\n".join([
            method, quote(path, safe="/"), query,
            "".join(f"{k}:{headers[k]}\n" for k in sorted(headers)), signed, empty])
        scope = f"{day}/{REGION}/s3/aws4_request"
        to_sign = "\n".join(["AWS4-HMAC-SHA256", stamp, scope, sha256(canonical.encode()).hexdigest()])
        key = ("AWS4" + self.secret_key).encode()
        for part in (day, REGION, "s3", "aws4_request"):
            key = hmac.new(key, part.encode(), sha256).digest()
        signature = hmac.new(key, to_sign.encode(), sha256).hexdigest()
        headers["authorization"] = (f"AWS4-HMAC-SHA256 Credential={self.access_key}/{scope}, "
                                    f"SignedHeaders={signed}, Signature={signature}")
        connection = HTTPConnection("127.0.0.1", self.port, timeout=15)
        target = quote(path, safe="/") + (f"?{query}" if query else "")
        connection.request(method, target, body or None, headers)
        response = connection.getresponse()
        data = response.read()
        connection.close()
        return response.status, data

    def keys(self, prefix=""):
        found, token = [], None
        while True:
            query = "list-type=2&prefix=" + quote(prefix, safe="")
            if token:
                query = f"continuation-token={quote(token, safe='')}&" + query
            status, data = self._signed("GET", f"/{self.bucket}", query)
            assert status == 200, (status, data)
            root = ElementTree.fromstring(data)
            ns = {"s": root.tag.split("}")[0].strip("{")}
            found += [node.text for node in root.findall("s:Contents/s:Key", ns)]
            more = root.find("s:NextContinuationToken", ns)
            if more is None:
                return sorted(found)
            token = more.text

    def get(self, key):
        status, data = self._signed("GET", f"/{self.bucket}/{key}")
        return data if status == 200 else None

    def put(self, key, data):
        status, body = self._signed("PUT", f"/{self.bucket}/{key}", body=data)
        assert status == 200, (status, body)

    def stop(self):
        run("docker", "stop", "-t", "1", self.container)

    def start(self):
        run("docker", "start", self.container)
        self._wait()

    def _wait(self):
        deadline = monotonic() + 30
        while monotonic() < deadline:
            try:
                self.keys()
                return
            except (AssertionError, OSError):
                sleep(0.3)
        raise RuntimeError("fixture object store did not become ready")


@contextmanager
def fixture_s3(bucket="article-images"):
    """Yield a running `Store`; the container and its data are removed afterwards."""
    access_key = "GK" + secrets.token_hex(12)
    secret_key = secrets.token_hex(32)
    port = free_port()
    with TemporaryDirectory() as directory:
        config = Path(directory) / "garage.toml"
        config.write_text(CONFIG.format(rpc=secrets.token_hex(32), region=REGION))
        config.chmod(0o644)
        run("docker", "pull", "--quiet", IMAGE)
        container = run("docker", "create", "-p", f"127.0.0.1:{port}:3900", IMAGE)
        try:
            # The disposable daemon need not be allowed to mount host paths.
            run("docker", "cp", str(config), f"{container}:/etc/garage.toml")
            run("docker", "start", container)
            store = Store(container, port, bucket, access_key, secret_key)
            garage = ["docker", "exec", container, "/garage"]
            deadline = monotonic() + 30
            while True:
                try:
                    node = run(*garage, "node", "id", "-q").splitlines()[-1].split("@")[0]
                    break
                except subprocess.CalledProcessError:
                    assert monotonic() < deadline, "garage did not start"
                    sleep(0.3)
            assert re.fullmatch(r"[0-9a-f]{64}", node), node
            run(*garage, "layout", "assign", "-z", "dc1", "-c", "1G", node)
            run(*garage, "layout", "apply", "--version", "1")
            run(*garage, "bucket", "create", bucket)
            run(*garage, "key", "import", "--yes", "-n", "erp4us-fixture", access_key, secret_key)
            run(*garage, "bucket", "allow", "--read", "--write", "--owner", bucket, "--key", "erp4us-fixture")
            store._wait()
            yield store
        finally:
            subprocess.run(["docker", "rm", "-fv", container], check=False, stdout=subprocess.DEVNULL)
