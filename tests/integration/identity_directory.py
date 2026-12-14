"""Disposable Keycloak/Master Data directory proof; no public provider or admin login."""

import base64
import json
import os
from pathlib import Path
import secrets
import ssl
import sys
import time
from urllib.error import HTTPError, URLError
from urllib.parse import urlencode
from urllib.request import HTTPSHandler, ProxyHandler, Request, build_opener

from identity_fixture import DIRECTORY_READ, ORGANIZATION, OTHER_ORGANIZATION, OTHER_TENANT, TENANT


REALM = "erp4us-directory-proof"
ISSUER = f"https://keycloak:8443/realms/{REALM}"
OWNER = "http://master-data:8080"
AUDIENCE = "erp4us-master-data"
TOKEN_CLIENT = "test-token-client"
DIRECTORY_CLIENT = "directory-reader"
ADMIN = "10000000-0000-4000-8000-000000000001"
READER = "10000000-0000-4000-8000-000000000002"
DISABLED = "10000000-0000-4000-8000-000000000003"
MISSING = "10000000-0000-4000-8000-000000000004"
SIBLING = "10000000-0000-4000-8000-000000000005"
FOREIGN = "10000000-0000-4000-8000-000000000006"
UNBOUND = "10000000-0000-4000-8000-000000000007"
READER_ACTOR = "20000000-0000-4000-8000-000000000002"
READ = "master-data.article.read"


def write_json(path, value):
    path.write_text(json.dumps(value), encoding="utf-8")


def binding(actor, permissions, tenant=TENANT, organization=ORGANIZATION):
    return {"actor_id": actor, "grants": [
        {"tenant_id": tenant, "organization_id": organization, "permissions": permissions},
    ]}


def prepare(directory):
    os.umask(0o077)
    directory.mkdir()
    accounts = [
        (ADMIN, "avery", "Avery", "Admin", True),
        (READER, "robin", "Robin", "Example", True),
        (DISABLED, "leslie", "Leslie", "Disabled", False),
        (SIBLING, "sibling", "Sibling", "Company", True),
        (FOREIGN, "foreign", "Foreign", "Tenant", True),
        (UNBOUND, "unbound", "Unbound", "Account", True),
    ]
    passwords = {name: secrets.token_urlsafe(24) for _, name, _, _, _ in accounts}
    service_secret = secrets.token_urlsafe(32)
    users = [{
        "id": subject, "username": name, "firstName": first, "lastName": last,
        "email": f"{name}@example.invalid", "emailVerified": True, "enabled": enabled,
        "credentials": [{"type": "password", "value": passwords[name]}],
    } for subject, name, first, last, enabled in accounts]
    users.append({
        "username": f"service-account-{DIRECTORY_CLIENT}", "serviceAccountClientId": DIRECTORY_CLIENT,
        "enabled": True, "clientRoles": {"realm-management": ["view-users"]},
    })
    write_json(directory / "realm.json", {
        "realm": REALM, "enabled": True, "registrationAllowed": False,
        "clients": [
            {"clientId": DIRECTORY_CLIENT, "protocol": "openid-connect", "secret": service_secret,
             "serviceAccountsEnabled": True, "publicClient": False,
             # Built-in scope supplies the Keycloak 26.8 Admin REST API audience.
             "defaultClientScopes": ["roles", "kc-admin-api"],
             "standardFlowEnabled": False, "directAccessGrantsEnabled": False},
            # Only the disposable realm uses direct grants to get signed test bearers.
            {"clientId": TOKEN_CLIENT, "protocol": "openid-connect", "publicClient": True,
             "standardFlowEnabled": False, "directAccessGrantsEnabled": True,
             "protocolMappers": [{"name": "ERP audience", "protocol": "openid-connect",
                                  "protocolMapper": "oidc-audience-mapper",
                                  "config": {"included.custom.audience": AUDIENCE,
                                             "access.token.claim": "true", "id.token.claim": "false"}}]},
        ],
        "users": users,
    })
    write_json(directory / "policy.json", {"issuer": ISSUER, "audience": AUDIENCE, "principals": {
        ADMIN: binding(ADMIN, [DIRECTORY_READ]),
        READER: binding(READER_ACTOR, [READ]),
        DISABLED: binding(DISABLED, [READ]),
        MISSING: binding(MISSING, [READ]),
        SIBLING: binding(SIBLING, [READ], organization=OTHER_ORGANIZATION),
        FOREIGN: binding(FOREIGN, [READ], tenant=OTHER_TENANT),
    }})
    write_json(directory / "scope-names.json", [{
        "tenant_id": TENANT, "organization_id": ORGANIZATION,
        "tenant_name": "NovaMotion", "organization_name": "NovaMotion Automation",
    }])
    write_json(directory / "passwords.json", passwords)
    (directory / "directory-secret").write_text(service_secret, encoding="utf-8")


def keycloak_http(directory):
    tls = ssl.create_default_context(cafile=directory / "ca.crt")
    return build_opener(ProxyHandler({}), HTTPSHandler(context=tls))


def wait_jwks(directory):
    client = keycloak_http(directory)
    deadline = time.monotonic() + 150
    while time.monotonic() < deadline:
        try:
            with client.open(ISSUER + "/protocol/openid-connect/certs", timeout=3) as response:
                document = json.load(response)
                assert any(key.get("alg") == "RS256" and key.get("use") == "sig" for key in document["keys"])
                return document
        except (URLError, TimeoutError):
            time.sleep(1)
    raise RuntimeError("Disposable Keycloak did not become ready")


def owner_http(path, bearer, scope=(TENANT, ORGANIZATION)):
    headers = {"Authorization": f"Bearer {bearer}"}
    headers["X-Erp4us-Tenant"], headers["X-Erp4us-Organization"] = scope
    client = build_opener(ProxyHandler({}))
    try:
        response = client.open(Request(OWNER + path, headers=headers), timeout=12)
    except HTTPError as error:
        response = error
    with response:
        assert response.headers["Cache-Control"] == "no-store"
        body = response.read()
        return response.status, json.loads(body) if body else None


def issue_bearers(directory):
    client = keycloak_http(directory)
    passwords = json.loads((directory / "passwords.json").read_text(encoding="utf-8"))
    tokens = {}
    for login in ("avery", "robin", "unbound"):
        data = urlencode({"grant_type": "password", "client_id": TOKEN_CLIENT,
                          "username": login, "password": passwords[login]}).encode()
        with client.open(ISSUER + "/protocol/openid-connect/token", data=data, timeout=5) as response:
            tokens[login] = json.load(response)["access_token"]
    return tokens


def verify(directory):
    tokens = issue_bearers(directory)
    admin = tokens["avery"]
    path = "/v1/admin/identity/users"
    for denied in (tokens["robin"], tokens["unbound"]):
        assert owner_http(path, denied)[0] == 403
    for denied_scope in ((TENANT, OTHER_ORGANIZATION), (OTHER_TENANT, ORGANIZATION)):
        assert owner_http(path, admin, denied_scope)[0] == 403

    expected = [
        {"actor_id": ADMIN, "display_name": "Avery Admin", "account_status": "enabled",
         "permissions": [DIRECTORY_READ]},
        {"actor_id": DISABLED, "display_name": "Leslie Disabled", "account_status": "disabled",
         "permissions": [READ]},
        {"actor_id": MISSING, "account_status": "not_found", "permissions": [READ]},
        {"actor_id": READER_ACTOR, "display_name": "Robin Example", "account_status": "enabled",
         "permissions": [READ]},
    ]
    assert owner_http(path + "?limit=2", admin) == (
        200, {"items": expected[:2], "next_after": DISABLED},
    )
    assert owner_http(path + f"?limit=2&after={DISABLED}", admin) == (
        200, {"items": expected[2:], "next_after": None},
    )
    assert owner_http(path + "?q=rOBiN", admin) == (200, {"items": expected[3:], "next_after": None})
    for excluded in ("foreign", "sibling", "unbound", "example.invalid"):
        assert owner_http(path + "?q=" + excluded, admin) == (200, {"items": [], "next_after": None})

    assert owner_http("/v1/admin/identity/organizations", admin) == (200, {
        "items": [{"tenant_id": TENANT, "organization_id": ORGANIZATION,
                   "tenant_name": "NovaMotion", "organization_name": "NovaMotion Automation"}],
        "next_after": None,
    })
    payload = admin.split(".")[1]
    expiration = json.loads(base64.urlsafe_b64decode(payload + "=" * (-len(payload) % 4)))["exp"]
    assert owner_http("/v1/session/timing", admin) == (200, {
        "access_token_expires_at": expiration, "sso_idle": "unknown", "sso_max": "unknown",
        "client_idle": "unknown", "client_max": "unknown",
    })
    # Keep one signed test bearer in the disposable probe for the owner-outage assertion.
    (directory / "admin-bearer").write_text(admin, encoding="utf-8")
    print("Live Keycloak directory status, paging, redaction, scope denials and verified token expiry passed")


if __name__ == "__main__":
    os.umask(0o077)
    action, path = sys.argv[1:]
    directory = Path(path)
    if action == "prepare":
        prepare(directory)
    elif action == "jwks":
        print(json.dumps(wait_jwks(directory)))  # public verification keys only
    elif action == "verify":
        verify(directory)
    elif action == "outage":
        bearer = (directory / "admin-bearer").read_text(encoding="utf-8")
        status, _ = owner_http("/v1/admin/identity/users", bearer)
        assert status == 503
        print("Keycloak outage returned 503 without a partial directory")
    else:
        raise SystemExit("Expected prepare, jwks, verify or outage")
