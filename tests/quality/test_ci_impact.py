from pathlib import Path
import runpy
import unittest


classify = runpy.run_path(str(Path(__file__).resolve().parents[2] / "scripts/ci-impact.py"))["classify"]


class ImpactTests(unittest.TestCase):
    def test_only_exact_article_benchmark_path_selects_extra_pr_coverage(self):
        for path in ("ROADMAP.md", "ui/package-lock.json", "Cargo.lock", "compose.yaml",
                     ".github/workflows/ci.yml", "tests/integration/article_baseline.py.bak"):
            with self.subTest(path=path):
                self.assertFalse(classify([path], same_repository=True))

    def test_benchmark_change_only_runs_for_same_repository(self):
        paths = ["ui/package-lock.json", "tests/integration/article_baseline.py"]
        self.assertTrue(classify(paths, same_repository=True))
        self.assertFalse(classify(paths, same_repository=False))
