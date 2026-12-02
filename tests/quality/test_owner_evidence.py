"""Guard selected assertions in the live owner suites without starting services."""

import ast
from pathlib import Path
import unittest


INTEGRATION = Path(__file__).resolve().parents[1] / "integration"

# Keep these predicates reviewable. If a probe moves or is replaced, review the
# new condition and live result together with this list.
PROBES = (
    ("smoke.py", "main", "invalid bearer is rejected",
     'status == 401 and headers["WWW-Authenticate"] == "Bearer"'),
    ("smoke.py", "main", "Article write requires a grant in the selected scope",
     "request(collection, payload, writer, scope)[0] == 403"),
    ("smoke.py", "main", "other-scope Article is hidden from the writer",
     "request(path, bearer=writer, scope=scope)[0] == 404"),
    ("smoke.py", "verify_outbox", "registering an Article writes one event",
     "len(events) == 1"),
    ("smoke.py", "verify_outbox", "outbox rejection rolls back the Article",
     '''mongo_eval(compose, f"print(db.articles.countDocuments({{sku: {json.dumps(sku)}}}))") == 0'''),
    ("smoke.py", "verify_outbox", "outbox rejection leaves the outbox unchanged",
     'mongo_eval(compose, "print(db.outbox.countDocuments({}))") == before'),
    ("delivery.py", "main", "republishing leaves one unchanged receipt",
     "receipts(article) == first"),
    ("inventory.py", None, "reservation replay preserves both allocations",
     "replayed == results"),
    ("inventory.py", None, "cancellation replay releases no additional stock",
     "consume(cancel) == {'released': 0}"),
    ("procurement.py", None, "duplicate and restarted Procurement return the same draft",
     "first == duplicate == run(query) == run(shortage)"),
    ("procurement.py", None, "Procurement draft is hidden from another scope",
     "run(query, other_scope) is None"),
)


def has_assertion(source, function, predicate):
    tree = ast.parse(source)
    if function is not None:
        tree = next((node for node in tree.body
                     if isinstance(node, ast.FunctionDef) and node.name == function), None)
        if tree is None:
            return False
    expected = ast.dump(ast.parse(predicate, mode="eval").body)
    return any(isinstance(node, ast.Assert) and ast.dump(node.test) == expected
               for node in ast.walk(tree))


class OwnerEvidenceTests(unittest.TestCase):
    def test_live_suites_keep_selected_assertions(self):
        for file, function, invariant, predicate in PROBES:
            with self.subTest(file=file, invariant=invariant):
                source = (INTEGRATION / file).read_text(encoding="utf-8")
                self.assertTrue(has_assertion(source, function, predicate),
                                f"{file}: missing assertion that {invariant}")

    def test_removing_assertion_is_detected_even_if_replay_still_runs(self):
        source = (INTEGRATION / "inventory.py").read_text(encoding="utf-8")
        tree = ast.parse(source)
        # Leave the replay call and its observed values intact.
        for node in ast.walk(tree):
            if isinstance(node, ast.Assert) and ast.unparse(node.test) == "replayed == results":
                node.test = ast.Constant(value=True)
        self.assertFalse(has_assertion(ast.unparse(tree), None, "replayed == results"))
