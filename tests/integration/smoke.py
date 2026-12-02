import json
from concurrent.futures import ThreadPoolExecutor
import os
import subprocess
import sys
from tempfile import TemporaryFile
import time
from urllib.error import HTTPError, URLError
from urllib.request import Request, urlopen
from pathlib import Path
from uuid import UUID, uuid4
from identity_fixture import (ACTOR, EXTERNAL_ORGANIZATION, ORGANIZATION, OTHER_ORGANIZATION,
                              OTHER_TENANT, TENANT, token)


env = dict(line.split("=", 1) for line in Path(os.getenv("ERP4US_TEST_ENV_FILE", ".env")).read_text().splitlines()
           if line.strip() and not line.lstrip().startswith("#"))
base = f"http://127.0.0.1:{os.getenv('ERP4US_PORT', env.get('ERP4US_PORT', '8080'))}"
DEFAULT_BEARER = object()


def request(path, data=None, bearer=DEFAULT_BEARER, scope=(TENANT, ORGANIZATION), *, origin=base, timeout=7):
    headers = {"Accept": "application/json"}
    if bearer is DEFAULT_BEARER:
        bearer = token()
    if bearer is not None:
        headers["Authorization"] = f"Bearer {bearer}"
    if scope is not None:
        headers["X-Erp4us-Tenant"], headers["X-Erp4us-Organization"] = scope
    if data is not None:
        headers["Content-Type"] = "application/json"
    req = Request(origin + path, data=data, headers=headers)
    try:
        response = urlopen(req, timeout=timeout)
    except HTTPError as exc:
        response = exc
    with response:
        body = response.read()
        return response.status, response.headers, json.loads(body) if body else None


def wait_until_ready(origin=base):
    deadline = time.monotonic() + 60
    while time.monotonic() < deadline:
        try:
            if request("/health/ready", bearer=None, origin=origin)[0] == 204:
                return
        except (URLError, TimeoutError, ConnectionError):
            pass
        time.sleep(1)
    raise RuntimeError(f"Master Data at {origin} did not become ready")


def mongo_tool(project, tool, *args):
    return [
        *project, "exec", "-T", "mongo", "sh", "-ec",
        'tool=$1; shift; exec "$tool" --username "$MONGO_INITDB_ROOT_USERNAME" '
        '--password "$MONGO_INITDB_ROOT_PASSWORD" '
        '--authenticationDatabase admin "$@"', "mongo-tool", tool, *args,
    ]


def mongo_eval(compose, code, *, process_env=None):
    command = mongo_tool(
        compose, "mongosh", "--quiet", "--norc",
        "mongodb://mongo:27017/master_data?replicaSet=erp4us", "--eval", code,
    )
    return json.loads(subprocess.check_output(command, text=True, env=process_env))


def verify_outbox(compose, article, traceparent):
    events = mongo_eval(
        compose, f"print(JSON.stringify(db.outbox.find({{'payload.articleId': "
        f"{json.dumps(article['id'])}}}, {{_id: 0}}).toArray()))",
    )
    assert len(events) == 1
    event = events[0]
    event.pop("publishedAt", None)
    assert str(UUID(event["messageId"])) == event["messageId"]
    assert event == {
        "messageId": event["messageId"],
        "messageType": f"v1.business.{article['tenant_id']}.master-data.event.article.registered.v1",
        "protocolVersion": "1.0.0",
        "schemaVersion": "1.0.0",
        "serviceVersion": "0.2.0",
        "timestamp": article["created_at"],
        "tenantId": article["tenant_id"],
        "organizationId": article["organization_id"],
        "actor": {"kind": "user", "id": article["created_by"]},
        "correlationId": event["messageId"],
        "traceparent": traceparent,
        "sourceService": "erp4us.master-data",
        "payload": {"articleId": article["id"], "revision": article["revision"]},
    }

    sku = f"ROLLBACK-{uuid4().hex[:16].upper()}"
    payload = json.dumps({"sku": sku, "name": "Rollback probe"}).encode()
    before = mongo_eval(compose, "print(db.outbox.countDocuments({}))")
    validator = mongo_eval(
        compose, "print(JSON.stringify(db.getCollectionInfos({name: 'outbox'})[0]"
        ".options.validator || {}))",
    )
    try:
        configure_outbox_validator(compose, {"messageId": {"$exists": False}})
        assert request("/v1/articles:register", payload)[0] == 503
        assert mongo_eval(
            compose, f"print(db.articles.countDocuments({{sku: {json.dumps(sku)}}}))",
        ) == 0
        assert mongo_eval(compose, "print(db.outbox.countDocuments({}))") == before
    finally:
        configure_outbox_validator(compose, validator)
    status, _, created = request("/v1/articles:register", payload)
    assert status == 201
    assert mongo_eval(
        compose, f"print(db.outbox.countDocuments({{'payload.articleId': {json.dumps(created['id'])}}}))",
    ) == 1
    print("Master Data transactional outbox passed")


def configure_outbox_validator(compose, validator):
    if mongo_eval(compose, "print(db.runCommand({collMod: 'outbox', "
                  f"validator: {json.dumps(validator)}}}).ok)") != 1:
        raise RuntimeError("Could not configure the outbox validator")


def verify_units(compose):
    path = "/v1/units:register"
    payload = json.dumps({"code": f"EA-{uuid4().hex[:12].upper()}"}).encode()
    assert request(path, payload, bearer=None)[0] == 401
    reader = token(subject="synthetic-reader")
    assert request(path, payload, bearer=reader)[0] == 403
    assert request(path, b'{"code":"kg"}')[0] == 422
    assert request(path, b'{"code":"KG","tenant_id":"other"}')[0] == 422
    status, headers, unit = request(path, payload)
    assert status == 201 and unit["code"] == json.loads(payload)["code"]
    assert unit["schema_version"] == unit["revision"] == 1
    location = f"/v1/units/{unit['id']}"
    assert headers["Location"] == location
    assert request(location, bearer=None)[0] == 401
    assert request(location, bearer=reader)[0] == 403
    assert request(location)[2] == unit
    assert request(path, payload)[0] == 409
    # Fixture rows exercise both database scope filters.
    for scope_field in ("tenant_id", "organization_id"):
        other_id = str(uuid4())
        fixture = {**unit, "_id": other_id, scope_field: str(uuid4())}
        del fixture["id"]
        try:
            assert mongo_eval(compose, f"print(db.units.insertOne({json.dumps(fixture)}).acknowledged)")
            assert request(f"/v1/units/{other_id}")[0] == 404
        finally:
            mongo_eval(compose, f"print(db.units.deleteOne({{_id: {json.dumps(other_id)}}}).deletedCount)")
    print("Master Data unit registration and scope checks passed")


def verify_restore(compose, path, article, payload):
    target = [*compose, "-p", f"erp4us-restore-{uuid4().hex}"]
    port = os.getenv("ERP4US_RESTORE_PORT", "8081")
    config = json.loads(subprocess.check_output([*compose, "config", "--format", "json"], text=True))
    image = config["services"]["master-data"]["image"]
    target_env = {**os.environ, "ERP4US_PORT": port, "ERP4US_MASTER_DATA_IMAGE": image}

    count_articles = "print(db.articles.countDocuments({}))"
    snapshot_count = mongo_eval(compose, count_articles)
    with TemporaryFile() as archive:
        backup_started = time.monotonic()
        subprocess.run(
            mongo_tool(compose, "mongodump", "--db", "master_data", "--archive"),
            stdout=archive, check=True,
        )
        backup_seconds = time.monotonic() - backup_started
        archive.seek(0)
        recovery_started = time.monotonic()
        try:
            subprocess.run(
                [*target, "up", "--wait", "--wait-timeout", "90", "mongo", "mongo-init"],
                env=target_env, check=True,
            )
            restore = mongo_tool(target, "mongorestore", "--archive", "--stopOnError",
                                 "--nsInclude=master_data.*")
            assert mongo_eval(target, count_articles, process_env=target_env) == 0
            corrupt = subprocess.run(
                restore, input=b"invalid archive header", stderr=subprocess.PIPE, env=target_env,
            )
            assert corrupt.returncode != 0 and b"does not appear to be a mongodump archive" in corrupt.stderr
            assert mongo_eval(target, count_articles, process_env=target_env) == 0
            subprocess.run(
                restore, stdin=archive, env=target_env, check=True,
            )
            subprocess.run(
                [*target, "up", "--no-build", "--pull", "never", "-d", "master-data"],
                env=target_env, check=True,
            )
            origin = f"http://127.0.0.1:{port}"
            wait_until_ready(origin)
            status, _, restored = request(path, origin=origin)
            assert status == 200 and restored == article
            assert request("/v1/articles:register", payload, origin=origin)[0] == 409
            assert mongo_eval(target, count_articles, process_env=target_env) == snapshot_count
            assert mongo_eval(compose, count_articles) == snapshot_count
            assert request(path)[2] == article
            recovery_seconds = time.monotonic() - recovery_started
            print(f"Master Data recovery passed: invalid archive rejected; {snapshot_count} articles "
                  f"in source and target; backup {backup_seconds:.1f}s, rehearsal {recovery_seconds:.1f}s")
        finally:
            subprocess.run([*target, "down", "-v"], env=target_env, check=True)


def verify_rename(path, original, writer, reader):
    editor = token(subject="synthetic-editor")
    endpoint = f"{path}/rename"
    revision = original["revision"]

    def rename(name, bearer, scope=(TENANT, ORGANIZATION), target=endpoint):
        body = json.dumps({"name": name, "expectedRevision": revision}).encode()
        return request(target, body, bearer, scope)

    while revision < 4:
        status, _, original = rename(f"Preparation {revision}", writer)
        assert status == 200 and original["revision"] == revision + 1
        revision += 1
    assert request(path, bearer=writer)[2] == original
    assert request(path, bearer=editor)[2] == original
    assert rename("Read only", reader)[0] == 403
    absent = rename("Missing", editor, target=f"/v1/articles/{uuid4()}/rename")
    assert absent[0] == 404
    for scope in ((TENANT, OTHER_ORGANIZATION), (OTHER_TENANT, EXTERNAL_ORGANIZATION)):
        denied = rename("Foreign", editor, scope=scope)
        assert (denied[0], denied[2]) == (absent[0], absent[2])
    with ThreadPoolExecutor(max_workers=2) as pool:
        results = [pool.submit(rename, name, bearer) for name, bearer in
                   (("Edited bracket A", writer), ("Edited bracket B", editor))]
        results = [result.result() for result in results]
    assert sorted(result[0] for result in results) == [200, 409]
    winner = next(body for status, _, body in results if status == 200)
    assert winner["name"] in ("Edited bracket A", "Edited bracket B")
    assert winner == {**original, "name": winner["name"], "revision": revision + 1}
    assert rename(winner["name"], editor)[0] == 409
    assert request(path, bearer=reader)[2] == winner


def verify_supplier_catalog(original, writer, reader, foreign_article_ids):
    steward = token(subject="synthetic-catalog-steward")
    endpoint = "/v1/supplier-catalog"

    def create(path, body, bearer=writer, scope=(TENANT, ORGANIZATION)):
        status, _, record = request(path, json.dumps(body).encode(), bearer, scope)
        assert status == 201
        return record["id"]

    def import_bindings(*bindings, bearer=steward, scope=(TENANT, ORGANIZATION)):
        return request(f"{endpoint}:import", json.dumps({"bindings": bindings}).encode(), bearer, scope)

    def find(supplier, value="77", scope=(TENANT, ORGANIZATION), *, bearer=steward):
        return request(f"{endpoint}?supplierId={supplier}&value={value}", bearer=bearer, scope=scope)

    suffix = uuid4().hex[:12].upper()
    a, b, customer = [
        create("/v1/partners:register",
               {"code": f"{label}-{suffix}", "name": label, "roles": [role]})
        for label, role in (("SUPA", "supplier"), ("SUPB", "supplier"), ("CUSTOMER", "customer"))
    ]
    foreign_supplier = create(
        "/v1/partners:register",
        {"code": f"SUPFOREIGN-{suffix}", "name": "Foreign supplier", "roles": ["supplier"]},
        bearer=token(subject="synthetic-foreign-supplier-writer"),
        scope=(TENANT, OTHER_ORGANIZATION),
    )
    other = create("/v1/articles:register", {"sku": f"PLATE-{suffix}", "name": "Steel plate"})
    first = {"supplierId": a, "value": "77", "articleId": original["id"]}
    second = {"supplierId": b, "value": "77", "articleId": other}
    leading_zero = {**first, "value": "077", "articleId": other}
    fresh = {**first, "value": "55"}
    assert import_bindings(first, bearer=reader)[0] == 403
    assert import_bindings(first, {**first, "articleId": other})[0] == 409
    assert find(a)[0] == 404
    assert import_bindings(first, second, leading_zero)[0] == 204
    assert find(a, bearer=reader)[0] == 403
    assert import_bindings(second, leading_zero, first, first)[0] == 204
    assert import_bindings(fresh, {**first, "articleId": other})[0] == 409
    assert find(a, "55")[0] == 404
    assert import_bindings(fresh, {**first, "supplierId": customer})[0] == 404
    assert import_bindings(fresh, {**first, "supplierId": foreign_supplier})[0] == 404
    for foreign_article_id in foreign_article_ids:
        assert import_bindings(fresh, {**first, "articleId": foreign_article_id})[0] == 404
    assert import_bindings(fresh, {**first, "articleId": str(uuid4())})[0] == 404
    assert find(a, "55")[0] == 404
    assert find(a)[2] == {"articleId": original["id"]}
    assert find(b)[2] == find(a, "077")[2] == {"articleId": other}
    for scope in ((TENANT, OTHER_ORGANIZATION), (OTHER_TENANT, EXTERNAL_ORGANIZATION)):
        status, _, denied = find(a, scope=scope)
        assert status == 404 and denied == find(str(uuid4()), scope=scope)[2]
        assert import_bindings(first, scope=scope)[0] == 404


def main():
    compose = [os.environ["COMPOSE_BIN"]] if "COMPOSE_BIN" in os.environ else ["docker", "compose"]
    wait_until_ready()
    assert request("/health/live", bearer=None)[0] == 204
    collection = "/v1/articles:register"
    article = {"sku": f"BRACKET-{uuid4().hex[:16].upper()}", "name": "Steel bracket"}
    payload = json.dumps(article).encode()
    writer = token()
    reader = token(subject="synthetic-reader", header_type="JWT", typ="Bearer")
    separate_writer = token(subject="synthetic-registration")
    signed_data, signature = writer.rsplit(".", 1)
    altered_signature = ("B" if signature[0] == "A" else "A") + signature[1:]
    for unauthorized in (None, "not-a-token", token(iss="https://other.invalid"),
                         token(aud="different-api"), token(exp=int(time.time()) - 1),
                         token(nbf=int(time.time()) + 600), token(header_type="JWT", typ="ID"),
                         f"{signed_data}.{altered_signature}"):
        status, headers, _ = request(collection, payload, bearer=unauthorized)
        assert status == 401 and headers["WWW-Authenticate"] == "Bearer"
    assert request(collection, payload, writer, None)[0] == 400
    assert request(collection, payload, writer, ("not-a-uuid", ORGANIZATION))[0] == 400
    assert request(collection, payload, token(subject="unbound"))[0] == 403
    assert request(collection, payload, reader)[0] == 403
    assert request(collection, b"{", writer)[0] == 400
    assert request(collection, b" " * 4097, writer)[0] == 413
    assert request(collection, b'{"sku":"invalid lowercase","name":"x"}', writer)[0] == 422
    assert request(collection, json.dumps({**article, "tenant_id": str(uuid4())}).encode(), writer)[0] == 422
    status, headers, body = request(collection, payload, writer)
    assert status == 201 and body["sku"] == article["sku"] and body["name"] == article["name"]
    assert body["revision"] == body["schema_version"] == 1
    assert (body["tenant_id"], body["organization_id"], body["created_by"]) == (
        TENANT, ORGANIZATION, ACTOR
    )
    assert "_id" not in body
    path = f"/v1/articles/{body['id']}"
    assert headers["Location"] == path and headers["Cache-Control"] == "no-store"
    traceparent = headers["traceparent"]
    assert request(path, bearer=None)[0] == 401
    assert request(path, bearer=reader)[2] == body
    assert request(path, bearer=separate_writer)[0] == 403
    assert request(f"/v1/articles/{uuid4()}", bearer=writer)[0] == 404
    assert request(path, bearer=writer, scope=(OTHER_TENANT, ORGANIZATION))[0] == 403
    foreign_article_ids = []
    for scope in ((TENANT, OTHER_ORGANIZATION), (OTHER_TENANT, EXTERNAL_ORGANIZATION)):
        assert request(path, bearer=reader, scope=scope)[0] == 403
        assert request(path, bearer=writer, scope=scope)[0] == 404
        assert request(collection, payload, writer, scope)[0] == 403
        status, _, sibling = request(collection, payload, separate_writer, scope)
        assert status == 201 and tuple(sibling[key] for key in ("tenant_id", "organization_id")) == scope
        assert request(f"/v1/articles/{sibling['id']}", bearer=writer)[0] == 404
        foreign_article_ids.append(sibling["id"])
    status, headers, problem = request(collection, payload, writer)
    assert status == problem["status"] == 409
    assert headers.get_content_type() == "application/problem+json"
    if "--restart" in sys.argv:
        subprocess.run([*compose, "restart", "master-data"], check=True)
        wait_until_ready()
        assert request(path, bearer=token())[2] == body
    if "--outbox" in sys.argv:
        verify_outbox(compose, body, traceparent)
    if "--units" in sys.argv:
        verify_units(compose)
    if "--restore" in sys.argv:
        verify_restore(compose, path, body, payload)
    verify_rename(path, body, writer, reader)
    verify_supplier_catalog(body, writer, reader, foreign_article_ids)
    print("Master Data HTTP smoke passed" + (" (including restart)" if "--restart" in sys.argv else ""))


if __name__ == "__main__":
    main()
