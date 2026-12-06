"""Verify the registry's proposed ACL on a disposable JetStream broker."""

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
from nats.js.api import AckPolicy, ConsumerConfig, StorageType, StreamConfig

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
def broker(plan):
    passwords = {role: "fixture-" + secrets.token_hex(24) for role in ("provisioner", "observer")}
    users = [{"user": role, "password": password} for role, password in passwords.items()]
    users[1]["permissions"] = {key: plan[key] for key in ("publish", "subscribe")}
    with TemporaryDirectory(prefix="observer-broker-") as directory:
        config = Path(directory, "nats.conf")
        config.write_text("authorization {users: " + json.dumps(users) + "}\n")
        config.chmod(0o444)  # Owner-only parent; the test container can read the bound file.
        server = os.getenv("OBSERVER_TEST_NATS_SERVER")
        with (native_broker(server, config) if server else fixture_jetstream(config)) as port:
            yield f"nats://127.0.0.1:{port}", passwords


async def prove_permissions(url, passwords, plan, foreign_subject, event, deactivate):
    errors = asyncio.Queue()

    async def on_error(error):
        errors.put_nowait(str(error))

    async def expect_denial(action, operation, subject):
        await action
        error = await asyncio.wait_for(errors.get(), timeout=3)
        assert f'permissions violation for {operation} to "{subject}"'.lower() in error, error

    provisioning = await nats.connect(url, user="provisioner", password=passwords["provisioner"])
    observer = await nats.connect(
        url, user="observer", password=passwords["observer"], inbox_prefix=b"_INBOX.article-observer",
        error_cb=on_error, allow_reconnect=False,
    )
    try:
        admin = provisioning.jetstream(timeout=3)
        js = observer.jetstream(timeout=3)
        stream, durable, subject = (plan[key] for key in ("stream", "durable", "filterSubject"))
        await admin.add_stream(StreamConfig(
            name=stream, subjects=[subject, foreign_subject, "private.fixture"],
            storage=StorageType.MEMORY,
        ))
        for name, filter_subject in ((durable, subject), ("foreign-observer", foreign_subject)):
            await admin.add_consumer(stream, ConsumerConfig(
                durable_name=name, filter_subject=filter_subject, ack_policy=AckPolicy.EXPLICIT,
                ack_wait=10, max_deliver=2, max_ack_pending=1,
            ))
        await admin.publish(foreign_subject, b"foreign fixture")
        await admin.publish("private.fixture", b"private fixture")
        ack = await admin.publish(subject, event)
        info = await js.consumer_info(stream, durable)
        assert info.config.filter_subject == subject and info.num_pending == 1
        pull = await js.pull_subscribe_bind(stream=stream, consumer=durable)
        message, = await pull.fetch(batch=1, timeout=3)
        assert message.subject == subject and message.data == event
        await message.ack_sync(timeout=3)
        assert (await admin.consumer_info(stream, durable)).ack_floor.stream_seq == ack.seq

        for denied in (
            subject, foreign_subject, f"$JS.API.STREAM.MSG.GET.{stream}",
            f"$JS.API.CONSUMER.DELETE.{stream}.{durable}",
            f"$JS.API.CONSUMER.INFO.{stream}.foreign-observer",
            f"$JS.API.CONSUMER.MSG.NEXT.{stream}.foreign-observer",
            message.reply.replace(f".{durable}.", ".foreign-observer."),
        ):
            await expect_denial(observer.publish(denied, b"{}"), "Publish", denied)
        for denied in (subject, foreign_subject, "private.fixture", "_INBOX.other.>"):
            await expect_denial(observer.subscribe(denied), "Subscription", denied)
        assert (await admin.consumer_info(stream, "foreign-observer")).num_pending == 1
        assert (await admin.stream_info(stream)).state.messages == 3

        # An authorized registry deactivation removes intent/discovery only.
        # This manually installed fixture permission still works on the same connection.
        await asyncio.to_thread(deactivate)
        assert (await js.consumer_info(stream, durable)).ack_floor.stream_seq == ack.seq
        assert errors.empty()
    finally:
        await observer.close()
        await provisioning.close()
