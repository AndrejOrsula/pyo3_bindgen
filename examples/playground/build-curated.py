#!/usr/bin/env python3
"""Build deterministic, native-generated starter crates for the curated examples."""

from __future__ import annotations

import argparse
import hashlib
import json
import os
from pathlib import Path
import stat
import subprocess
import sys
import tempfile
import zipfile


PYTHON_VERSION = "3.14.2"
PYO3_VERSION = "0.30.1"
STARTER_VERSION = "0.1.0"
ZIP_TIME = (1980, 1, 1, 0, 0, 0)
LOCK_TEMPLATE = Path(__file__).resolve().parent / "curated" / "Cargo.lock"
OUTPUT_MARKER = ".curated-generated"
FIXTURE_DIR = Path(__file__).resolve().parent / "site" / "examples"
ROOT = Path(__file__).resolve().parents[2]

EXAMPLES = (
    {
        "id": "greeting",
        "title": "Greeting",
        "starter_title": "Optional arguments",
        "summary": "Call greet for Ada and let Python use its default Hello prefix.",
        "options": ["--no-traverse-submodules", "--call-builders"],
        "limitations": [
            "The bindings call the embedded Python implementation and do not make it faster.",
            "Regeneration imports trusted Python source with the native generator.",
        ],
        "call": "greeting",
        "expected_output": "greeting: Hello, Ada!",
    },
    {
        "id": "shapes",
        "title": "Shapes",
        "starter_title": "Shared shape behaviour",
        "summary": "Use a generated subclass constructor and inherited method through Rust.",
        "options": ["--no-traverse-submodules"],
        "limitations": [
            "Generated wrappers still invoke Python methods at runtime.",
            "Regeneration imports trusted Python source with the native generator.",
        ],
        "call": "shapes",
        "expected_output": "shapes: Circle with area 12.57",
    },
    {
        "id": "palette",
        "title": "Palette",
        "starter_title": "Python enums",
        "summary": "Pass generated enum values into a Python function and inspect its result.",
        "options": ["--no-traverse-submodules"],
        "limitations": [
            "Python enum objects remain part of the runtime call path.",
            "Regeneration requires Python 3.14.2 and trusted fixture source.",
        ],
        "call": "palette",
        "expected_output": "palette: yellow",
    },
)


class BuildError(RuntimeError):
    pass


def run(
    command: list[str],
    *,
    env: dict[str, str] | None = None,
    cwd: Path | None = None,
    timeout: int = 600,
) -> subprocess.CompletedProcess[str]:
    result = subprocess.run(
        command,
        text=True,
        capture_output=True,
        env=env,
        cwd=cwd,
        timeout=timeout,
        check=False,
    )
    if result.returncode:
        detail = result.stderr.strip() or result.stdout.strip()
        raise BuildError(f"command failed ({result.returncode}): {command!r}\n{detail}")
    return result


def canonical(path: str | os.PathLike[str]) -> Path:
    return Path(path).expanduser().resolve(strict=True)


def source_digest() -> str:
    digest = hashlib.sha256()
    paths = [ROOT / "Cargo.toml", ROOT / "Cargo.lock"]
    paths.extend(ROOT / name for name in ("rust-toolchain", "rust-toolchain.toml", ".cargo/config", ".cargo/config.toml"))
    paths = [path for path in paths if path.is_file()]
    paths.extend(path for path in (ROOT / "crates").rglob("*") if path.is_file())
    for path in sorted(paths, key=lambda item: item.relative_to(ROOT).as_posix()):
        relative = path.relative_to(ROOT).as_posix().encode("utf-8")
        content = path.read_bytes()
        digest.update(len(relative).to_bytes(8, "big"))
        digest.update(relative)
        digest.update(len(content).to_bytes(8, "big"))
        digest.update(content)
    return digest.hexdigest()


def file_digest(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as stream:
        for chunk in iter(lambda: stream.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def build_native_cli(cli: Path, python_selection: Path) -> tuple[str, str]:
    profile = cli.parent.name
    suffix = ".exe" if os.name == "nt" else ""
    if profile not in {"debug", "release"} or cli.name != f"pyo3_bindgen{suffix}":
        raise BuildError("--cli must be the Cargo target debug/release pyo3_bindgen executable")
    target = cli.parent.parent
    before = source_digest()
    environment = os.environ.copy()
    environment["PYO3_PYTHON"] = str(python_selection)
    environment["CARGO_TARGET_DIR"] = str(target)
    command = ["cargo", "build", "--locked", "-p", "pyo3_bindgen_cli"]
    if profile == "release":
        command.append("--release")
    run(command, env=environment, cwd=ROOT)
    after = source_digest()
    if before != after:
        raise BuildError("generator source changed while the native CLI was being built; retry on a stable checkout")
    if not cli.is_file() or not os.access(cli, os.X_OK):
        raise BuildError(f"Cargo did not produce an executable at --cli: {cli}")
    return after, file_digest(cli)


def doctor(cli: Path, python: Path, source_sha256: str, executable_sha256: str) -> dict[str, object]:
    if file_digest(cli) != executable_sha256:
        raise BuildError("native CLI changed after its source-bound build")
    completed = run([str(cli), "doctor", "--json", "--initialize"], timeout=60)
    try:
        document = json.loads(completed.stdout)
        build = document["build"]
        build_python = build["python"]
        runtime = document["inspection"]["runtime"]
    except (json.JSONDecodeError, KeyError, TypeError) as error:
        raise BuildError(f"native CLI doctor returned an unexpected document: {error}") from error
    if document.get("kind") != "pyo3_bindgen.doctor":
        raise BuildError("native CLI doctor document has an unsupported kind")
    if document.get("status") != "ok" or document.get("inspection", {}).get("status") != "completed":
        raise BuildError("native CLI doctor did not verify a usable linked Python runtime")
    if build_python.get("implementation") != "CPython" or runtime.get("implementation") != "cpython":
        raise BuildError("curated starters require a native CLI linked to CPython")
    if build_python.get("version") != "3.14" or not str(runtime.get("version", "")).startswith(PYTHON_VERSION):
        raise BuildError(f"native CLI must be linked to exact Python {PYTHON_VERSION}")
    if build_python.get("free_threaded") is not False or build_python.get("target_abi") != "CPython-gil_enabled-3.14":
        raise BuildError("curated starters require the GIL-enabled CPython 3.14 ABI")
    built_executable = build_python.get("executable")
    runtime_prefixes = [
        runtime.get("prefix", {}).get("value"),
        runtime.get("base_prefix", {}).get("value"),
    ]
    if not built_executable or not any(runtime_prefixes):
        raise BuildError("native CLI doctor did not report both build and linked-runtime paths")
    expected_prefix = python.parent.parent
    linked_prefixes = {
        canonical(prefix)
        for prefix in runtime_prefixes
        if prefix is not None and Path(prefix).exists()
    }
    if canonical(built_executable) != python or expected_prefix not in linked_prefixes:
        raise BuildError("native CLI build selection and linked runtime do not match the requested Python installation")
    if build.get("pyo3_version") != PYO3_VERSION:
        raise BuildError(f"native CLI uses PyO3 {build.get('pyo3_version')}, expected {PYO3_VERSION}")
    return {
        "version": build["generator_version"],
        "pyo3": build["pyo3_version"],
        "source_sha256": source_sha256,
    }


def rust_main(example: dict[str, object]) -> str:
    ident = str(example["id"])
    if ident == "greeting":
        body = '''        let greeting = greeting::greet_builder(py, "Ada")?.call()?;
        assert_eq!(greeting, "Hello, Ada!");
        println!("greeting: {greeting}");'''
    elif ident == "shapes":
        body = '''        use shapes::ShapeMethods;
        let circle = shapes::Circle::new(py, 2.0)?;
        let description = ShapeMethods::describe(&circle, py)?;
        assert_eq!(description, "Circle with area 12.57");
        println!("shapes: {description}");'''
    elif ident == "palette":
        body = '''        let colour = palette::Colour::Red;
        let green = palette::Colour::Green;
        let mixed = palette::mix(py, &colour, &green)?;
        assert_eq!(mixed, "yellow");
        println!("palette: {mixed}");'''
    else:
        raise BuildError(f"unknown curated example {ident!r}")

    return f'''use pyo3::{{prelude::*, types::PyModule}};
use std::ffi::CString;

include!("bindings.rs");

fn main() -> PyResult<()> {{
    Python::attach(|py| {{
        let source = CString::new(include_str!("../{ident}.py"))
            .expect("fixture source contains no NUL byte");
        let filename = CString::new("{ident}.py").expect("static filename contains no NUL byte");
        let module_name = CString::new("{ident}").expect("static module name contains no NUL byte");
        let module = PyModule::from_code(
            py,
            source.as_c_str(),
            filename.as_c_str(),
            module_name.as_c_str(),
        )?;
        py.import("sys")?.getattr("modules")?.set_item("{ident}", module)?;
{body}
        Ok(())
    }})
}}
'''


def cargo_toml() -> str:
    return f'''[package]
name = "pyo3_bindgen_curated_starter"
version = "{STARTER_VERSION}"
edition = "2024"
publish = false

[dependencies]
pyo3 = {{ version = "={PYO3_VERSION}", features = ["auto-initialize"] }}

[workspace]
'''


def starter_readme(example: dict[str, object], options: list[str], generator: dict[str, object]) -> str:
    ident = str(example["id"])
    opts = " ".join(options)
    limitations = "\n".join(f"- {item}" for item in example["limitations"])
    return f'''# {example.get('starter_title', example['title'])}

Precomputed starter generated by pyo3_bindgen {generator['version']} using Python {PYTHON_VERSION} and PyO3 {PYO3_VERSION}.

Run the executable consumer with `cargo run --locked`. It embeds `{ident}.py`, calls the generated binding, asserts the result, and prints:

```text
{example['expected_output']}
```

This starter runs without the generator. Regeneration requires a matching `pyo3_bindgen` {generator['version']} executable built natively against Python {PYTHON_VERSION}. Obtain the matching release or source from [pyo3_bindgen](https://github.com/AndrejOrsula/pyo3_bindgen) when available; if it is not yet public, keep using the included bindings.

With that executable available, regenerate `src/bindings.rs` from this directory:

```sh
PYTHONPATH=. pyo3_bindgen --module-name {ident} {opts} --output src/bindings.rs
```

The fixture and every imported dependency must be trusted because live generation imports and introspects Python code. The checked-in generated output is a precomputed snapshot; this starter does not include the generator as a Cargo dependency.

Limitations:

{limitations}
'''


def write_zip(path: Path, files: dict[str, bytes]) -> None:
    with zipfile.ZipFile(path, "w", compression=zipfile.ZIP_DEFLATED, compresslevel=9) as archive:
        for name in sorted(files):
            info = zipfile.ZipInfo(name, date_time=ZIP_TIME)
            info.create_system = 3
            info.external_attr = (stat.S_IFREG | 0o644) << 16
            info.compress_type = zipfile.ZIP_DEFLATED
            info.flag_bits = 0
            archive.writestr(info, files[name], compress_type=zipfile.ZIP_DEFLATED, compresslevel=9)


def check_output_directory(output: Path) -> None:
    if output.is_symlink():
        raise BuildError("output directory must not be a symlink")
    output.mkdir(parents=True, exist_ok=True)
    allowed = {OUTPUT_MARKER, "examples.json", "archives"}
    unexpected = sorted(entry.name for entry in output.iterdir() if entry.name not in allowed)
    if unexpected:
        raise BuildError(f"refusing to write into output directory with unfamiliar entries: {unexpected}")
    existing = list(output.iterdir())
    marker = output / OUTPUT_MARKER
    if existing and (not marker.is_file() or marker.is_symlink() or marker.read_text(encoding="utf-8") != "pyo3_bindgen curated output\n"):
        raise BuildError("refusing to replace an unmarked, non-empty output directory")
    archives = output / "archives"
    if archives.exists():
        if archives.is_symlink() or not archives.is_dir():
            raise BuildError("archives output must be a real directory")
        unexpected_archives = sorted(entry.name for entry in archives.iterdir() if entry.name not in {f"{item['id']}.zip" for item in EXAMPLES})
        if unexpected_archives:
            raise BuildError(f"refusing to replace unfamiliar archive outputs: {unexpected_archives}")
        if any(entry.is_symlink() or not entry.is_file() for entry in archives.iterdir()):
            raise BuildError("archive output directory contains a non-regular file")
    manifest = output / "examples.json"
    if manifest.exists() and (manifest.is_symlink() or not manifest.is_file()):
        raise BuildError("examples.json output must be a regular file")


def generate(cli: Path, python: Path, python_selection: Path, output: Path, verify: bool) -> None:
    if not LOCK_TEMPLATE.is_file():
        raise BuildError(f"missing checked-in starter lock template: {LOCK_TEMPLATE}")
    check_output_directory(output)
    source_sha256, executable_sha256 = build_native_cli(cli, python_selection)
    provenance = doctor(cli, python, source_sha256, executable_sha256)
    archives_dir = output / "archives"
    items: list[dict[str, object]] = []
    with tempfile.TemporaryDirectory(prefix="pyo3-bindgen-curated-") as temporary:
        scratch = Path(temporary)
        generated_archives: dict[str, bytes] = {}
        configured_target = os.environ.get("PYO3_BINDGEN_CURATED_CARGO_TARGET_DIR")
        cargo_target = Path(configured_target).expanduser().resolve() if configured_target else scratch / "cargo-target"
        for example in EXAMPLES:
            if file_digest(cli) != executable_sha256:
                raise BuildError("native CLI changed during curated generation")
            ident = str(example["id"])
            source_path = FIXTURE_DIR / f"{ident}.py"
            source = source_path.read_text(encoding="utf-8")
            generated = scratch / f"{ident}-bindings.rs"
            environment = os.environ.copy()
            environment["PYTHONPATH"] = str(FIXTURE_DIR)
            environment["PYTHONDONTWRITEBYTECODE"] = "1"
            command = [
                str(cli),
                "--module-name",
                ident,
                "--no-traverse-submodules",
            ]
            if ident == "greeting":
                command.append("--call-builders")
            command.extend(["--output", str(generated)])
            run(command, env=environment)
            bindings = generated.read_text(encoding="utf-8")
            main = rust_main(example)
            files = {
                "Cargo.lock": LOCK_TEMPLATE.read_bytes(),
                "Cargo.toml": cargo_toml().encode(),
                "README.md": starter_readme(example, list(example["options"]), provenance).encode(),
                f"{ident}.py": source.encode(),
                "src/bindings.rs": bindings.encode(),
                "src/main.rs": main.encode(),
            }
            archive_path = scratch / f"{ident}.zip"
            write_zip(archive_path, files)
            generated_archives[f"{ident}.zip"] = archive_path.read_bytes()
            if verify:
                crate = scratch / ident
                (crate / "src").mkdir(parents=True)
                for name, content in files.items():
                    target = crate / name
                    target.parent.mkdir(parents=True, exist_ok=True)
                    target.write_bytes(content)
                cargo_environment = os.environ.copy()
                cargo_environment["PYO3_PYTHON"] = str(python_selection)
                cargo_environment["CARGO_TARGET_DIR"] = str(cargo_target)
                checked = run(
                    ["cargo", "run", "--locked", "--quiet", "--manifest-path", str(crate / "Cargo.toml")],
                    env=cargo_environment,
                    timeout=1800,
                )
                actual_output = checked.stdout.rstrip("\n")
                if actual_output != example["expected_output"]:
                    raise BuildError(
                        f"{ident} consumer printed {actual_output!r}; expected {example['expected_output']!r}"
                    )
            items.append(
                {
                    "id": ident,
                    "title": example["title"],
                    "summary": example["summary"],
                    "python": source,
                    "rust": bindings,
                    "call": main,
                    "expected_output": example["expected_output"],
                    "options": list(example["options"]),
                    "limitations": list(example["limitations"]),
                    "archive": f"archives/{ident}.zip",
                }
            )
    if source_digest() != source_sha256:
        raise BuildError("generator source changed during curated generation; retry on a stable checkout")
    if file_digest(cli) != executable_sha256:
        raise BuildError("native CLI changed during curated generation")
    manifest = {
        "generator": provenance,
        "python": PYTHON_VERSION,
        "examples": items,
    }
    encoded = (json.dumps(manifest, ensure_ascii=False, indent=2) + "\n").encode("utf-8")
    archives_dir.mkdir(exist_ok=True)
    for name, content in generated_archives.items():
        (archives_dir / name).write_bytes(content)
    (output / "examples.json").write_bytes(encoded)
    (output / OUTPUT_MARKER).write_text("pyo3_bindgen curated output\n", encoding="utf-8")


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--cli", required=True, type=Path, help="Cargo target debug/release pyo3_bindgen executable")
    parser.add_argument("--output", required=True, type=Path, help="new or previous curated output directory")
    parser.add_argument("--python", type=Path, default=Path(sys.executable), help="exact Python 3.14.2 executable")
    parser.add_argument("--verify", action="store_true", help="compile and run every starter with Cargo --locked")
    args = parser.parse_args()
    try:
        python_selection = args.python.expanduser().absolute()
        python = canonical(python_selection)
        if sys.version_info[:3] != (3, 14, 2):
            raise BuildError(f"builder must run under Python {PYTHON_VERSION}; got {sys.version.split()[0]}")
        if canonical(sys.executable) != python:
            raise BuildError("builder interpreter and --python must be the same executable")
        cli = canonical(args.cli)
        if not os.access(cli, os.X_OK):
            raise BuildError(f"native CLI is not executable: {cli}")
        output = args.output.expanduser().absolute()
        generate(cli, python, python_selection, output, args.verify)
    except (BuildError, OSError, subprocess.SubprocessError) as error:
        print(f"build-curated: {error}", file=sys.stderr)
        return 1
    print(f"curated examples built in {output}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
