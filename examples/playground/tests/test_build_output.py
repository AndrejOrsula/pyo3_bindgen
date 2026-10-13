from __future__ import annotations

import hashlib
import json
import os
import pathlib
import subprocess
import sys
import tempfile
import unittest


PLAYGROUND = pathlib.Path(__file__).resolve().parents[1]
BUILDER = PLAYGROUND / "build.sh"
VALIDATOR = PLAYGROUND / "validate-build-output.py"
ROOT_FILES = (
    "app.js",
    "compiler-worker.js",
    "compiler.js",
    "examples.js",
    "highlight.js",
    "index.html",
    "overview.js",
    "playground.py",
    "style.css",
    "theme.js",
    "worker.js",
)


class BuildOutputGuardTests(unittest.TestCase):
    def setUp(self) -> None:
        self.temporary = tempfile.TemporaryDirectory(
            prefix="pyo3-playground-output-test-"
        )
        self.addCleanup(self.temporary.cleanup)
        self.temp = pathlib.Path(self.temporary.name)
        self.calls = self.temp / "python-calls.log"
        self.python = self.temp / "python"
        self.python.write_text(
            "#!/bin/sh\n"
            'printf \'%s\\n\' "$*" >> "${CALL_LOG:?}"\n'
            f'exec {sys.executable!r} "$@"\n',
            encoding="utf-8",
        )
        self.python.chmod(0o755)

    def make_generated_site(self, output: pathlib.Path) -> None:
        output.mkdir()
        for name in ROOT_FILES:
            (output / name).write_text(f"generated {name}\n", encoding="utf-8")
        examples = output / "examples"
        examples.mkdir()
        for name in (
            "greeting.py",
            "inventory.py",
            "orbit.py",
            "palette.py",
            "shapes.py",
        ):
            (examples / name).write_text(f"# {name}\n", encoding="utf-8")

        curated = output / "curated"
        archives = curated / "archives"
        archives.mkdir(parents=True)
        for name in ("app.js", "index.html", "style.css"):
            (curated / name).write_text(f"generated {name}\n", encoding="utf-8")
        examples_manifest = [
            {"id": ident, "archive": f"archives/{ident}.zip"}
            for ident in ("greeting", "palette", "shapes")
        ]
        (curated / "examples.json").write_text(
            json.dumps({"examples": examples_manifest}), encoding="utf-8"
        )
        for ident in ("greeting", "palette", "shapes"):
            (archives / f"{ident}.zip").write_bytes(b"generated archive\n")

        compiler = output / "compiler"
        compiler.mkdir()
        compiler_manifest = json.dumps(
            { "download_bytes": 1, "pyodide_version": "314.0.7"}
        ).encode()
        (compiler / "manifest.json").write_bytes(compiler_manifest)
        digest = hashlib.sha256(compiler_manifest).hexdigest()
        (compiler / "BUILD_TREE.sha256").write_text(
            f"{digest}  manifest.json\n", encoding="ascii"
        )

        wheels = output / "wheels"
        wheels.mkdir()
        wheel = (
            "pyo3_bindgen_playground-0.0.0-cp314-cp314-pyemscripten_2026_0_wasm32.whl"
        )
        (wheels / wheel).write_bytes(b"generated wheel\n")
        config = {
            "build": "a" * 40,
            "generator": "0.6.0",
            "generator_revision": "",
            "pyodide": "314.0.7",
            "pyodide_url": "https://cdn.jsdelivr.net/pyodide/v314.0.7/full/",
            "compiler": "compiler/manifest.json",
            "compiler_download_bytes": 1,
            "wheel": f"wheels/{wheel}",
        }
        (output / "playground.json").write_text(json.dumps(config), encoding="utf-8")

    def change_pyodide_version(self, output: pathlib.Path, version: str) -> None:
        config_path = output / "playground.json"
        config = json.loads(config_path.read_text(encoding="utf-8"))
        config["pyodide"] = version
        config["pyodide_url"] = f"https://cdn.jsdelivr.net/pyodide/v{version}/full/"
        config_path.write_text(json.dumps(config), encoding="utf-8")

        manifest_path = output / "compiler" / "manifest.json"
        manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
        manifest["pyodide_version"] = version
        encoded = json.dumps(manifest).encode()
        manifest_path.write_bytes(encoded)
        digest = hashlib.sha256(encoded).hexdigest()
        (output / "compiler" / "BUILD_TREE.sha256").write_text(
            f"{digest}  manifest.json\n", encoding="ascii"
        )

    def validate(self, output: pathlib.Path) -> subprocess.CompletedProcess[str]:
        return subprocess.run(
            [sys.executable, str(VALIDATOR), str(output)],
            text=True,
            capture_output=True,
        )

    def run_builder(self, output: pathlib.Path) -> subprocess.CompletedProcess[str]:
        env = {
            **os.environ,
            "PYTHON": str(self.python),
            "CALL_LOG": str(self.calls),
            "PLAYGROUND_NATIVE_CLI": "/bin/true",
        }
        return subprocess.run(
            [str(BUILDER), str(output)], env=env, text=True, capture_output=True
        )

    def assert_rejected_before_build(self, output: pathlib.Path) -> None:
        result = self.run_builder(output)
        self.assertNotEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertEqual(len(self.calls.read_text(encoding="utf-8").splitlines()), 1)

    def test_generated_site_without_delivery_notices_is_valid(self) -> None:
        output = self.temp / "generated-site"
        self.make_generated_site(output)
        result = self.validate(output)
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)

    def test_prior_pyodide_pin_is_valid_when_build_metadata_agrees(self) -> None:
        output = self.temp / "prior-pin-site"
        self.make_generated_site(output)
        self.change_pyodide_version(output, "313.1.0")
        result = self.validate(output)
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)

    def test_malformed_metadata_is_preserved_by_builder_guard(self) -> None:
        output = self.temp / "malformed-site"
        self.make_generated_site(output)
        config = output / "playground.json"
        config.write_text('{"pyodide_url": broken', encoding="utf-8")
        before = config.read_bytes()
        self.assert_rejected_before_build(output)
        self.assertEqual(config.read_bytes(), before)

    def test_unrecognized_root_entry_is_preserved_by_builder_guard(self) -> None:
        output = self.temp / "site-with-user-file"
        self.make_generated_site(output)
        sentinel = output / "README.user"
        sentinel.write_text("keep this file\n", encoding="utf-8")
        self.assert_rejected_before_build(output)
        self.assertEqual(sentinel.read_text(encoding="utf-8"), "keep this file\n")

    def test_unrecognized_managed_entry_is_preserved_by_builder_guard(self) -> None:
        output = self.temp / "site-with-managed-user-file"
        self.make_generated_site(output)
        sentinel = output / "examples" / "user.py"
        sentinel.write_text("keep this file\n", encoding="utf-8")
        self.assert_rejected_before_build(output)
        self.assertEqual(sentinel.read_text(encoding="utf-8"), "keep this file\n")

    def test_nested_symlink_is_preserved_by_builder_guard(self) -> None:
        output = self.temp / "site-with-link"
        self.make_generated_site(output)
        target = self.temp / "outside.txt"
        target.write_text("outside data\n", encoding="utf-8")
        link = output / "examples" / "outside.py"
        link.symlink_to(target)
        self.assert_rejected_before_build(output)
        self.assertTrue(link.is_symlink())
        self.assertEqual(target.read_text(encoding="utf-8"), "outside data\n")

    def test_pages_notices_are_preserved_and_not_replaceable(self) -> None:
        output = self.temp / "delivered-site"
        self.make_generated_site(output)
        notices = {
            "LICENSE-APACHE": b"apache notice\n",
            "LICENSE-MIT": b"mit notice\n",
            "THIRD_PARTY_NOTICES.txt": b"third-party notices\n",
        }
        for name, content in notices.items():
            (output / name).write_bytes(content)
        licenses = output / "THIRD_PARTY_LICENSES" / "package-1.0"
        licenses.mkdir(parents=True)
        license_file = licenses / "LICENSE-MIT"
        license_file.write_bytes(b"package license\n")
        self.assert_rejected_before_build(output)
        for name, content in notices.items():
            self.assertEqual((output / name).read_bytes(), content)
        self.assertEqual(license_file.read_bytes(), b"package license\n")

    def test_symlink_output_target_is_preserved(self) -> None:
        target = self.temp / "outside-output"
        target.mkdir()
        sentinel = target / "README.user"
        sentinel.write_text("keep this file\n", encoding="utf-8")
        output_link = self.temp / "output-link"
        output_link.symlink_to(target, target_is_directory=True)
        result = self.run_builder(output_link)
        self.assertNotEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertFalse(self.calls.exists())
        self.assertTrue(output_link.is_symlink())
        self.assertEqual(sentinel.read_text(encoding="utf-8"), "keep this file\n")


if __name__ == "__main__":
    unittest.main()
