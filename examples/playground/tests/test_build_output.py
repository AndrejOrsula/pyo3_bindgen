from __future__ import annotations

import hashlib
import importlib.util
import io
import json
import os
import pathlib
import re
import shutil
import subprocess
import sys
import tarfile
import tempfile
import unittest
import unittest.mock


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
    "zip.js",
)
# The portfolio's demo kit v1 (`static/demo-kit/v1/MANIFEST.json` in the
# AndrejOrsula.github.io repository) and the Inter font that `tokens.css` loads. The
# playground keeps byte-identical copies, so a drifted copy fails here.
DEMO_KIT_V1 = {
    "theme.js": (3858, "f4fbec7f0ac721f498451ed395ae8d8d553711e0731e99313b750146879bbc3f"),
    "tokens.css": (4639, "ce241c3377d7c6803a9489c1c2b035af7e855caabfdb69a70b0d5bae2688d5d2"),
    "fonts/Inter4.woff2": (167128, "90db58a72bb3f1db0fa52b78ea9db30932153807159b78453e664e99f1ded8d8"),
}
# Pyodide's core runtime, which the site serves itself under pyodide/.
PYODIDE_RUNTIME = (
    "pyodide.mjs",
    "pyodide.asm.mjs",
    "pyodide.asm.wasm",
    "python_stdlib.zip",
    "pyodide-lock.json",
)
PREPARE_VM = PLAYGROUND / "compiler" / "prepare-vm.py"
PREPARE_VM_SPEC = importlib.util.spec_from_file_location("prepare_vm", PREPARE_VM)
assert PREPARE_VM_SPEC is not None and PREPARE_VM_SPEC.loader is not None
prepare_vm = importlib.util.module_from_spec(PREPARE_VM_SPEC)
PREPARE_VM_SPEC.loader.exec_module(prepare_vm)
BUILD_COMPILER_SPEC = importlib.util.spec_from_file_location(
    "build_compiler", PLAYGROUND / "build-compiler.py"
)
assert BUILD_COMPILER_SPEC is not None and BUILD_COMPILER_SPEC.loader is not None
build_compiler = importlib.util.module_from_spec(BUILD_COMPILER_SPEC)
BUILD_COMPILER_SPEC.loader.exec_module(build_compiler)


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

    def make_generated_site(
        self, output: pathlib.Path, *, demo_kit: bool = False
    ) -> None:
        # The historical layout, which loaded the Pyodide runtime from jsDelivr;
        # `host_runtime` turns it into the current self-hosted layout.
        output.mkdir()
        for name in ROOT_FILES:
            (output / name).write_text(f"generated {name}\n", encoding="utf-8")
        if demo_kit:
            (output / "tokens.css").write_text("generated tokens\n", encoding="utf-8")
            fonts = output / "fonts"
            fonts.mkdir()
            (fonts / "Inter4.woff2").write_bytes(b"generated font\n")
            (fonts / "OFL.txt").write_text("font license\n", encoding="utf-8")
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
            {"download_bytes": 1, "pyodide_version": "314.0.8"}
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
            "pyodide": "314.0.8",
            "pyodide_url": "https://cdn.jsdelivr.net/pyodide/v314.0.8/full/",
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

    def host_runtime(self, output: pathlib.Path) -> str:
        """Self-hosts a stand-in Pyodide runtime and returns its pins file text."""
        runtime = output / "pyodide"
        runtime.mkdir()
        pins = ""
        for name in PYODIDE_RUNTIME:
            data = f"generated {name}\n".encode()
            (runtime / name).write_bytes(data)
            pins += f"{hashlib.sha256(data).hexdigest()}  {name}\n"
        config_path = output / "playground.json"
        config = json.loads(config_path.read_text(encoding="utf-8"))
        version = config["pyodide"]
        config["pyodide_url"] = "pyodide/"
        config["pyodide_packages_url"] = (
            f"https://cdn.jsdelivr.net/pyodide/v{version}/full/"
        )
        config_path.write_text(json.dumps(config), encoding="utf-8")
        return pins

    def validate_with_pins(
        self, output: pathlib.Path, version: str, pins: str
    ) -> subprocess.CompletedProcess[str]:
        """Runs a copy of the validator next to stand-in pins for `version`."""
        checker = self.temp / "checker"
        checker.mkdir(exist_ok=True)
        shutil.copy2(VALIDATOR, checker / VALIDATOR.name)
        (checker / f"pyodide-{version}.sha256").write_text(pins, encoding="ascii")
        return subprocess.run(
            [sys.executable, str(checker / VALIDATOR.name), str(output)],
            text=True,
            capture_output=True,
        )

    def address_wheel(self, output: pathlib.Path) -> tuple[pathlib.Path, str]:
        config_path = output / "playground.json"
        config = json.loads(config_path.read_text(encoding="utf-8"))
        wheel_path = output / config["wheel"]
        digest = hashlib.sha256(wheel_path.read_bytes()).hexdigest()
        addressed_path = output / "wheels" / digest / wheel_path.name
        addressed_path.parent.mkdir()
        wheel_path.replace(addressed_path)
        config["wheel"] = f"wheels/{digest}/{wheel_path.name}"
        config_path.write_text(json.dumps(config), encoding="utf-8")
        return addressed_path, digest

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

    def test_historical_generated_site_without_demo_kit_assets_is_valid(self) -> None:
        output = self.temp / "generated-site"
        self.make_generated_site(output)
        result = self.validate(output)
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)

    def test_generated_site_with_demo_kit_assets_is_valid(self) -> None:
        output = self.temp / "demo-kit-site"
        self.make_generated_site(output, demo_kit=True)
        result = self.validate(output)
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)

    def test_incomplete_demo_kit_assets_are_rejected(self) -> None:
        output = self.temp / "incomplete-demo-kit-site"
        self.make_generated_site(output, demo_kit=True)
        (output / "fonts" / "OFL.txt").unlink()
        result = self.validate(output)
        self.assertNotEqual(result.returncode, 0, result.stdout + result.stderr)

    def test_unrecognized_font_entry_is_preserved_by_builder_guard(self) -> None:
        output = self.temp / "site-with-user-font"
        self.make_generated_site(output, demo_kit=True)
        sentinel = output / "fonts" / "user.woff2"
        sentinel.write_bytes(b"keep this file\n")
        self.assert_rejected_before_build(output)
        self.assertEqual(sentinel.read_bytes(), b"keep this file\n")

    def test_font_symlink_is_preserved_by_builder_guard(self) -> None:
        output = self.temp / "site-with-font-link"
        self.make_generated_site(output, demo_kit=True)
        font = output / "fonts" / "Inter4.woff2"
        font.unlink()
        target = self.temp / "outside-font.woff2"
        target.write_bytes(b"outside data\n")
        font.symlink_to(target)
        self.assert_rejected_before_build(output)
        self.assertTrue(font.is_symlink())
        self.assertEqual(target.read_bytes(), b"outside data\n")

    def test_prior_pyodide_pin_is_valid_when_build_metadata_agrees(self) -> None:
        output = self.temp / "prior-pin-site"
        self.make_generated_site(output)
        self.change_pyodide_version(output, "313.1.0")
        result = self.validate(output)
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)

    def test_self_hosted_runtime_matching_its_pins_is_valid(self) -> None:
        output = self.temp / "self-hosted-site"
        self.make_generated_site(output, demo_kit=True)
        pins = self.host_runtime(output)
        result = self.validate_with_pins(output, "314.0.8", pins)
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)

    def test_tampered_runtime_file_is_rejected(self) -> None:
        output = self.temp / "self-hosted-site-with-tampered-runtime"
        self.make_generated_site(output, demo_kit=True)
        pins = self.host_runtime(output)
        (output / "pyodide" / "pyodide.asm.wasm").write_bytes(b"tampered\n")
        result = self.validate_with_pins(output, "314.0.8", pins)
        self.assertNotEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertIn(
            "Pyodide runtime file does not match its pin: pyodide.asm.wasm",
            result.stderr,
        )

    def test_missing_runtime_file_is_rejected(self) -> None:
        output = self.temp / "self-hosted-site-with-missing-runtime"
        self.make_generated_site(output, demo_kit=True)
        pins = self.host_runtime(output)
        (output / "pyodide" / "python_stdlib.zip").unlink()
        result = self.validate_with_pins(output, "314.0.8", pins)
        self.assertNotEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertIn("Pyodide runtime files do not match the pins", result.stderr)

    def test_runtime_not_matching_committed_pins_is_preserved(self) -> None:
        output = self.temp / "self-hosted-site-with-unpinned-runtime"
        self.make_generated_site(output, demo_kit=True)
        self.host_runtime(output)
        wasm = output / "pyodide" / "pyodide.asm.wasm"
        before = wasm.read_bytes()
        self.assert_rejected_before_build(output)
        self.assertEqual(wasm.read_bytes(), before)

    def test_content_addressed_wheel_is_valid(self) -> None:
        output = self.temp / "addressed-site"
        self.make_generated_site(output)
        wheel_path, _ = self.address_wheel(output)
        result = self.validate(output)
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertTrue(wheel_path.is_file())

    def test_content_addressed_wheel_hash_mismatch_is_preserved(self) -> None:
        output = self.temp / "addressed-site-with-mismatched-wheel"
        self.make_generated_site(output)
        wheel_path, _ = self.address_wheel(output)
        wheel_path.write_bytes(b"changed after addressing\n")
        before = wheel_path.read_bytes()
        self.assert_rejected_before_build(output)
        self.assertEqual(wheel_path.read_bytes(), before)

    def test_content_addressed_wheel_rejects_unrecognized_sibling(self) -> None:
        output = self.temp / "addressed-site-with-user-wheel"
        self.make_generated_site(output)
        wheel_path, _ = self.address_wheel(output)
        sentinel = wheel_path.parent / "user-file.whl"
        sentinel.write_bytes(b"keep this file\n")
        self.assert_rejected_before_build(output)
        self.assertEqual(sentinel.read_bytes(), b"keep this file\n")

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


class CargoRlibPackagingTests(unittest.TestCase):
    def test_cargo_artifacts_drive_target_rlib_package_and_notices(self) -> None:
        with tempfile.TemporaryDirectory(prefix="pyo3-cargo-artifacts-") as temporary:
            root = pathlib.Path(temporary)
            scratch, cache = root / "scratch", root / "cache"
            scratch.mkdir()
            emcc = root / "emcc"
            cargo_home = cache / "cargo-home"
            target = scratch / "cargo-target"
            target_root = target / "wasm32-unknown-emscripten"
            artifacts = (
                ("pyo3", target_root, "debug/build/pyo3/hash/out/libpyo3-hash.rlib"),
                ("libc", target_root, "debug/build/libc/hash/out/liblibc-hash.rlib"),
                ("target-lexicon", target, "debug/deps/libtarget_lexicon-host.rlib"),
                (
                    "pyo3_no_macros_rlib",
                    target_root,
                    "debug/deps/libpyo3_no_macros_rlib-anchor.rlib",
                ),
            )
            messages = []
            for name, base, relative in artifacts:
                path = base / relative
                path.parent.mkdir(parents=True, exist_ok=True)
                path.write_bytes(path.name.encode() + b"\n")
                messages.append(
                    json.dumps(
                        {
                            "reason": "compiler-artifact",
                            "target": {"name": name},
                            "filenames": [str(path)],
                        }
                    )
                )
            (target_root / "debug/build/libc/hash/out/libstray.rlib").write_bytes(b"unreported\n")

            rustc_result = subprocess.CompletedProcess(
                [], 0, "rustc 1.100.0 (test)\n", ""
            )
            emcc_result = subprocess.CompletedProcess([], 0, "emcc 5.0.3\n", "")
            cargo_result = subprocess.CompletedProcess(
                [], 0, "\n".join(messages) + "\n", ""
            )

            with (
                unittest.mock.patch.object(build_compiler.shutil, "which", return_value=str(emcc)),
                unittest.mock.patch.object(
                    build_compiler.subprocess,
                    "run",
                    side_effect=[rustc_result, emcc_result, cargo_result],
                ) as run,
            ):
                built = build_compiler.compile_pyo3(
                    scratch, cache, str(root / "rustc"), str(root / "cargo")
                )

            archive = root / "dependencies.tar.gz"
            self.assertEqual(
                build_compiler.deterministic_dependencies(built, archive),
                "libpyo3-hash.rlib",
            )
            with tarfile.open(archive, "r:gz") as packed:
                names = ["liblibc-hash.rlib", "libpyo3-hash.rlib"]
                self.assertEqual(packed.getnames(), names)
                self.assertEqual(
                    {name: packed.extractfile(name).read() for name in names},
                    {name: name.encode() + b"\n" for name in names},
                )
            self.assertIn(
                "--message-format=json-render-diagnostics",
                run.call_args_list[2].args[0],
            )

            license_bytes = b"libc notice\n"
            license_path = cargo_home / "registry/src/index/libc-0.2.191/LICENSE"
            license_path.parent.mkdir(parents=True)
            license_path.write_bytes(license_bytes)
            notice_pin = {
                "file": "LICENSE",
                "sha256": hashlib.sha256(license_bytes).hexdigest(),
                "bytes": len(license_bytes),
            }
            notice_pins = [
                {
                    **notice_pin,
                    "crate": "libc-0.2.191",
                    "destination": "libc-LICENSE",
                },
                {
                    **notice_pin,
                    "crate": "target-lexicon-0.13.6",
                    "destination": "target-lexicon-LICENSE",
                },
            ]
            copied = build_compiler.copy_cargo_notices(
                root / "output", cargo_home, notice_pins, built
            )
            self.assertEqual([path.name for path in copied], ["libc-LICENSE"])
            self.assertEqual(copied[0].read_bytes(), license_bytes)


class PyodidePinTests(unittest.TestCase):
    def test_build_version_has_pins_for_exactly_the_runtime(self) -> None:
        build = BUILDER.read_text(encoding="utf-8")
        versions = re.findall(r'^PYODIDE_VERSION="([^"]+)"$', build, re.MULTILINE)
        self.assertEqual(len(versions), 1, "build.sh pins one Pyodide version")
        pins = (PLAYGROUND / f"pyodide-{versions[0]}.sha256").read_text(
            encoding="ascii"
        )
        entries = [
            line.split("  ")
            for line in pins.splitlines()
            if line and not line.startswith("#")
        ]
        self.assertEqual(sorted(name for _, name in entries), sorted(PYODIDE_RUNTIME))
        for digest, name in entries:
            with self.subTest(file=name):
                self.assertRegex(digest, r"^[0-9a-f]{64}$")


class DemoKitParityTests(unittest.TestCase):
    def test_kit_copies_match_the_reviewed_release(self) -> None:
        for name, expected in DEMO_KIT_V1.items():
            with self.subTest(asset=name):
                data = (PLAYGROUND / "site" / name).read_bytes()
                self.assertEqual((len(data), hashlib.sha256(data).hexdigest()), expected)



class VmBuildEnvironmentTests(unittest.TestCase):
    def test_kernel_config_and_image_ignore_the_host_rust_compiler(self) -> None:
        with tempfile.TemporaryDirectory() as temporary:
            root = pathlib.Path(temporary)
            source = root / "fixture"
            source.mkdir()
            (source / "Makefile").write_text(
                "olddefconfig:\n"
                "\t@echo '$(ARCH) $(RUSTC)' > .config\n"
                "bzImage:\n"
                "\t@mkdir -p arch/x86/boot\n"
                "\t@echo '$(ARCH) $(RUSTC)' > arch/x86/boot/bzImage\n",
                encoding="ascii",
            )
            archive = root / "linux.tar.xz"
            with tarfile.open(archive, "w:xz") as package:
                package.add(source, arcname="linux")
            config = root / "input.config"
            config.write_bytes(b"CONFIG_EXAMPLE=y\n")

            kernel, original, effective = prepare_vm.build_linux_kernel(
                archive, config, root / "extract", {**os.environ, "RUSTC": "host-rustc"},
                root, shutil.which("make") or "make", 1,
            )

            guest_config = b"i386 false\n"
            self.assertEqual(original, hashlib.sha256(config.read_bytes()).hexdigest())
            self.assertEqual(effective, hashlib.sha256(guest_config).hexdigest())
            self.assertEqual(kernel.read_bytes(), guest_config)

    def test_task_local_loader_path_reaches_make_recipe_children(self) -> None:
        with tempfile.TemporaryDirectory(prefix="pyo3-vm-env-test-") as temporary:
            root = pathlib.Path(temporary)
            libdir = root / "pinned-lib"
            libdir.mkdir()
            tool_bin = root / "tool-bin"
            tool_bin.mkdir()
            m4 = tool_bin / "m4"
            m4.write_text(
                f"#!{sys.executable}\n"
                "import os\n"
                "import sys\n"
                f"expected = {str(libdir)!r}\n"
                "actual = os.environ.get('LD_LIBRARY_PATH')\n"
                "if actual != expected:\n"
                "    print(f'expected {expected}, got {actual!r}', file=sys.stderr)\n"
                "    raise SystemExit(1)\n"
                "print('task-local loader path reached m4')\n",
                encoding="utf-8",
            )
            m4.chmod(0o755)
            makefile = root / "Makefile"
            makefile.write_text("all:\n\t$(M4) --version\n", encoding="ascii")

            inherited = {**os.environ, "LD_LIBRARY_PATH": str(root / "inherited-lib")}
            base_env = prepare_vm.sanitized_build_environment(inherited)
            self.assertNotIn("LD_LIBRARY_PATH", base_env)
            tool_env = {
                **base_env,
                "PATH": os.pathsep.join((str(tool_bin), base_env.get("PATH", os.defpath))),
                "M4": str(m4),
                "LD_LIBRARY_PATH": str(libdir),
            }
            build_env = prepare_vm.clean_build_env({"env": tool_env}, root)
            output = prepare_vm.run_checked(
                [shutil.which("make") or "make"],
                root,
                build_env,
                "task-local-loader-path",
                root,
            )
            self.assertIn("task-local loader path reached m4", output)


class PinnedDownloadTests(unittest.TestCase):
    PAYLOAD = b"pinned input bytes\n"

    def setUp(self) -> None:
        self.temporary = tempfile.TemporaryDirectory(prefix="pyo3-playground-download-test-")
        self.addCleanup(self.temporary.cleanup)
        self.temp = pathlib.Path(self.temporary.name)
        self.cache = self.temp / "cache"
        self.cache.mkdir()
        self.item = {
            "file": "input.tar",
            "url": "https://example.invalid/input.tar",
            "bytes": len(self.PAYLOAD),
            "sha256": hashlib.sha256(self.PAYLOAD).hexdigest(),
        }

    def acquire(self) -> pathlib.Path:
        payload = self.PAYLOAD

        class Response(io.BytesIO):
            def __init__(self, request: object, timeout: float) -> None:
                super().__init__(payload)

        with unittest.mock.patch.object(build_compiler.urllib.request, "urlopen", Response):
            return build_compiler.acquire(self.cache, self.item)

    def test_download_does_not_follow_a_planted_staging_symlink(self) -> None:
        victim = self.temp / "victim"
        victim.write_bytes(b"unrelated\n")
        (self.cache / "input.tar.download").symlink_to(victim)

        target = self.acquire()

        self.assertEqual(victim.read_bytes(), b"unrelated\n")
        self.assertFalse(target.is_symlink())
        self.assertEqual(target.read_bytes(), self.PAYLOAD)
        self.assertEqual(
            sorted(path.name for path in self.cache.iterdir()),
            ["input.tar", "input.tar.download"],
        )

    def test_a_failed_download_leaves_no_staging_file(self) -> None:
        self.item["sha256"] = "0" * 64

        with self.assertRaisesRegex(RuntimeError, "download hash or size mismatch"):
            self.acquire()

        self.assertEqual(list(self.cache.iterdir()), [])


if __name__ == "__main__":
    unittest.main()
