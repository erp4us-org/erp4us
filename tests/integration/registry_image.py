"""Image-level workspace smoke with isolated synthetic HTTP counterparts."""

from contextlib import contextmanager
from http.client import HTTPConnection
from http.server import BaseHTTPRequestHandler, HTTPServer
import json
from pathlib import Path
import sys
from threading import Thread

import identity_fixture as identity


PORT, OWNER, PROVIDER = 18090, 18091, 18092
GOAL = "/v1/workspace/goals"
HEALTH = "/v1/admin/workspace-model-health"
ARTICLE = "/v1/articles:find-by-sku?sku=NM-1000"
EXACT = "Find article with SKU NM-1000"
PARAPHRASE = "Could you pull up SKU NM-1000 for me?"
RECORD = {"sku": "NM-1000", "name": "Synthetic Article"}
MODEL_TOKEN = "synthetic-loopback-only"


def prepare(directory):
    identity.DIRECTORY = directory / "issuer"
    identity.KEY = identity.DIRECTORY / "issuer-test.key"
    identity.initialize()
    files = directory / "registry"
    files.mkdir(mode=0o755)
    files.chmod(0o755)
    driver = directory / "driver"
    driver.mkdir()
    for role in ("synthetic-reader", "synthetic-platform"):
        (driver / role).write_text(identity.token(subject=role))
    jwks = identity.DIRECTORY / "issuer-jwks.json"
    policy = json.loads((identity.DIRECTORY / "identity-policy.json").read_text())
    policy["principals"] = {
        role: policy["principals"][role] for role in ("synthetic-reader", "synthetic-platform")
    }
    config = {"master_data": f"127.0.0.1:{OWNER}", "inventory": "127.0.0.1:18093"}
    model = {
        "scope": {"tenant": identity.TENANT, "organization": identity.ORGANIZATION},
        "egress": "loopback_no_upstream",
        "calls_per_minute": 2,
        "routes": {"fast": "fixture"},
        "profiles": {"fixture": {"capability": "text", "openai": {
            "endpoint": f"127.0.0.1:{PROVIDER}", "model": "synthetic-intent",
            "secret_file": "/fixture/model-token", "max_input_tokens": 1024,
        }}},
    }
    rendered = {
        "issuer-jwks.json": jwks.read_text(),
        "policy.json": json.dumps(policy),
        "approval.json": json.dumps({
            "publisherId": "synthetic:sdk-publisher",
            "bundleSha256": "2a1d0ad7b8ab85dd26e00d6f8123eedf2fedf7f39501bc9f2298a64be491e65f",
            "tenantId": identity.TENANT, "organizationId": identity.ORGANIZATION,
            "operatorActorId": identity.ACTOR,
        }),
        "deterministic.json": json.dumps(config),
        "model.json": json.dumps(config | {"model": model}),
        "invalid.json": json.dumps(config | {"master_data": "192.0.2.1:8080"}),
        "model-token": MODEL_TOKEN + "\n",
    }
    for filename, text in rendered.items():
        file = files / filename
        file.write_text(text)
        # UID 10001 in the candidate can read only the mounted synthetic inputs.
        file.chmod(0o444)


def bearer(role):
    return "Bearer " + (Path("/test") / ("synthetic-" + role)).read_text()


def request(path, status, *, method="GET", body=None, role="reader",
            tenant=identity.TENANT, organization=identity.ORGANIZATION):
    headers = {"X-Erp4us-Tenant": tenant, "X-Erp4us-Organization": organization,
               "Content-Type": "application/json"}
    if role:
        headers["Authorization"] = bearer(role)
    connection = HTTPConnection("127.0.0.1", PORT, timeout=10)
    try:
        connection.request(method, path, json.dumps(body) if body is not None else None, headers)
        response = connection.getresponse()
        data = response.read()
        assert response.status == status, (path, status, response.status)
        assert response.getheader("Cache-Control") == "no-store"
        return json.loads(data) if data and status < 400 else None
    finally:
        connection.close()


def goal(text=EXACT, *, status=200, allow_model=True, **scope):
    return request(GOAL, status, method="POST",
                   body={"text": text, "allow_model": allow_model}, **scope)


def clarify(reason, *, allow_model=True):
    assert goal(PARAPHRASE, allow_model=allow_model) == {"kind": "clarification", "reason": reason}


@contextmanager
def counterpart(port, method, response):
    seen = []

    class Fixture(BaseHTTPRequestHandler):
        def log_message(self, *_):
            pass

        def do_GET(self):
            self.exchange()

        def do_POST(self):
            self.exchange()

        def exchange(self):
            seen.append((self.command, self.path))
            assert self.command == method
            body = json.dumps(response(self)).encode()
            self.send_response(200)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)

    with HTTPServer(("127.0.0.1", port), Fixture) as server:
        thread = Thread(target=server.serve_forever)
        thread.start()
        try:
            yield seen
        finally:
            server.shutdown()
            thread.join()


def owner(request):
    assert request.path == ARTICLE
    assert request.headers["Authorization"] == bearer("reader")
    assert request.headers["X-Erp4us-Tenant"] == identity.TENANT
    assert request.headers["X-Erp4us-Organization"] == identity.ORGANIZATION
    return RECORD


def provider(request):
    assert request.path == "/v1/chat/completions"
    assert request.headers["Authorization"] == "Bearer " + MODEL_TOKEN
    payload = json.loads(request.rfile.read(int(request.headers["Content-Length"])))
    assert payload["model"] == "synthetic-intent"
    assert payload["max_completion_tokens"] == 128 and payload["stream"] is False
    prompt = payload["messages"][0]["content"]
    assert all(value not in prompt for value in (identity.TENANT, identity.ORGANIZATION, bearer("reader")))
    return {"choices": [{"index": 0, "finish_reason": "stop", "message": {
        "role": "assistant", "content": '{"intent":"article_sku","sku":"NM-1000"}',
    }}]}


def answer(source):
    return {"kind": "answer", "source": source, "evidence": ARTICLE, "data": RECORD}


def exercise(mode):
    request("/health/live", 204, role=None)
    if mode == "absent":
        goal(status=404)
        request(HEALTH, 404, role="platform")
        return

    with counterpart(OWNER, "GET", owner) as owner_calls:
        assert goal() == answer("deterministic")
        goal(status=401, role=None)
        goal(status=403, role="platform")
        goal(status=403, tenant=identity.OTHER_TENANT)
        goal(status=403, organization=identity.OTHER_ORGANIZATION)
        goal("x" * 2048, status=413)
        request(HEALTH, 403)
        assert owner_calls == [("GET", ARTICLE)]
        if mode == "model":
            assert request(HEALTH, 200, role="platform")["fast"] == "configured"
            clarify("model_unavailable")
            with counterpart(PROVIDER, "POST", provider) as provider_calls:
                clarify("model_disabled", allow_model=False)
                assert goal(PARAPHRASE) == answer("model")
                clarify("model_budget")
                assert provider_calls == [("POST", "/v1/chat/completions")]
            assert owner_calls == [("GET", ARTICLE)] * 2
        else:
            assert request(HEALTH, 200, role="platform")["fast"] == "disabled"
            clarify("model_disabled")
            assert owner_calls == [("GET", ARTICLE)]
    goal(status=503)


if __name__ == "__main__":
    if sys.argv[1] == "prepare":
        prepare(Path(sys.argv[2]))
    else:
        exercise(sys.argv[1])
        print(f"Registry image: {sys.argv[1]} checks passed")
