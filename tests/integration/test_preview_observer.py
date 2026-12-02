"""Pure tests for the host observer's selection, sanitization and retention."""

import importlib.util
import json
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch


MODULE = Path(__file__).resolve().parents[2] / "scripts/observe-preview-runtime.py"
spec = importlib.util.spec_from_file_location("preview_observer", MODULE)
observer = importlib.util.module_from_spec(spec)
spec.loader.exec_module(observer)


class ObservationTests(unittest.TestCase):
    def test_inventory_excludes_foreign_one_shot_and_unlisted_containers(self):
        project = "erp4us-diagnostics-test"
        def line(identifier, owner, service, oneoff, state):
            return f"{identifier * 64}\t{owner}\t{service}\t{oneoff}\t{state}\n".encode()

        wanted = line("a", project, "manufacturing", "False", "exited")
        others = (line("b", project, "master-data", "True", "running")
                  + line("c", "another-project", "article-relay", "False", "running")
                  + line("d", project, "nats", "False", "running"))
        with patch.object(observer, "docker", return_value=wanted + others) as command:
            inventory, containers = observer.inventory(project)
        self.assertIn(f"label=com.docker.compose.project={project}", command.call_args.args[0])
        self.assertEqual(inventory, {"manufacturing": "present_exited",
                                     "article-relay": "absent", "master-data": "absent"})
        self.assertEqual(containers, {"manufacturing": "a" * 64})
        for ambiguous in (wanted + wanted, line("a", project, "manufacturing", "False", "paused")):
            with patch.object(observer, "docker", return_value=ambiguous):
                with self.assertRaises(observer.ObservationFailed):
                    observer.inventory(project)

    def test_canaries_never_enter_the_artifact(self):
        timestamp = b"2026-03-01T12:30:45.123456789Z "
        valid = timestamp + b"erp4us-diagnostic-v1 manufacturing_listening"
        lines = [
            valid, valid + b" synthetic-fixture-payload-122", valid + b"\r",
            timestamp + b"erp4us-diagnostic-v1 relay_connected", b"synthetic-fixture-credential-122",
            timestamp + b"x" * 2048, valid.replace(b"123456789", b"124000000"),
        ]
        start = 1_772_368_245_123
        with patch.object(observer, "docker", return_value=b"\n".join(lines) + b"\n"):
            records = observer.new_records({"manufacturing": "a" * 64}, start, start + 1)
        self.assertEqual(len(records), 1)
        window = observer.Window()
        window.add(records, start + 1)
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory)
            observer.publish(path, "erp4us-diagnostics-test", start + 1, None, window)
            payload = (path / "observation-v1.json").read_bytes()
            self.assertNotIn(b"synthetic-fixture-", payload)
            self.assertNotIn(b"x" * 100, payload)
            self.assertNotIn(b"a" * 64, payload)
            self.assertEqual(json.loads(payload)["logs"]["records"], records)
            observer.publish(path, "erp4us-diagnostics-test", start + 2, None, None)
            self.assertIsNone(json.loads((path / "observation-v1.json").read_bytes())["logs"])
            self.assertFalse((path / "observation.next").exists())

    def test_byte_and_age_eviction_advance_the_retained_start(self):
        now = observer.DAY_MS * 2
        entry = {"service": "manufacturing", "severity": "info", "code": "manufacturing_listening"}
        records = [dict(entry, observed_at_unix_ms=now - age) for age in (observer.DAY_MS, 2, 1)]
        window = observer.Window()
        with patch.object(observer, "ARTIFACT_BYTES", 1024 + len(observer.encode(records[1])) + 1):
            window.add(records, now)
        self.assertEqual(window.first, 2)
        self.assertEqual(json.loads(window.encode())["records"], records[-1:])
        window.add([], now + observer.DAY_MS)
        self.assertEqual(window.first, 3)
        self.assertEqual(json.loads(window.encode())["records"], [])


if __name__ == "__main__":
    unittest.main()
