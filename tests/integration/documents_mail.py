"""Receive and send company mail through Documents against a real IMAP/SMTP test server.

GreenMail (digest pinned) plays the company mailbox with one synthetic account. Synthetic
supplier messages arrive by SMTP; Documents polls the inbox, stores each message once and
marks it read; the intake filter keeps a PDF and skips a renamed program and an archive with
reasons. Sending goes through the same server with a document attached. A third company
sets its mailbox in Administration: a save logs in first, and the poller and sender pick it up
without a restart. Usage, from
the repository root:

    cargo build -p documents -p master-data && python3 tests/integration/documents_mail.py
"""

from contextlib import contextmanager
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import threading
from email.message import EmailMessage
from email import message_from_bytes, policy
import imaplib
import json
import os
from pathlib import Path
import smtplib
import subprocess
from tempfile import TemporaryDirectory
from uuid import uuid4

import article_pim
from article_pim import Client, eventually, register
import documents as doc
import identity_fixture as identity
from fixture_mongo import fixture_replica_databases
from fixture_s3 import fixture_s3, free_port

IMAGE = "greenmail/standalone@sha256:d556b8c7df01ba04a0e0f67dacab2c5f75a61207a51774e0654c179b83a671e1"
USER, PASSWORD, ADDRESS = "buyer", "synthetic-mail-pass", "buyer@example.test"
SUPPLIER = "Orders@Supplier.example"
SCOPE_A = (doc.TENANT, doc.COMPANY_A)
SCOPE_B = (doc.TENANT, doc.COMPANY_B)
NO_MAILBOX = (doc.OTHER_TENANT, doc.COMPANY_A)
MAIL_PERMISSIONS = ["documents.mail.read", "documents.mail.send", "documents.mailbox.manage",
                    "documents.mail.configure"]


@contextmanager
def greenmail():
    ports = {name: free_port() for name in ("smtp", "imap", "imaps")}
    container = subprocess.check_output([
        "docker", "run", "-d", "--rm",
        "-p", f"127.0.0.1:{ports['smtp']}:3025", "-p", f"127.0.0.1:{ports['imap']}:3143",
        "-p", f"127.0.0.1:{ports['imaps']}:3993",
        "-e", "GREENMAIL_OPTS=-Dgreenmail.setup.test.all -Dgreenmail.hostname=0.0.0.0 "
              f"-Dgreenmail.users={USER}:{PASSWORD}@example.test -Dgreenmail.verbose=false",
        IMAGE,
    ], text=True, timeout=180).strip()
    try:
        def ready():
            try:
                with imaplib.IMAP4("127.0.0.1", ports["imap"], timeout=2) as imap:
                    imap.login(USER, PASSWORD)
                return True
            except (OSError, imaplib.IMAP4.error):
                return False
        eventually(ready, "GreenMail", seconds=90)
        yield ports
    finally:
        subprocess.run(["docker", "stop", "-t", "1", container], capture_output=True, timeout=60)


QUOTATION = str(uuid4())
QUOTATION_PDF = doc.pdf("SQ-00000012")


@contextmanager
def quotation_owner():
    """A stand-in for Sales' printable quotation: `{path}/pdf` of one issued quotation."""
    class Handler(BaseHTTPRequestHandler):
        def do_GET(self):
            if self.path == f"/v1/sales/quotations/{QUOTATION}/pdf" and self.headers.get("Authorization"):
                self.send_response(200)
                self.send_header("Content-Type", "application/pdf")
                self.send_header("Content-Disposition", 'inline; filename="SQ-00000012.pdf"')
                self.send_header("Content-Length", str(len(QUOTATION_PDF)))
                self.end_headers()
                self.wfile.write(QUOTATION_PDF)
            else:
                self.send_response(404)
                self.send_header("Content-Length", "0")
                self.end_headers()

        def log_message(self, *_):
            pass

    server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    try:
        yield {"host": "127.0.0.1", "port": server.server_address[1], "path": "/v1/sales/quotations/{id}"}
    finally:
        server.shutdown()


def deliver(ports, subject, message_id, body):
    message = EmailMessage()
    message["From"] = f"Synthetic Supplier <{SUPPLIER}>"
    message["To"] = ADDRESS
    message["Subject"] = subject
    message["Message-ID"] = message_id
    message.set_content(body)
    with smtplib.SMTP("127.0.0.1", ports["smtp"], timeout=10) as smtp:
        smtp.send_message(message)


def inbox(ports):
    """(unseen count, raw messages) of the synthetic account, without changing flags."""
    with imaplib.IMAP4("127.0.0.1", ports["imap"], timeout=5) as imap:
        imap.login(USER, PASSWORD)
        imap.select("INBOX", readonly=True)
        unseen = imap.search(None, "UNSEEN")[1][0].split()
        found = imap.search(None, "ALL")[1][0].split()
        raw = [imap.fetch(number, "(BODY.PEEK[])")[1][0][1] for number in found]
    return len(unseen), raw


def mail_file(directory, ports):
    def box(scope, password, folder="INBOX"):
        return {
            "tenant_id": scope[0], "organization_id": scope[1],
            "imap": {"host": "127.0.0.1", "port": ports["imap"], "tls": "none", "user": USER,
                     "password": password, "folder": folder},
            "smtp": {"host": "127.0.0.1", "port": ports["smtp"], "tls": "none", "user": USER,
                     "password": password, "from": ADDRESS},
        }
    path = Path(directory) / "mail.json"
    # The second company has a wrong password: the poll and the test name the error.
    path.write_text(json.dumps([box(SCOPE_A, PASSWORD), box(SCOPE_B, "wrong-synthetic-pass")]))
    return path


def grant_mail(directory):
    path = identity.DIRECTORY / "identity-policy.json"
    policy = json.loads(path.read_text())
    for grant in policy["principals"][doc.WHO["author"]]["grants"]:
        grant["permissions"] += MAIL_PERMISSIONS
    path.write_text(json.dumps(policy))


def exercise_inbound(call, ports):
    deliver(ports, "Auftragsbestätigung 4711", "<confirm-4711@supplier.example>", "Wir bestätigen Ihre Bestellung.")
    deliver(ports, "Angebot 815", "<quote-815@supplier.example>", "Anbei unser Angebot.")
    # The same message delivered twice is stored once.
    deliver(ports, "Auftragsbestätigung 4711", "<confirm-4711@supplier.example>", "Wir bestätigen Ihre Bestellung.")

    def received():
        items = call.ok(200, "GET", "/v1/documents/mail?direction=inbound")["items"]
        return len(items) == 2 and inbox(ports)[0] == 0
    eventually(received, "inbound mail stored and marked read", seconds=60)
    items = call.ok(200, "GET", "/v1/documents/mail?direction=inbound")["items"]
    assert sorted(item["message_id"] for item in items) == ["confirm-4711@supplier.example", "quote-815@supplier.example"]
    assert all(item["state"] == "received" and item["from"] == SUPPLIER.lower() for item in items)
    confirm = next(item for item in items if item["message_id"].startswith("confirm"))
    assert confirm["subject"] == "Auftragsbestätigung 4711" and confirm["to"] == [ADDRESS]
    detail = call.ok(200, "GET", f"/v1/documents/mail/{confirm['id']}")
    assert detail["text"].strip() == "Wir bestätigen Ihre Bestellung.", detail
    partner_mail = call.ok(200, "GET", f"/v1/documents/mail?address={SUPPLIER}")["items"]
    assert len(partner_mail) == 2
    assert call.ok(200, "GET", "/v1/documents/mail?address=nobody@example.test")["items"] == []

    status = call.ok(200, "GET", "/v1/documents/mailbox")
    assert status["configured"] and status["last_error"] is None and status["last_success_at"]
    assert status["imap"] == {"host": "127.0.0.1", "port": ports["imap"], "tls": "none", "user": USER,
                              "folder": "INBOX"}
    assert PASSWORD not in json.dumps(status)

    # The intake filter keeps the PDF and skips a renamed program and an archive, with reasons.
    offer = doc.pdf("Angebot 816")
    message = EmailMessage()
    message["From"], message["To"], message["Subject"] = SUPPLIER, ADDRESS, "Angebot 816"
    message["Message-ID"] = "<quote-816@supplier.example>"
    message.set_content("Anbei.")
    message.add_alternative("<p>Anbei.<script>alert(1)</script></p>", subtype="html")
    message.add_attachment(offer, maintype="application", subtype="pdf", filename="Angebot 816.pdf")
    message.add_attachment(b"MZ\x90\x00synthetic", maintype="application", subtype="pdf", filename="setup.pdf")
    message.add_attachment(b"PK\x05\x06" + bytes(18), maintype="application", subtype="zip", filename="more.zip")
    with smtplib.SMTP("127.0.0.1", ports["smtp"], timeout=10) as smtp:
        smtp.send_message(message)
    def filtered():
        items = call.ok(200, "GET", "/v1/documents/mail?direction=inbound")["items"]
        return next((item for item in items if item["message_id"] == "quote-816@supplier.example"), None)
    eventually(filtered, "the filtered mail")
    mail = filtered()
    assert [(a["file_name"], a["status"], a.get("kind"), a.get("reason")) for a in mail["attachments"]] == [
        ("Angebot 816.pdf", "accepted", "pdf", None),
        ("setup.pdf", "skipped", None, "programs and scripts are not processed"),
        ("more.zip", "skipped", None, "archives are not processed"),
    ], mail
    status, headers, body = call("GET", f"/v1/documents/mail/{mail['id']}/attachments/0")
    assert status == 200 and body == offer and headers["x-content-type-options"] == "nosniff"
    call.fails(404, "GET", f"/v1/documents/mail/{mail['id']}/attachments/1")
    assert "alert" not in call.ok(200, "GET", f"/v1/documents/mail/{mail['id']}")["text"]

    # Scope and permission: other companies see nothing, readers without the grant are refused.
    assert call.ok(200, "GET", "/v1/documents/mail", scope=SCOPE_B)["items"] == []
    call.fails(404, "GET", f"/v1/documents/mail/{confirm['id']}", scope=SCOPE_B)
    call.fails(403, "GET", "/v1/documents/mail", who="reader")
    call.fails(422, "GET", "/v1/documents/mail?direction=sideways")


def exercise_test_and_errors(call, ports):
    good = call.ok(200, "POST", "/v1/documents/mailbox/test")
    assert good == {"imap": {"ok": True, "error": None}, "smtp": {"ok": True, "error": None}}, good
    bad = call.ok(200, "POST", "/v1/documents/mailbox/test", scope=SCOPE_B)
    assert bad["imap"] == {"ok": False, "error": "The server rejected the user name or password"}, bad
    eventually(lambda: call.ok(200, "GET", "/v1/documents/mailbox", scope=SCOPE_B)["last_error"]
               == "The server rejected the user name or password", "the failed poll in the status")
    none = call.ok(200, "GET", "/v1/documents/mailbox", scope=NO_MAILBOX)
    assert none["configured"] is False
    call.fails(409, "POST", "/v1/documents/mailbox/test", scope=NO_MAILBOX)
    call.fails(403, "POST", "/v1/documents/mailbox/test", who="reader")


def exercise_outbound(call, md, ports):
    article = register(md, "MAIL-QUOTE-01", "Synthetic quotation article")
    data = doc.pdf("Angebot SQ-1001")
    _, finalized = call.upload(data, name="Angebot SQ-1001.pdf", document={
        "title": "Angebot SQ-1001", "references": [doc.reference(article)]})
    document_id = finalized["document"]["document_id"]
    command = uuid4().hex
    request = {
        "command_id": command, "to": ["kunde@example.test"], "subject": "Angebot SQ-1001",
        "text": "Guten Tag,\nanbei unser Angebot SQ-1001.\n",
        "attachments": [{"document_id": document_id, "version": 1}],
        "about": {"kind": "article", "id": article["id"]},
    }
    sent = call.ok(201, "POST", "/v1/documents/mail/outbound", request)
    assert sent["state"] == "sent" and sent["attempts"] == 1 and sent["error"] is None, sent
    assert sent["attachments"][0]["file_name"] == "Angebot SQ-1001.pdf"
    # A replay returns the sent mail and does not send again.
    again = call.ok(200, "POST", "/v1/documents/mail/outbound", request)
    assert again["id"] == sent["id"] and again["attempts"] == 1
    call.fails(409, "POST", "/v1/documents/mail/outbound", {**request, "subject": "Other"})
    listed = call.ok(200, "GET", f"/v1/documents/mail?about=article:{article['id']}")["items"]
    assert [item["id"] for item in listed] == [sent["id"]]

    # GreenMail delivers locally addressed mail to its users only; read what reached the server
    # through the stored copy, which is exactly what was handed to SMTP.
    stored = call.ok(200, "GET", f"/v1/documents/mail/{sent['id']}")
    assert stored["text"].replace("\r\n", "\n") == request["text"], stored

    # A failed send is shown and a retry sends it; the wrong password fails first.
    failing = {**request, "command_id": uuid4().hex, "about": None, "attachments": []}
    failed = call.ok(201, "POST", "/v1/documents/mail/outbound", failing, scope=SCOPE_B)
    assert failed["state"] == "failed" and failed["error"] == "The server rejected the user name or password"
    retried = call.ok(200, "POST", "/v1/documents/mail/outbound", failing, scope=SCOPE_B)
    assert retried["state"] == "failed" and retried["attempts"] == 2, retried

    # Mail to the company's own account arrives in the inbox: the sent bytes are the stored ones.
    own = {**request, "command_id": uuid4().hex, "to": [ADDRESS], "about": None}
    own_sent = call.ok(201, "POST", "/v1/documents/mail/outbound", own)
    assert own_sent["state"] == "sent"
    def arrived():
        return any(message_from_bytes(raw)["Message-ID"] == f"<{own_sent['message_id']}>" for raw in inbox(ports)[1])
    eventually(arrived, "the sent mail in the mailbox")
    raw = next(raw for raw in inbox(ports)[1] if message_from_bytes(raw)["Message-ID"] == f"<{own_sent['message_id']}>")
    attachment = next(message_from_bytes(raw, policy=policy.default).iter_attachments())
    assert attachment.get_filename() == "Angebot SQ-1001.pdf" and attachment.get_payload(decode=True) == data

    # The printable quotation from its owner, as the assistant's "send quotation" proposal sends it.
    printable = {**own, "command_id": uuid4().hex, "subject": "Angebot SQ-00000012",
                 "attachments": [{"kind": "sales-quotation", "id": QUOTATION}],
                 "about": {"kind": "sales-quotation", "id": QUOTATION}}
    quoted = call.ok(201, "POST", "/v1/documents/mail/outbound", printable)
    assert quoted["state"] == "sent" and quoted["attachments"][0]["file_name"] == "SQ-00000012.pdf", quoted
    def quote_arrived():
        return any(message_from_bytes(raw)["Message-ID"] == f"<{quoted['message_id']}>" for raw in inbox(ports)[1])
    eventually(quote_arrived, "the quotation mail in the mailbox")
    raw = next(raw for raw in inbox(ports)[1] if message_from_bytes(raw)["Message-ID"] == f"<{quoted['message_id']}>")
    attachment = next(message_from_bytes(raw, policy=policy.default).iter_attachments())
    assert attachment.get_filename() == "SQ-00000012.pdf" and attachment.get_payload(decode=True) == QUOTATION_PDF
    unknown = {**printable, "command_id": uuid4().hex, "attachments": [{"kind": "sales-quotation", "id": str(uuid4())}]}
    call.fails(404, "POST", "/v1/documents/mail/outbound", unknown)
    unconfigured = {**printable, "command_id": uuid4().hex, "attachments": [{"kind": "sales-order", "id": QUOTATION}]}
    call.fails(422, "POST", "/v1/documents/mail/outbound", unconfigured)

    call.fails(409, "POST", "/v1/documents/mail/outbound", {**request, "command_id": uuid4().hex}, scope=NO_MAILBOX)
    call.fails(422, "POST", "/v1/documents/mail/outbound", {**request, "command_id": uuid4().hex, "to": ["not mail"]})
    call.fails(403, "POST", "/v1/documents/mail/outbound", {**request, "command_id": uuid4().hex}, who="reader")


def exercise_panel(call, ports):
    path = "/v1/documents/mailbox/settings"
    from_file = call.ok(200, "GET", path)
    assert from_file["source"] == "file" and not from_file["editable"], from_file
    assert from_file["imap"]["password_set"] and PASSWORD not in json.dumps(from_file)
    call.fails(409, "PUT", path, {})
    call.fails(409, "DELETE", path)
    call.fails(403, "GET", path, who="reader")

    assert call.ok(200, "GET", path, scope=NO_MAILBOX) == {
        "source": "none", "editable": True, "imap": None, "smtp": None, "updated_at": None}
    settings = {
        "imap": {"host": "127.0.0.1", "port": ports["imap"], "tls": "none", "user": USER},
        "smtp": {"host": "127.0.0.1", "port": ports["smtp"], "tls": "none", "user": USER, "from": ADDRESS},
    }
    call.fails(422, "PUT", path, settings, scope=NO_MAILBOX)  # no password yet
    wrong = {side: {**value, "password": "wrong-synthetic-pass"} for side, value in settings.items()}
    refused = call.fails(422, "PUT", path, wrong, scope=NO_MAILBOX)
    assert refused["imap"] == {"ok": False, "error": "The server rejected the user name or password"}, refused
    assert refused["smtp"]["ok"] is False and "wrong-synthetic-pass" not in json.dumps(refused)
    assert call.ok(200, "GET", path, scope=NO_MAILBOX)["source"] == "none"

    good = {side: {**value, "password": PASSWORD} for side, value in settings.items()}
    saved = call.ok(200, "PUT", path, good, scope=NO_MAILBOX)
    assert saved["source"] == "panel" and saved["imap"]["folder"] == "INBOX", saved
    assert saved["imap"]["password_set"] and saved["smtp"]["password_set"]
    assert PASSWORD not in json.dumps(saved)
    # Without a password the stored one is kept and tested again.
    kept = call.ok(200, "PUT", path, {**settings, "imap": {**settings["imap"], "folder": "INBOX"}},
                   scope=NO_MAILBOX)
    assert kept["smtp"]["from"] == ADDRESS

    # Used at once: the poller reads it on its next tick, the sender on the next mail.
    eventually(lambda: call.ok(200, "GET", "/v1/documents/mailbox", scope=NO_MAILBOX)["last_success_at"],
               "a poll of the mailbox from Administration")
    assert call.ok(200, "POST", "/v1/documents/mailbox/test", scope=NO_MAILBOX)["smtp"]["ok"]
    request = {"command_id": uuid4().hex, "to": ["kunde@example.test"], "subject": "Hallo",
               "text": "Synthetic.", "attachments": []}
    assert call.ok(201, "POST", "/v1/documents/mail/outbound", request, scope=NO_MAILBOX)["state"] == "sent"

    call.ok(204, "DELETE", path, scope=NO_MAILBOX)
    assert call.ok(200, "GET", path, scope=NO_MAILBOX)["source"] == "none"
    assert call.ok(200, "GET", "/v1/documents/mailbox", scope=NO_MAILBOX)["configured"] is False
    call.fails(409, "POST", "/v1/documents/mail/outbound", {**request, "command_id": uuid4().hex},
               scope=NO_MAILBOX)


def main():
    assert doc.BINARY.exists(), f"Build {doc.BINARY} first"
    with TemporaryDirectory() as directory, fixture_s3("documents") as s3, greenmail() as ports, \
            quotation_owner() as quotations, \
            fixture_replica_databases({"master_data": "master_data", "documents": "documents"}) as (uris, _, _):
        identity.DIRECTORY = Path(directory) / "identity"
        identity.KEY = identity.DIRECTORY / "issuer-test.key"
        identity.initialize()
        grant_mail(directory)
        article_pim.BINARY = Path(os.getenv("MASTER_DATA_BINARY", "target/debug/master-data")).resolve()
        with article_pim.master_data(uris["master_data"], directory, log="master-data.log") as md_port:
            key = Path(directory) / "mail.key"
            key.write_bytes(os.urandom(32))
            extra = {"ERP4US_DOCUMENTS_MAIL_FILE": str(mail_file(directory, ports)),
                     "ERP4US_DOCUMENTS_MAIL_KEY_FILE": str(key),
                     "DOCUMENTS_MAIL_POLL_SECONDS": "1"}
            owners = doc.article_owner(md_port) | {"sales-quotation": quotations}
            with doc.documents(uris["documents"], directory, s3, owners,
                               log="documents-mail.log", extra_env=extra) as port:
                call = doc.Docs(port)
                exercise_inbound(call, ports)
                exercise_test_and_errors(call, ports)
                exercise_outbound(call, Client(md_port), ports)
                exercise_panel(call, ports)
            log = (Path(directory) / "documents-mail.log").read_text()
            assert PASSWORD not in log and "wrong-synthetic-pass" not in log, "a mail password reached the log"
    print("Documents mail: inbound once per Message-ID, connection test, idempotent sending, settings from Administration passed")


if __name__ == "__main__":
    main()
