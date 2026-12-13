"""Verify exact identity qualification and separation of the two build recipes."""

import json
from pathlib import Path
import shutil
import subprocess
from tempfile import TemporaryDirectory
import unittest

import yaml


ROOT = Path(__file__).resolve().parents[2]
CONTEXT = Path("infrastructure/preview-identity")
PUBLISHER = CONTEXT / "Dockerfile"
DEVELOPMENT = Path("infrastructure/preview-identity-dev/Dockerfile")
PIN = Path("infrastructure/preview-identity-image.json")
CHECK = Path("scripts/quality/identity-image-pin.py")


class IdentityImageTests(unittest.TestCase):
    def test_exact_inputs_grant_qualification_only_for_the_publisher_tree(self):
        # Use a disposable pin so future publisher changes can still use the
        # changed-source CI lane while a new candidate is awaiting qualification.
        with TemporaryDirectory() as directory:
            root = Path(directory)

            def git(*args):
                return subprocess.check_output(["git", *args], cwd=root, text=True).strip()

            def commit():
                git("add", ".")
                git("-c", "user.name=Identity Test", "-c", "user.email=identity@example.invalid",
                    "-c", "commit.gpgsign=false", "commit", "-qm", "Identity test inputs")

            def selection():
                return subprocess.check_output(["python3", str(CHECK)], cwd=root, text=True)

            git("init", "-q")
            for path in (PUBLISHER, CONTEXT / "guava-dependency.patch", CHECK):
                (root / path.parent).mkdir(parents=True, exist_ok=True)
                shutil.copyfile(ROOT / path, root / path)

            inputs = sorted(path.relative_to(root).as_posix() for path in (root / CONTEXT).iterdir())
            image = "ghcr.io/erp4us-org/preview-keycloak@sha256:" + "a" * 64
            source = "b" * 40
            (root / PIN).write_text(json.dumps({
                "image": image,
                "source": source,
                "files": [{"path": path, "sha": git("hash-object", path)} for path in inputs],
            }))
            commit()
            qualified = f"qualified=true\nimage={image}\nsource={source}\n"
            self.assertEqual(selection(), qualified)

            (root / DEVELOPMENT.parent).mkdir()
            shutil.copyfile(ROOT / DEVELOPMENT, root / DEVELOPMENT)
            commit()
            self.assertEqual(selection(), qualified)

            extra = root / CONTEXT / "unexpected-input"
            extra.touch()
            commit()
            self.assertEqual(selection(), "qualified=false\n")

            extra.unlink()
            shutil.copyfile(ROOT / DEVELOPMENT, root / PUBLISHER)
            commit()
            self.assertEqual(selection(), "qualified=false\n")

    def test_compose_and_ci_select_development_recipe_only_for_source_builds(self):
        compose = yaml.load((ROOT / "compose.preview-identity.yaml").read_text(), Loader=yaml.BaseLoader)
        build = compose["services"]["preview-identity"]["build"]
        self.assertEqual(Path(build["context"]), CONTEXT)
        self.assertEqual((ROOT / CONTEXT / build["dockerfile"]).resolve(), ROOT / DEVELOPMENT)

        ci = yaml.load((ROOT / ".github/workflows/ci.yml").read_text(), Loader=yaml.BaseLoader)
        source_build, = (step for step in ci["jobs"]["compose-oidc"]["steps"]
                         if step.get("with", {}).get("context") == str(CONTEXT))
        self.assertEqual(source_build["if"], "steps.identity.outputs.qualified == 'false'")
        self.assertEqual(source_build["with"]["file"], str(DEVELOPMENT))

        publisher = yaml.load(
            (ROOT / ".github/workflows/publish-preview-identity.yml").read_text(), Loader=yaml.BaseLoader
        )
        for job in ("verify-registry-builder", "publish"):
            with self.subTest(job=job):
                build_step, = (step["with"] for step in publisher["jobs"][job]["steps"]
                               if "docker/build-push-action@" in step.get("uses", ""))
                self.assertEqual(build_step["context"], str(CONTEXT))
                self.assertEqual(build_step.get("file", str(PUBLISHER)), str(PUBLISHER))

    def test_development_recipe_differs_only_in_maven_transport(self):
        def recipe_sections(path):
            recipe = (ROOT / path).read_text()
            recipe = recipe[recipe.index("ARG IDENTITY_BUILDER"):]
            jdk, maven = recipe.split("    && rm /tmp/jdk.tgz\n", 1)
            download, verified_build = maven.split("    && printf '%s  %s\\n' ", 1)
            return jdk, download, verified_build

        publisher_jdk, _, publisher_build = recipe_sections(PUBLISHER)
        development_jdk, download, development_build = recipe_sections(DEVELOPMENT)
        self.assertEqual(development_jdk, publisher_jdk)
        self.assertIn("|| { rm -f /tmp/maven.zip", download)
        self.assertIn("https://archive.apache.org/dist/maven/", download)
        settings_comment = "# Bootstrap the upstream Maven extension before starting the reactor build.\n"
        before_settings, settings_and_build = development_build.split(settings_comment, 1)
        settings, build = settings_and_build.split("RUN git apply --check ", 1)
        self.assertIn("<id>preview-central</id><mirrorOf>central</mirrorOf>", settings)
        self.assertIn("<url>https://repo1.maven.org/maven2</url>", settings)
        self.assertIn("> /tmp/preview-maven-settings.xml", settings)
        self.assertIn("https://repo.maven.apache.org/maven2", settings)
        self.assertIn("timeout --kill-after=5s 120s", settings)
        settings_options = (
            "        --settings /tmp/preview-maven-settings.xml \\\n"
            "        -Daether.connector.http.retryHandler.intervalMax=15000 \\\n"
        )
        self.assertIn(settings_options, build)
        self.assertEqual(before_settings + "RUN git apply --check " + build.replace(settings_options, "", 1),
                         publisher_build)
