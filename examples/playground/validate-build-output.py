#!/usr/bin/env python3
"""Validate that a playground build output is safe for replacement."""

from __future__ import annotations

import hashlib
import json
import re
import sys
from pathlib import Path, PurePosixPath


ROOT_FILES = {
    "app.js",
    "compiler-worker.js",
    "compiler.js",
    "examples.js",
    "highlight.js",
    "index.html",
    "overview.js",
    "playground.json",
    "playground.py",
    "style.css",
    "theme.js",
    "worker.js",
    "zip.js",
}
PAGE_EXAMPLES = {"greeting.py", "inventory.py", "orbit.py", "palette.py", "shapes.py"}
CURATED_FILES = {"app.js", "examples.json", "index.html", "style.css"}
CURATED_IDS = {"greeting", "palette", "shapes"}
FONT_FILES = {"Inter4.woff2", "OFL.txt"}
# Pyodide's core runtime, which current output serves itself under pyodide/.
PYODIDE_RUNTIME = {
    "pyodide.mjs",
    "pyodide.asm.mjs",
    "pyodide.asm.wasm",
    "python_stdlib.zip",
    "pyodide-lock.json",
}
CONFIG_FIELDS = {
    "build",
    "generator",
    "generator_revision",
    "pyodide",
    "pyodide_url",
    "compiler",
    "compiler_download_bytes",
    "wheel",
}


class InvalidBuild(ValueError):
    pass


def require(condition: bool, message: str) -> None:
    if not condition:
        raise InvalidBuild(message)


def regular_file(path: Path) -> bool:
    return path.is_file() and not path.is_symlink()


def regular_dir(path: Path) -> bool:
    return path.is_dir() and not path.is_symlink()


def entries(path: Path) -> set[str]:
    return {item.name for item in path.iterdir()}


def unique_object(pairs: list[tuple[str, object]]) -> dict[str, object]:
    result: dict[str, object] = {}
    for key, value in pairs:
        require(key not in result, f"duplicate JSON key: {key}")
        result[key] = value
    return result


def validate_compiler(
    root: Path, expected_download_bytes: object, expected_pyodide: str
) -> None:
    compiler = root / "compiler"
    require(regular_dir(compiler), "compiler must be a real directory")
    sums_path = compiler / "BUILD_TREE.sha256"
    require(regular_file(sums_path), "compiler build tree checksum is missing")
    declared: dict[str, str] = {}
    declared_dirs: set[str] = set()
    try:
        lines = sums_path.read_text(encoding="ascii").splitlines()
        for line in lines:
            match = re.fullmatch(r"([0-9a-f]{64})  ([^\s]+)", line)
            require(match is not None, "compiler build tree checksum is malformed")
            digest, relative = match.groups()
            path = PurePosixPath(relative)
            require(
                not path.is_absolute()
                and ".." not in path.parts
                and "\\" not in relative
                and path.as_posix() == relative
                and relative != "BUILD_TREE.sha256",
                "unsafe compiler checksum path",
            )
            require(relative not in declared, "duplicate compiler checksum path")
            declared[relative] = digest
            declared_dirs.update(
                parent.as_posix() for parent in path.parents if parent.as_posix() != "."
            )
    except (OSError, UnicodeError) as error:
        raise InvalidBuild("compiler build tree checksum is unreadable") from error
    require(bool(declared), "compiler build tree checksum is empty")

    actual: set[str] = set()
    actual_dirs: set[str] = set()
    for path in compiler.rglob("*"):
        require(
            not path.is_symlink(),
            f"symlink in compiler output: {path.relative_to(compiler)}",
        )
        if path.is_file():
            actual.add(path.relative_to(compiler).as_posix())
        else:
            require(
                path.is_dir(),
                f"non-regular compiler entry: {path.relative_to(compiler)}",
            )
            actual_dirs.add(path.relative_to(compiler).as_posix())
    require(
        actual == set(declared) | {"BUILD_TREE.sha256"},
        "compiler output has missing or unrecognized files",
    )
    require(
        actual_dirs == declared_dirs, "compiler output has unrecognized directories"
    )
    for relative, expected in declared.items():
        path = compiler.joinpath(*PurePosixPath(relative).parts)
        require(
            regular_file(path),
            f"compiler checksum target is not a regular file: {relative}",
        )
        hasher = hashlib.sha256()
        with path.open("rb") as stream:
            for chunk in iter(lambda: stream.read(1024 * 1024), b""):
                hasher.update(chunk)
        digest = hasher.hexdigest()
        require(
            digest == expected,
            f"compiler file does not match its build checksum: {relative}",
        )

    try:
        manifest = json.loads(
            (compiler / "manifest.json").read_text(encoding="utf-8"),
            object_pairs_hook=unique_object,
        )
    except (OSError, UnicodeError, json.JSONDecodeError) as error:
        raise InvalidBuild("compiler manifest is malformed") from error
    require(
        isinstance(manifest, dict),
        "compiler manifest is invalid",
    )
    require(
        manifest.get("download_bytes") == expected_download_bytes,
        "compiler byte total does not match site metadata",
    )
    require(
        manifest.get("pyodide_version") == expected_pyodide,
        "compiler Pyodide version does not match site metadata",
    )


def pyodide_pins(version: str) -> dict[str, str]:
    """Reads the committed SHA-256 pins of one Pyodide version's core runtime."""
    path = Path(__file__).resolve().parent / f"pyodide-{version}.sha256"
    try:
        lines = path.read_text(encoding="ascii").splitlines()
    except (OSError, UnicodeError) as error:
        raise InvalidBuild(f"no Pyodide {version} runtime pins") from error
    pins: dict[str, str] = {}
    for line in lines:
        if line.startswith("#"):
            continue
        match = re.fullmatch(r"([0-9a-f]{64})  (\S+)", line)
        require(
            match is not None and match.group(2) not in pins,
            "Pyodide runtime pins are malformed",
        )
        assert match is not None
        pins[match.group(2)] = match.group(1)
    require(set(pins) == PYODIDE_RUNTIME, "Pyodide runtime pins are incomplete")
    return pins


def validate_pyodide_runtime(root: Path, version: str) -> None:
    pins = pyodide_pins(version)
    runtime = root / "pyodide"
    require(regular_dir(runtime), "pyodide must be a real directory")
    require(
        entries(runtime) == set(pins), "Pyodide runtime files do not match the pins"
    )
    for name, expected in pins.items():
        path = runtime / name
        require(
            regular_file(path), f"Pyodide runtime entry is not a regular file: {name}"
        )
        hasher = hashlib.sha256()
        with path.open("rb") as stream:
            for chunk in iter(lambda: stream.read(1024 * 1024), b""):
                hasher.update(chunk)
        require(
            hasher.hexdigest() == expected,
            f"Pyodide runtime file does not match its pin: {name}",
        )


def validate_curated(root: Path) -> None:
    curated = root / "curated"
    require(regular_dir(curated), "curated must be a real directory")
    require(
        entries(curated) == CURATED_FILES | {"archives"},
        "curated output has unrecognized entries",
    )
    for name in CURATED_FILES:
        path = curated / name
        require(
            regular_file(path) and path.stat().st_size > 0,
            f"curated entry is not a nonempty regular file: {name}",
        )
    archives = curated / "archives"
    require(regular_dir(archives), "curated archives must be a real directory")
    try:
        manifest = json.loads(
            (curated / "examples.json").read_text(encoding="utf-8"),
            object_pairs_hook=unique_object,
        )
    except (OSError, UnicodeError, json.JSONDecodeError) as error:
        raise InvalidBuild("curated examples manifest is malformed") from error
    examples = manifest.get("examples") if isinstance(manifest, dict) else None
    require(isinstance(examples, list), "curated examples manifest schema is invalid")
    ids: set[str] = set()
    for item in examples:
        require(isinstance(item, dict), "curated example entry is malformed")
        ident = item.get("id")
        require(
            isinstance(ident, str) and ident in CURATED_IDS and ident not in ids,
            "curated example id is invalid",
        )
        ids.add(ident)
        require(
            item.get("archive") == f"archives/{ident}.zip",
            "curated archive path is invalid",
        )
    require(ids == CURATED_IDS, "curated example set is incomplete")
    require(
        entries(archives) == {f"{ident}.zip" for ident in CURATED_IDS},
        "curated archives have unrecognized entries",
    )
    for archive in archives.iterdir():
        require(
            regular_file(archive) and archive.stat().st_size > 0,
            f"curated archive is not a nonempty regular file: {archive.name}",
        )


def validate(root: Path) -> bool:
    require(not root.is_symlink(), "output directory is a symlink")
    require(regular_dir(root), "output is not a real directory")
    if not entries(root):
        return False

    required = ROOT_FILES | {"examples", "curated", "compiler", "wheels"}
    kit_assets = {"tokens.css", "fonts"}
    # Historical output loaded the whole Pyodide runtime from jsDelivr.
    self_hosted = "pyodide" in entries(root)
    require(
        entries(root) <= required | kit_assets | {"pyodide"},
        "output contains unrecognized entries",
    )
    require(entries(root) >= required, "playground output is incomplete")
    require(
        entries(root) & kit_assets in (set(), kit_assets),
        "demo-kit assets are incomplete",
    )
    for name in ROOT_FILES:
        path = root / name
        require(
            regular_file(path) and path.stat().st_size > 0,
            f"output entry is not a nonempty regular file: {name}",
        )
    if "tokens.css" in entries(root):
        tokens = root / "tokens.css"
        require(
            regular_file(tokens) and tokens.stat().st_size > 0,
            "demo-kit tokens are not a nonempty regular file",
        )
        fonts = root / "fonts"
        require(regular_dir(fonts), "fonts must be a real directory")
        require(entries(fonts) == FONT_FILES, "font output has unrecognized entries")
        for name in FONT_FILES:
            path = fonts / name
            require(
                regular_file(path) and path.stat().st_size > 0,
                f"font entry is not a nonempty regular file: {name}",
            )

    try:
        config = json.loads(
            (root / "playground.json").read_text(encoding="utf-8"),
            object_pairs_hook=unique_object,
        )
    except (OSError, UnicodeError, json.JSONDecodeError) as error:
        raise InvalidBuild("playground.json is malformed") from error
    require(isinstance(config, dict), "playground.json must be an object")
    require(
        set(config)
        == (CONFIG_FIELDS | {"pyodide_packages_url"} if self_hosted else CONFIG_FIELDS),
        "playground.json fields are invalid",
    )
    require(
        isinstance(config["build"], str)
        and re.fullmatch(r"[0-9a-f]{40}(?:-dirty)?", config["build"]) is not None,
        "playground build revision is invalid",
    )
    require(
        isinstance(config["generator"], str)
        and re.fullmatch(r"[0-9]+\.[0-9]+\.[0-9]+", config["generator"]) is not None,
        "generator version is invalid",
    )
    require(
        config["generator_revision"] == ""
        or (
            isinstance(config["generator_revision"], str)
            and re.fullmatch(r"[0-9a-f]{40}", config["generator_revision"]) is not None
        ),
        "generator revision is invalid",
    )
    pyodide = config["pyodide"]
    cdn = f"https://cdn.jsdelivr.net/pyodide/v{pyodide}/full/"
    require(
        isinstance(pyodide, str)
        and re.fullmatch(r"[0-9]+\.[0-9]+\.[0-9]+", pyodide) is not None
        and (
            config["pyodide_url"] == "pyodide/"
            and config["pyodide_packages_url"] == cdn
            if self_hosted
            else config["pyodide_url"] == cdn
        ),
        "Pyodide metadata is invalid",
    )
    require(
        config["compiler"] == "compiler/manifest.json",
        "compiler metadata path is invalid",
    )
    require(
        type(config["compiler_download_bytes"]) is int
        and config["compiler_download_bytes"] > 0,
        "compiler byte total is invalid",
    )
    wheel = config["wheel"]
    legacy_wheel = (
        re.fullmatch(r"wheels/(pyo3_bindgen_playground-[A-Za-z0-9._+-]+\.whl)", wheel)
        if isinstance(wheel, str)
        else None
    )
    addressed_wheel = (
        re.fullmatch(
            r"wheels/([0-9a-f]{64})/(pyo3_bindgen_playground-[A-Za-z0-9._+-]+\.whl)",
            wheel,
        )
        if isinstance(wheel, str)
        else None
    )
    require(
        legacy_wheel is not None or addressed_wheel is not None,
        "wheel path is invalid",
    )

    examples = root / "examples"
    require(
        regular_dir(examples) and entries(examples) == PAGE_EXAMPLES,
        "page examples do not match the generated set",
    )
    require(
        all(
            regular_file(examples / name) and (examples / name).stat().st_size > 0
            for name in PAGE_EXAMPLES
        ),
        "page examples contain non-regular or empty files",
    )
    wheels = root / "wheels"
    require(regular_dir(wheels), "wheels must be a real directory")
    if legacy_wheel is not None:
        wheel_name = legacy_wheel.group(1)
        require(
            entries(wheels) == {wheel_name},
            "wheel output does not match playground.json",
        )
        wheel_path = wheels / wheel_name
    else:
        assert addressed_wheel is not None
        wheel_digest, wheel_name = addressed_wheel.groups()
        require(
            entries(wheels) == {wheel_digest},
            "wheel output does not match playground.json",
        )
        wheel_dir = wheels / wheel_digest
        require(
            regular_dir(wheel_dir) and entries(wheel_dir) == {wheel_name},
            "addressed wheel directory does not match playground.json",
        )
        wheel_path = wheel_dir / wheel_name
    require(
        regular_file(wheel_path) and wheel_path.stat().st_size > 0,
        "playground wheel is not a nonempty regular file",
    )
    if addressed_wheel is not None:
        hasher = hashlib.sha256()
        with wheel_path.open("rb") as stream:
            for chunk in iter(lambda: stream.read(1024 * 1024), b""):
                hasher.update(chunk)
        require(
            hasher.hexdigest() == addressed_wheel.group(1),
            "addressed wheel directory does not match wheel bytes",
        )

    validate_curated(root)
    validate_compiler(root, config["compiler_download_bytes"], pyodide)
    if self_hosted:
        validate_pyodide_runtime(root, pyodide)
    for path in root.rglob("*"):
        require(
            not path.is_symlink(),
            f"symlink in playground output: {path.relative_to(root)}",
        )
    return True


def main() -> int:
    if len(sys.argv) != 2:
        print("usage: validate-build-output.py OUTPUT_DIR", file=sys.stderr)
        return 2
    try:
        earlier = validate(Path(sys.argv[1]))
    except (InvalidBuild, OSError) as error:
        print(f"invalid playground output: {error}", file=sys.stderr)
        return 1
    print(
        "validated earlier playground build" if earlier else "empty playground output"
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
