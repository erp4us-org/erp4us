"""Verify the Article delivery boundary on a disposable JetStream broker."""

import asyncio
from contextlib import contextmanager
import json
import os
from pathlib import Path
import secrets
import subprocess
from tempfile import TemporaryDirectory
from time import monotonic, sleep
from urllib.parse import urlsplit

import nats
from nats.js.api import ConsumerConfig

from fixture_nats import fixture_jetstream


@contextmanager
def native_broker(server, config):
    directory = config.parent
    with subprocess.Popen(
        [server, "-c", config, "-a", "127.0.0.1", "-p", "-1", "-js",
         "-sd", directory / "jetstream", "--ports_file_dir", directory],
        stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
    ) as process:
        try:
            ports = directory / f"{Path(server).name}_{process.pid}.ports"
            deadline = monotonic() + 10
            while process.poll() is None and monotonic() < deadline:
                try:
                    endpoints = json.loads(ports.read_text())
                except (FileNotFoundError, json.JSONDecodeError):
                    sleep(0.05)
                    continue
                endpoint = urlsplit(endpoints["nats"][0])
                assert endpoint.hostname == "127.0.0.1" and endpoint.port
                yield endpoint.port
                return
            raise RuntimeError("Disposable native JetStream did not start")
        finally:
            if process.poll() is None:
                process.terminate()
                try:
                    process.wait(timeout=10)
                except subprocess.TimeoutExpired:
                    process.kill()
                    process.wait()


@contextmanager
def broker():
    passwords = {role: "fixture-" + secrets.token_hex(24) for role in ("provisioner", "observer")}
    users = [{"user": role, "password": password} for role, password in passwords.items()]
    users[1]["permissions"] = {key: {"deny": [">"]} for key in ("publish", "subscribe")}
    with TemporaryDirectory(prefix="observer-broker-") as directory:
        config = Path(directory, "nats.conf")
        config.write_text("authorization {users: " + json.dumps(users) + "}\n")
        config.chmod(0o444)  # Owner-only parent; the test container can read the bound file.
        server = os.getenv("OBSERVER_TEST_NATS_SERVER")
        with (native_broker(server, config) if server else fixture_jetstream(config)) as port:
            yield f"nats://127.0.0.1:{port}", passwords


async def prove_delivery_boundary(url, passwords, articles):
    errors = asyncio.Queue()

    async def on_error(error):
        errors.put_nowait(str(error))

    async def expect_denial(action, operation, subject):
        await action
        error = await asyncio.wait_for(errors.get(), timeout=3)
        assert f'permissions violation for {operation} to "{subject}"'.lower() in error.lower(), error

    stream = "ERP4US_BUSINESS_EVENTS_V1"
    template = "v1.business.{}.master-data.event.article.registered.v1"
    approved, same_tenant_foreign, wrong_tenant = articles
    subject = template.format(approved["tenant_id"])
    foreign_subject = template.format(wrong_tenant["tenant_id"])

    async with await nats.connect(
        url, user="provisioner", password=passwords["provisioner"],
    ) as provisioning:
        admin = provisioning.jetstream(timeout=3)
        async with asyncio.timeout(15):
            while (await admin.stream_info(stream)).state.messages < len(articles):
                await asyncio.sleep(0.1)
        state = (await admin.stream_info(stream)).state
        assert state.messages == len(articles)

        # Inspect actual owner publications with the trusted fixture principal.
        # The organization header and envelope distinguish the two events, but
        # JetStream's exact subject filter counts both for the approved tenant.
        delivered = {}
        for sequence in range(state.first_seq, state.last_seq + 1):
            message = await admin.get_msg(stream, seq=sequence)
            body = json.loads(message.data)
            headers = {name.lower(): value for name, value in (message.headers or {}).items()}
            delivered[body["payload"]["articleId"]] = (message.subject, body, headers)
        assert set(delivered) == {article["id"] for article in articles}
        for article in (approved, same_tenant_foreign, wrong_tenant):
            route, body, headers = delivered[article["id"]]
            assert route == body["messageType"] == template.format(article["tenant_id"])
            assert headers["erp4us-tenant-id"] == body["tenantId"] == article["tenant_id"]
            assert headers["erp4us-organization-id"] == body["organizationId"] == article["organization_id"]
            assert body["sourceService"] == "erp4us.master-data"

        for durable, route, pending in (("tenant-probe", subject, 2), ("foreign-probe", foreign_subject, 1)):
            info = await admin.add_consumer(stream, ConsumerConfig(durable_name=durable, filter_subject=route))
            assert info.config.filter_subject == route and info.num_pending == pending

        # These probe durables belong to the test provisioner. Registry active
        # intent supplies no plan to turn either into an observer permission.
        async with await nats.connect(
            url, user="observer", password=passwords["observer"], error_cb=on_error,
            allow_reconnect=False,
        ) as observer:
            for denied in (subject, foreign_subject, "_INBOX.article-observer.>"):
                await expect_denial(observer.subscribe(denied), "Subscription", denied)
            for denied in (
                f"$JS.API.CONSUMER.INFO.{stream}.tenant-probe",
                f"$JS.API.CONSUMER.MSG.NEXT.{stream}.tenant-probe",
                f"$JS.API.CONSUMER.MSG.NEXT.{stream}.foreign-probe",
                f"$JS.API.STREAM.MSG.GET.{stream}",
            ):
                await expect_denial(observer.publish(denied, b"{}"), "Publish", denied)
            assert errors.empty()
