#!/usr/bin/env python3
"""Build and pin the browser Rust compiler assets for the Playground."""

from __future__ import annotations

import argparse
import base64
import binascii
import contextlib
import gzip
import hashlib
import html
import io
import json
import os
from pathlib import Path, PurePosixPath
import re
import shutil
import subprocess
import sys
import tarfile
import tempfile
import urllib.request


ROOT = Path(__file__).resolve().parent
PINS_PATH = ROOT / "compiler" / "assets.json"
CHUNK_BYTES = 16 * 1024 * 1024
MAX_DOWNLOAD_BYTES = 500 * 1024 * 1024
MAX_ASSET_BYTES = 16 * 1024 * 1024
MAX_NOTICE_EXTRACT_BYTES = 64 * 1024
MAX_GIT_FILE_BYTES = 100 * 1024 * 1024
MAX_COMPILER_TREE_BYTES = 1_000_000_000


def sha256(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as stream:
        for block in iter(lambda: stream.read(1024 * 1024), b""):
            digest.update(block)
    return digest.hexdigest()


def verify_file(path: Path, pin: dict[str, object], label: str) -> None:
    if not path.is_file():
        raise RuntimeError(f"missing {label}: {path}")
    byte_count = pin.get("bytes")
    if byte_count is not None and path.stat().st_size != int(byte_count):
        raise RuntimeError(f"{label} byte count mismatch: {path}")
    expected_sha256 = pin.get("sha256")
    if expected_sha256 and sha256(path) != expected_sha256:
        raise RuntimeError(f"{label} SHA-256 mismatch: {path}")
    expected_sha512 = pin.get("sha512")
    if expected_sha512:
        digest = hashlib.sha512(path.read_bytes()).digest()
        if base64.b64encode(digest).decode("ascii") != expected_sha512:
            raise RuntimeError(f"{label} SHA-512 mismatch: {path}")


def validate_pin_metadata(pins: dict[str, object]) -> None:
    """Reject incomplete or unsafe acquisition declarations before cache setup."""
    inputs = pins.get("inputs")
    sources = pins.get("sources")
    notices = pins.get("notices")
    archive_notices = pins.get("archive_notices")
    cargo_notices = pins.get("cargo_notices", [])
    if not isinstance(inputs, dict) or not isinstance(sources, list) or not isinstance(notices, list):
        raise RuntimeError("asset pins must declare input, source, and notice collections")
    if not isinstance(archive_notices, list) or not isinstance(cargo_notices, list):
        raise RuntimeError("archive and Cargo notice pins must be lists")

    source_by_file: dict[str, dict[str, object]] = {}
    cache_files: dict[str, tuple[object, object]] = {}

    def safe_relative(value: object, label: str) -> PurePosixPath:
        if not isinstance(value, str) or not value:
            raise RuntimeError(f"{label} must be a nonempty relative path")
        path = PurePosixPath(value)
        if path.is_absolute() or ".." in path.parts or "." in path.parts:
            raise RuntimeError(f"{label} is not a safe relative path: {value}")
        return path

    def check_digest(item: dict[str, object], label: str) -> None:
        sha256_pin = item.get("sha256")
        sha512_pin = item.get("sha512")
        if bool(sha256_pin) == bool(sha512_pin):
            raise RuntimeError(f"{label} must declare exactly one SHA-256 or SHA-512 pin")
        digest = sha256_pin if sha256_pin else sha512_pin
        if sha256_pin:
            valid_digest = isinstance(digest, str) and re.fullmatch(r"[0-9a-f]{64}", digest)
        else:
            try:
                valid_digest = isinstance(digest, str) and len(base64.b64decode(digest, validate=True)) == 64
            except (binascii.Error, ValueError):
                valid_digest = False
        if not valid_digest:
            raise RuntimeError(f"{label} has an invalid content hash")
        count = item.get("bytes")
        if count is not None and (type(count) is not int or count < 0):
            raise RuntimeError(f"{label} has an invalid byte count")
        if count is None and not sha512_pin:
            raise RuntimeError(f"{label} has no pinned byte count")

    def check_file_pin(item: object, label: str, *, allow_local: bool) -> dict[str, object]:
        if not isinstance(item, dict):
            raise RuntimeError(f"{label} must be an object")
        filename = item.get("file")
        filename_path = safe_relative(filename, f"{label} file")
        if len(filename_path.parts) != 1:
            raise RuntimeError(f"{label} file must be a basename")
        check_digest(item, label)
        url = item.get("url")
        local = item.get("local")
        if bool(url) == bool(local):
            raise RuntimeError(f"{label} must declare exactly one URL or local input")
        if url and (not isinstance(url, str) or not url.startswith("https://")):
            raise RuntimeError(f"{label} has an invalid HTTPS URL")
        if local:
            if not allow_local:
                raise RuntimeError(f"{label} may not use a local input")
            relative = safe_relative(local, f"{label} local path")
            path = (ROOT / Path(*relative.parts)).resolve()
            if ROOT.resolve() not in path.parents:
                raise RuntimeError(f"{label} local path escapes the playground")
            verify_file(path, item, label)
        if item.get("bytes") is not None:
            identity = (item.get("sha256") or item.get("sha512"), item.get("bytes"))
            prior = cache_files.setdefault(str(filename), identity)
            if prior != identity:
                raise RuntimeError(f"conflicting pins use cache filename {filename!r}")
        return item

    for name, item in inputs.items():
        check_file_pin(item, f"input {name}", allow_local=False)
    for item in sources:
        label = item.get("file") if isinstance(item, dict) else item
        source_pin = check_file_pin(item, f"source {label}", allow_local=True)
        source_file = str(source_pin["file"])
        if source_file in source_by_file:
            raise RuntimeError(f"duplicate source filename: {source_file}")
        source_by_file[source_file] = source_pin

    destinations: set[str] = set()
    for item in notices:
        if not isinstance(item, dict):
            raise RuntimeError("notice pin must be an object")
        label = f"notice {item.get('file')}"
        safe_relative(item.get("destination"), f"{label} destination")
        destination = str(item["destination"])
        if destination in destinations:
            raise RuntimeError(f"duplicate notice destination: {destination}")
        destinations.add(destination)
        check_digest(item, label)
        methods = [field for field in ("url", "local", "input") if item.get(field)]
        if len(methods) != 1:
            raise RuntimeError(f"{label} must declare exactly one URL, local path, or verified source input")
        if "input" not in item:
            check_file_pin(item, label, allow_local=True)
            continue
        input_name = item["input"]
        if not isinstance(input_name, str) or input_name not in source_by_file:
            raise RuntimeError(f"{label} references an undeclared source input")
        extract = item.get("extract")
        if not isinstance(extract, dict) or set(extract) != {"offset", "bytes", "append_final_lf"}:
            raise RuntimeError(f"{label} has invalid extraction metadata")
        offset = extract["offset"]
        extract_bytes = extract["bytes"]
        if (
            type(offset) is not int
            or type(extract_bytes) is not int
            or offset < 0
            or extract_bytes <= 0
            or extract_bytes > MAX_NOTICE_EXTRACT_BYTES
            or offset + extract_bytes > int(source_by_file[input_name]["bytes"])
            or extract["append_final_lf"] is not True
            or item.get("bytes") != extract_bytes + 1
        ):
            raise RuntimeError(f"{label} has an invalid bounded excerpt range or terminator")

    archive_inputs = set(inputs)
    archive_inputs.update(source_by_file)
    for item in archive_notices:
        if not isinstance(item, dict):
            raise RuntimeError("archive notice pin must be an object")
        label = f"archive notice {item.get('destination')}"
        if item.get("input") not in archive_inputs:
            raise RuntimeError(f"{label} references an undeclared archive input")
        member = item.get("member")
        if not isinstance(member, str) or not member:
            raise RuntimeError(f"{label} has no archive member selector")
        for member_part in member.split("!"):
            safe_relative(member_part, f"{label} member selector")
        safe_relative(item.get("destination"), f"{label} destination")
        if item["destination"] in destinations:
            raise RuntimeError(f"duplicate notice destination: {item['destination']}")
        destinations.add(str(item["destination"]))
        check_digest(item, label)

    for item in cargo_notices:
        if not isinstance(item, dict):
            raise RuntimeError("Cargo notice pin must be an object")
        label = f"Cargo notice {item.get('crate')}"
        filename = safe_relative(item.get("file"), f"{label} file")
        if len(filename.parts) != 1:
            raise RuntimeError(f"{label} file must be a basename")
        safe_relative(item.get("destination"), f"{label} destination")
        if item["destination"] in destinations:
            raise RuntimeError(f"duplicate notice destination: {item['destination']}")
        destinations.add(str(item["destination"]))
        check_digest(item, label)
        if not isinstance(item.get("crate"), str) or not item["crate"]:
            raise RuntimeError(f"{label} has no locked crate identity")


def validate_cargo_notice_lock(cargo_notices: list[dict[str, object]], lock_path: Path) -> None:
    """Require a Cargo notice pin for a locked package name to carry that package's locked version."""
    lock = lock_path.read_text(encoding="utf-8")
    locked: dict[str, set[str]] = {}
    for name, version in re.findall(r'^name = "([^"]+)"\nversion = "([^"]+)"$', lock, re.MULTILINE):
        locked.setdefault(name, set()).add(version)
    for item in cargo_notices:
        name, _, version = str(item["crate"]).rpartition("-")
        if name in locked and version not in locked[name]:
            raise RuntimeError(
                f"Cargo notice {item['crate']} does not match {lock_path.name} "
                f"({name} {', '.join(sorted(locked[name]))})"
            )


def brotli_decompress(data: bytes) -> bytes:
    node = shutil.which("node")
    if not node:
        raise RuntimeError("Node.js from the pinned Emscripten environment is required for Brotli input")
    decoder = (
        "const z=require('node:zlib');let a=[];"
        "process.stdin.on('data',x=>a.push(x));"
        "process.stdin.on('end',()=>process.stdout.write(z.brotliDecompressSync(Buffer.concat(a))))"
    )
    return subprocess.run([node, "-e", decoder], input=data, check=True, capture_output=True).stdout


def acquire(cache: Path, item: dict[str, object]) -> Path:
    name = str(item["file"])
    expected_sha = item.get("sha256")
    expected_bytes = item.get("bytes")
    expected_sha512 = item.get("sha512")
    if not expected_sha and not expected_sha512:
        raise RuntimeError(f"input {name} has no immutable checksum")
    local = item.get("local")
    if local is not None:
        target = ROOT / str(local)
        if not target.is_file():
            raise RuntimeError(f"missing pinned local input: {target}")
        size = target.stat().st_size
        actual_sha = sha256(target)
        if (expected_bytes is not None and size != int(expected_bytes)) or (
            expected_sha and actual_sha != expected_sha
        ):
            raise RuntimeError(f"local input mismatch for {name}: {size} bytes {actual_sha}")
        return target
    target = cache / name
    if not target.is_file():
        url = item.get("url")
        if not isinstance(url, str) or not url:
            raise RuntimeError(
                f"missing pinned input {target}; provide it through --cache-dir"
            )
        target.parent.mkdir(parents=True, exist_ok=True)
        digest = hashlib.sha256()
        count = 0
        request = urllib.request.Request(url, headers={"User-Agent": "pyo3-bindgen-playground-builder"})
        # A fresh exclusive name: a predictable staging path could be a planted symlink.
        descriptor, temporary_name = tempfile.mkstemp(
            dir=target.parent, prefix=f".{target.name}.", suffix=".download"
        )
        temporary = Path(temporary_name)
        try:
            with os.fdopen(descriptor, "wb") as stream, urllib.request.urlopen(
                request, timeout=60
            ) as response:
                while block := response.read(1024 * 1024):
                    count += len(block)
                    if count > MAX_DOWNLOAD_BYTES:
                        raise RuntimeError(f"pinned input exceeds download cap: {name}")
                    digest.update(block)
                    stream.write(block)
        except BaseException:
            temporary.unlink(missing_ok=True)
            raise
        if (expected_bytes is not None and count != int(expected_bytes)) or (
            expected_sha and digest.hexdigest() != expected_sha
        ):
            temporary.unlink(missing_ok=True)
            raise RuntimeError(f"download hash or size mismatch for {name}")
        if expected_sha512:
            if base64.b64encode(hashlib.sha512(temporary.read_bytes()).digest()).decode("ascii") != expected_sha512:
                temporary.unlink(missing_ok=True)
                raise RuntimeError(f"download SHA-512 mismatch for {name}")
        temporary.replace(target)

    size = target.stat().st_size
    actual_sha = sha256(target)
    if (expected_bytes is not None and size != int(expected_bytes)) or (
        expected_sha and actual_sha != expected_sha
    ):
        raise RuntimeError(
            f"cached input mismatch for {name}: got {size} bytes {actual_sha}; "
            f"expected {expected_bytes} bytes {expected_sha}"
        )
    if expected_sha512:
        digest = hashlib.sha512(target.read_bytes()).digest()
        if base64.b64encode(digest).decode("ascii") != expected_sha512:
            raise RuntimeError(f"SHA-512 integrity mismatch for {name}")
    return target


def safe_members(archive: tarfile.TarFile) -> list[tarfile.TarInfo]:
    members = archive.getmembers()
    for member in members:
        path = PurePosixPath(member.name)
        if path.is_absolute() or ".." in path.parts or not (member.isfile() or member.isdir()):
            raise RuntimeError(f"unsafe or unsupported archive member: {member.name}")
    return members


def extract_member(archive_path: Path, member_suffix: str, destination: Path) -> None:
    with tarfile.open(archive_path, "r:gz") as archive:
        members = safe_members(archive)
        match = [member for member in members if member.name.endswith(member_suffix)]
        if len(match) != 1 or not match[0].isfile():
            raise RuntimeError(f"expected one {member_suffix!r} in {archive_path.name}")
        source = archive.extractfile(match[0])
        if source is None:
            raise RuntimeError(f"cannot read {match[0].name}")
        destination.parent.mkdir(parents=True, exist_ok=True)
        with destination.open("wb") as output:
            shutil.copyfileobj(source, output)


def extract_prefix(archive_path: Path, prefix: str, destination: Path) -> None:
    with tarfile.open(archive_path, "r:gz") as archive:
        members = safe_members(archive)
        selected = [member for member in members if member.name.startswith(prefix)]
        if not selected:
            raise RuntimeError(f"archive has no {prefix!r} tree: {archive_path.name}")
        for member in selected:
            relative = PurePosixPath(member.name).relative_to(prefix)
            if not relative.parts or not member.isfile() or relative.suffix != ".js":
                continue
            target = destination.joinpath(*relative.parts)
            target.parent.mkdir(parents=True, exist_ok=True)
            source = archive.extractfile(member)
            if source is None:
                raise RuntimeError(f"cannot read {member.name}")
            with target.open("wb") as output:
                shutil.copyfileobj(source, output)


def extract_rust_runtime(inputs: dict[str, Path], scratch: Path) -> Path:
    rust = scratch / "rust-install"
    rust.mkdir()
    compiler_root = scratch / "rustc-archive"
    compiler_root.mkdir()
    with tarfile.open(inputs["rustc_archive"], "r:xz") as archive:
        archive.extractall(compiler_root, filter="data")
    installer = next(compiler_root.glob("*/install.sh"), None)
    if installer is None:
        raise RuntimeError("official Rust compiler archive lacks install.sh")
    subprocess.run(
        [str(installer), f"--prefix={rust}", "--components=rustc", "--disable-ldconfig"],
        cwd=installer.parent,
        check=True,
        stdout=subprocess.DEVNULL,
    )
    std_root = scratch / "rust-std-archive"
    std_root.mkdir()
    with tarfile.open(inputs["rust_std"], "r:xz") as archive:
        archive.extractall(std_root, filter="data")
    installer = next(std_root.glob("*/install.sh"), None)
    if installer is None:
        raise RuntimeError("official Emscripten std archive lacks install.sh")
    subprocess.run(
        [str(installer), f"--prefix={rust}", "--components=rust-std-wasm32-unknown-emscripten", "--disable-ldconfig"],
        cwd=installer.parent,
        check=True,
        stdout=subprocess.DEVNULL,
    )
    runtime = scratch / "runtime-tree"
    runtime.mkdir()
    payload_rust = runtime / "rust"
    (payload_rust / "bin").mkdir(parents=True)
    shutil.copy2(rust / "bin" / "rustc", payload_rust / "bin" / "rustc")
    (payload_rust / "lib").mkdir()
    drivers = sorted((rust / "lib").glob("librustc_driver-*.so"))
    if len(drivers) != 1:
        raise RuntimeError(f"expected one pinned rustc driver, found {[path.name for path in drivers]}")
    shutil.copy2(drivers[0], payload_rust / "lib" / drivers[0].name)
    target_std = rust / "lib" / "rustlib" / "wasm32-unknown-emscripten"
    if not target_std.is_dir():
        raise RuntimeError("installed Rust target standard library is missing")
    target_destination = payload_rust / "lib" / "rustlib" / "wasm32-unknown-emscripten"
    target_destination.parent.mkdir(parents=True)
    shutil.copytree(target_std, target_destination, symlinks=False)
    lib = runtime / "lib"
    lib.mkdir(parents=True)
    for key in ("libc6", "libgcc_s1", "zlib1g"):
        package_root = scratch / f"{key}-deb"
        package_root.mkdir()
        extract_deb(inputs[key], package_root)
        candidates = sorted(path for path in package_root.rglob("*") if path.is_file() and path.name in {
            "ld-linux.so.2", "libc.so.6", "libdl.so.2", "libm.so.6", "libpthread.so.0",
            "librt.so.1", "libgcc_s.so.1", "libz.so.1",
        })
        for source in candidates:
            shutil.copy2(source, lib / source.name)
    expected = {"rust/bin/rustc", f"rust/lib/{drivers[0].name}", "lib/ld-linux.so.2", "lib/libc.so.6", "lib/libgcc_s.so.1", "lib/libz.so.1"}
    missing = sorted(name for name in expected if not (runtime / name).is_file())
    if missing:
        raise RuntimeError(f"Rust runtime preparation missed required files: {missing}")
    archive = scratch / "runtime.tar.gz"
    raw_archive = scratch / "runtime.tar"
    with tarfile.open(raw_archive, "w", format=tarfile.PAX_FORMAT) as output:
        for source in sorted(runtime.rglob("*"), key=lambda path: path.relative_to(runtime).as_posix()):
            relative = source.relative_to(runtime).as_posix()
            metadata = tarfile.TarInfo(relative)
            metadata.type = tarfile.DIRTYPE if source.is_dir() else tarfile.REGTYPE
            metadata.size = source.stat().st_size if source.is_file() else 0
            metadata.mtime = 0
            metadata.uid = metadata.gid = 0
            metadata.uname = metadata.gname = ""
            metadata.mode = source.stat().st_mode & 0o777
            data = source.open("rb") if source.is_file() else None
            output.addfile(metadata, data)
            if data is not None:
                data.close()
    with raw_archive.open("rb") as source, archive.open("wb") as target:
        with gzip.GzipFile(filename="", mode="wb", fileobj=target, mtime=0, compresslevel=9) as compressed:
            shutil.copyfileobj(source, compressed)
    return archive


def extract_deb(deb: Path, destination: Path) -> None:
    data = None
    with deb.open("rb") as archive:
        if archive.read(8) != b"!<arch>\n":
            raise RuntimeError(f"invalid Debian ar package: {deb.name}")
        while header := archive.read(60):
            if len(header) != 60 or header[58:60] != b"`\n":
                raise RuntimeError(f"invalid ar member in {deb.name}")
            name = header[:16].decode("ascii").strip().rstrip("/")
            size = int(header[48:58].decode("ascii").strip())
            content = archive.read(size)
            if len(content) != size:
                raise RuntimeError(f"truncated ar member {name} in {deb.name}")
            if name.startswith("data.tar"):
                data = content
                break
            if size % 2:
                archive.read(1)
    if data is None:
        raise RuntimeError(f"Debian package lacks data.tar: {deb.name}")
    with tarfile.open(fileobj=io.BytesIO(data), mode="r:*") as archive:
        members = archive.getmembers()
        for member in members:
            relative = PurePosixPath(member.name)
            if relative.is_absolute() or ".." in relative.parts:
                raise RuntimeError(f"unsafe Debian package member: {member.name}")
            target = destination.joinpath(*relative.parts)
            if member.isdir():
                target.mkdir(parents=True, exist_ok=True)
            elif member.issym():
                link = PurePosixPath(member.linkname)
                if link.is_absolute() or ".." in link.parts:
                    raise RuntimeError(f"unsafe Debian package symlink: {member.name} -> {member.linkname}")
                target.parent.mkdir(parents=True, exist_ok=True)
                target.symlink_to(member.linkname)
            else:
                if not member.isfile():
                    continue
                target.parent.mkdir(parents=True, exist_ok=True)
                source = archive.extractfile(member)
                if source is None:
                    raise RuntimeError(f"cannot read Debian package member {member.name}")
                with target.open("wb") as output:
                    shutil.copyfileobj(source, output)


def chunks(path: Path, output: Path, relative_prefix: str) -> list[dict[str, object]]:
    records = []
    with path.open("rb") as stream:
        index = 0
        while block := stream.read(CHUNK_BYTES):
            relative = f"{relative_prefix}/part-{index:03d}.bin"
            destination = output / relative
            destination.parent.mkdir(parents=True, exist_ok=True)
            destination.write_bytes(block)
            records.append({"path": relative, "sha256": hashlib.sha256(block).hexdigest(), "bytes": len(block)})
            index += 1
    if not records:
        raise RuntimeError(f"cannot chunk empty input: {path}")
    return records


def verify_output(output: Path, manifest: dict[str, object]) -> tuple[int, int]:
    root = output.resolve()
    checked = []

    def verify_asset(asset: dict[str, object], *, chunk: bool = False) -> Path:
        relative = PurePosixPath(str(asset["path"]))
        if relative.is_absolute() or ".." in relative.parts:
            raise RuntimeError(f"unsafe output manifest path: {relative}")
        path = (root / Path(*relative.parts)).resolve()
        if not path.is_relative_to(root) or not path.is_file():
            raise RuntimeError(f"manifest asset missing or outside compiler tree: {relative}")
        size = path.stat().st_size
        if size != int(asset["bytes"]) or sha256(path) != asset["sha256"]:
            raise RuntimeError(f"manifest asset checksum mismatch: {relative}")
        if chunk and size > MAX_ASSET_BYTES:
            raise RuntimeError(f"manifest chunk exceeds 16 MiB: {relative}")
        checked.append(path)
        return path

    chunk_groups = []
    for group in (manifest["runtime"]["chunks"], manifest["dependencies"]["chunks"], manifest["linker"]["chunks"]):
        paths = [verify_asset(item, chunk=True) for item in group]
        chunk_groups.append(paths)
    vm = manifest["v86"]
    verify_asset(vm["wasm"])
    for key in ("bios", "kernel", "initrd"):
        if vm.get(key):
            verify_asset(vm[key])
    for path in (root / vm["module"], root / manifest["wasi_module"]):
        if not path.is_file():
            raise RuntimeError(f"manifest vendor module missing: {path.relative_to(root)}")
        checked.append(path)
    wasi_root = (root / manifest["wasi_module"]).parent
    checked.extend(path for path in wasi_root.rglob("*") if path.is_file() and path not in checked)
    for module in wasi_root.rglob("*.js"):
        source = module.read_text(encoding="utf-8")
        imports = re.findall(r"(?:from\s*|import\s*\()\s*['\"](\./[^'\"]+)['\"]", source)
        for imported in imports:
            target = (module.parent / imported).resolve()
            if not target.is_relative_to(wasi_root) or not target.is_file():
                raise RuntimeError(f"WASI module import is missing or escapes vendor tree: {module.name}: {imported}")

    runtime_tar = gzip.decompress(b"".join(path.read_bytes() for path in chunk_groups[0]))
    with tarfile.open(fileobj=io.BytesIO(runtime_tar), mode="r:") as archive:
        members = safe_members(archive)
        names = {member.name for member in members}
        if "hello.rs" in names or not {"rust", "lib"}.issubset(names):
            raise RuntimeError("filtered Rust runtime archive has an unexpected file set")
    dependencies_tar = gzip.decompress(b"".join(path.read_bytes() for path in chunk_groups[1]))
    with tarfile.open(fileobj=io.BytesIO(dependencies_tar), mode="r:") as archive:
        members = safe_members(archive)
        names = {PurePosixPath(member.name).name for member in members if member.isfile()}
        if manifest["dependencies"]["pyo3_rlib"] not in names:
            raise RuntimeError("PyO3 rlib is absent from dependency archive")
    linker = gzip.decompress(b"".join(path.read_bytes() for path in chunk_groups[2]))
    if len(linker) != manifest["linker"]["bytes"] or hashlib.sha256(linker).hexdigest() != manifest["linker"]["sha256"]:
        raise RuntimeError("decompressed linker checksum mismatch")

    license_root = root / "licenses"
    source_index_path = license_root / "sources" / "index.json"
    source_index = json.loads(source_index_path.read_text(encoding="utf-8"))
    for item in source_index:
        digest = hashlib.sha256()
        total = 0
        for name in item["parts"]:
            relative = PurePosixPath(name)
            if relative.is_absolute() or ".." in relative.parts:
                raise RuntimeError(f"unsafe source part path: {name}")
            part = (license_root / "sources" / Path(*relative.parts)).resolve()
            if not part.is_relative_to(license_root) or not part.is_file() or part.stat().st_size > CHUNK_BYTES:
                raise RuntimeError(f"source part missing or oversized: {name}")
            with part.open("rb") as stream:
                while block := stream.read(1024 * 1024):
                    digest.update(block)
                    total += len(block)
        if digest.hexdigest() != item["sha256"] or total != int(item["bytes"]):
            raise RuntimeError(f"corresponding source parts do not reassemble: {item['file']}")
    sums = license_root / "sources" / "SHA256SUMS"
    for line in sums.read_text(encoding="ascii").splitlines():
        expected, relative_text = line.split("  ", 1)
        relative = PurePosixPath(relative_text)
        if relative.is_absolute() or ".." in relative.parts:
            raise RuntimeError(f"unsafe license checksum path: {relative_text}")
        path = (license_root / Path(*relative.parts)).resolve()
        if not path.is_relative_to(license_root) or not path.is_file() or sha256(path) != expected:
            raise RuntimeError(f"license/source checksum mismatch: {relative_text}")

    for line in (root / "BUILD_TREE.sha256").read_text(encoding="ascii").splitlines():
        expected, relative_text = line.split("  ", 1)
        relative = PurePosixPath(relative_text)
        if relative.is_absolute() or ".." in relative.parts:
            raise RuntimeError(f"unsafe provenance checksum path: {relative_text}")
        path = (root / Path(*relative.parts)).resolve()
        if not path.is_relative_to(root) or not path.is_file() or sha256(path) != expected:
            raise RuntimeError(f"provenance checksum mismatch: {relative_text}")

    download_bytes = sum(path.stat().st_size for path in checked)
    if download_bytes != int(manifest["download_bytes"]):
        raise RuntimeError("compiler download byte total does not match manifest assets")
    all_files = [path for path in root.rglob("*") if path.is_file()]
    total_bytes = sum(path.stat().st_size for path in all_files)
    maximum_file = max((path.stat().st_size for path in all_files), default=0)
    if maximum_file > MAX_GIT_FILE_BYTES:
        raise RuntimeError(f"compiler output contains an oversized file: {maximum_file} bytes")
    if total_bytes >= MAX_COMPILER_TREE_BYTES:
        raise RuntimeError(f"compiler output exceeds 1 GB: {total_bytes} bytes")
    return total_bytes, maximum_file


def deterministic_dependencies(libraries: list[Path], destination: Path) -> str:
    if not libraries:
        raise RuntimeError("Cargo emitted no dependency Rust libraries")
    pyo3 = [path for path in libraries if path.name.startswith("libpyo3-")]
    if len(pyo3) != 1:
        raise RuntimeError(f"expected one PyO3 rlib; found {[path.name for path in pyo3]}")
    tar_buffer = io.BytesIO()
    with tarfile.open(fileobj=tar_buffer, mode="w", format=tarfile.USTAR_FORMAT) as archive:
        for library in libraries:
            metadata = tarfile.TarInfo(library.name)
            metadata.size = library.stat().st_size
            metadata.mtime = 0
            metadata.uid = metadata.gid = 0
            metadata.uname = metadata.gname = ""
            metadata.mode = 0o644
            with library.open("rb") as source:
                archive.addfile(metadata, source)
    raw = tar_buffer.getvalue()
    with destination.open("wb") as output:
        with gzip.GzipFile(filename="", mode="wb", fileobj=output, mtime=0, compresslevel=9) as compressed:
            compressed.write(raw)
    return pyo3[0].name


def make_notices(output: Path, assets: dict[str, object]) -> None:
    license_dir = output / "licenses"
    sources_dir = license_dir / "sources"
    sources_dir.mkdir(parents=True, exist_ok=True)
    notice_lines = [
        "Third-party notices for the browser Rust compiler",
        "",
        "This directory accompanies the browser compiler assets. It includes",
        "the exact source archives and license files listed in SHA256SUMS.",
        "",
        "Rust 1.100.0 is distributed under MIT OR Apache-2.0. Its bundled",
        "COPYRIGHT and full component notices are preserved in this directory.",
        "PyO3 0.30.1 and every locked Rust dependency retain their license",
        "files. v86, SeaBIOS, the browser WASI shim, Linux, BusyBox, and LLD",
        "retain their upstream notices. Debian runtime library notices and",
        "corresponding sources retain Debian metadata and patches.",
        "",
        "The Rust source archive is split into ordered .part-NNN files. Join",
        "them in order before extraction. Each source and notice hash is in",
        "sources/index.json and SHA256SUMS.",
        "",
        "The browser VM bundles glibc. Its corresponding source and Rust",
        "compiler source archives and Debian patches are included. The VM's",
        "standalone build recipe, pinned inputs, configs, init script, and",
        "tool wrapper are available in VM_BUILD.md, assets.json,",
        "prepare-vm.py, and provenance/.",
        "The runtime libraries are separate manifest chunks and can be",
        "replaced together with updated chunk hashes and manifest metadata.",
        "The LLD wasm module is checksum-pinned from the upstream release",
        "asset. Its source/build metadata is in BUILD_PROVENANCE.json; the",
        "upstream recipe has mutable refs, so this package does not claim",
        "that the workflow reproduces the release binary bit-for-bit.",
        "",
    ]
    (license_dir / "THIRD_PARTY_NOTICES.txt").write_text("\n".join(notice_lines), encoding="utf-8")
    provenance = assets.get("linker_provenance")
    if provenance:
        (license_dir / "BUILD_PROVENANCE.json").write_text(
            json.dumps({"linker": provenance}, indent=2, sort_keys=True) + "\n",
            encoding="utf-8",
        )
    source_index = json.loads((sources_dir / "index.json").read_text(encoding="utf-8"))
    source_rows = []
    for item in source_index:
        links = " ".join(
            f'<a href="sources/{part}">{part}</a>' for part in item["parts"]
        )
        source_rows.append(
            f'<li><code>{item["file"]}</code> ({item["bytes"]} bytes, '
            f'<code>{item["sha256"]}</code>): {links} '
            + (f'<a href="{html.escape(item["url"], quote=True)}">upstream source</a>' if item.get("url") else html.escape(item.get("origin", "")))
            + "</li>"
        )
    notice_rows = []
    notice_files = list((license_dir / "notices").rglob("*"))
    notice_files.extend(path for path in license_dir.iterdir() if path.is_file() and path.name not in {"README.html", "THIRD_PARTY_NOTICES.txt"})
    for notice in sorted(notice_files):
        if notice.is_file():
            relative = notice.relative_to(license_dir).as_posix()
            notice_rows.append(f'<li><a href="{relative}">{relative}</a></li>')
    document_html = """<!doctype html>
<html lang="en"><meta charset="utf-8"><title>Browser compiler licenses</title>
<h1>Browser compiler licenses and corresponding sources</h1>
<p>Third-party notices are in <a href="THIRD_PARTY_NOTICES.txt">THIRD_PARTY_NOTICES.txt</a>.
Build pins and LLD provenance are in <a href="BUILD_PROVENANCE.json">BUILD_PROVENANCE.json</a>.
The standalone VM recipe is in <a href="../VM_BUILD.md">VM_BUILD.md</a>,
with its pinned inputs in <a href="../assets.json">assets.json</a>.
Individual license files are linked below. File hashes are listed
in <a href="sources/SHA256SUMS">SHA256SUMS</a>.</p>
<h2>Corresponding source archives</h2><ul>
""" + "\n".join(source_rows) + "\n</ul><h2>License and notice files</h2><ul>\n" + "\n".join(notice_rows) + "\n</ul></html>\n"
    (license_dir / "README.html").write_text(document_html, encoding="utf-8")
    source_lines = []
    for relative in sorted(path for path in license_dir.rglob("*") if path.is_file()):
        if relative.name == "SHA256SUMS":
            continue
        source_lines.append(f"{sha256(relative)}  {relative.relative_to(license_dir).as_posix()}")
    (sources_dir / "SHA256SUMS").write_text("\n".join(source_lines) + "\n", encoding="ascii")


def copy_sources(cache: Path, output: Path, source_pins: list[dict[str, object]]) -> dict[str, Path]:
    sources_dir = output / "licenses" / "sources"
    sources_dir.mkdir(parents=True, exist_ok=True)
    records = []
    paths = {}
    for item in source_pins:
        source = acquire(cache, item)
        original_sha = sha256(source)
        original_bytes = source.stat().st_size
        name = str(item["file"])
        paths[name] = source
        if original_bytes <= CHUNK_BYTES:
            destination = sources_dir / name
            shutil.copyfile(source, destination)
            paths[name] = destination
            parts = [destination.name]
        else:
            parts = []
            with source.open("rb") as stream:
                index = 0
                while block := stream.read(CHUNK_BYTES):
                    part_name = f"{name}.part-{index:03d}"
                    (sources_dir / part_name).write_bytes(block)
                    paths[f"{name}.part-{index:03d}"] = sources_dir / part_name
                    parts.append(part_name)
                    index += 1
        records.append({
            "file": name,
            "sha256": original_sha,
            "bytes": original_bytes,
            "parts": parts,
            "url": item.get("url"),
            "origin": item.get("origin") or (f"repository input: {item['local']}" if item.get("local") else None),
        })
    if records:
        (sources_dir / "index.json").write_text(json.dumps(records, indent=2) + "\n", encoding="utf-8")
    return paths


def copy_notices(
    cache: Path,
    output: Path,
    notice_pins: list[dict[str, object]],
    acquired: dict[str, Path],
    source_pins: list[dict[str, object]],
) -> list[Path]:
    copied = []
    for item in notice_pins:
        input_name = item.get("input")
        extract = item.get("extract")
        if input_name is None:
            if extract is not None:
                raise RuntimeError(f"notice extraction has no pinned input: {item.get('file')}")
            source = acquire(cache, item)
            verify_file(source, item, f"notice {item.get('file')}")
            contents = None
        else:
            if not isinstance(input_name, str) or not isinstance(extract, dict):
                raise RuntimeError(f"invalid notice extraction metadata: {item.get('file')}")
            if set(extract) != {"offset", "bytes", "append_final_lf"}:
                raise RuntimeError(f"unexpected notice extraction fields: {item.get('file')}")
            matching_pins = [pin for pin in source_pins if pin.get("file") == input_name]
            if len(matching_pins) != 1:
                raise RuntimeError(f"expected one pinned notice input {input_name!r}")
            source = acquired.get(input_name)
            if source is None:
                raise RuntimeError(f"notice source was not acquired: {input_name}")
            source_pin = matching_pins[0]
            verify_file(source, source_pin, f"notice source {input_name}")
            offset = extract["offset"]
            extract_bytes = extract["bytes"]
            if (
                type(offset) is not int
                or type(extract_bytes) is not int
                or offset < 0
                or extract_bytes <= 0
                or extract_bytes > MAX_NOTICE_EXTRACT_BYTES
                or offset + extract_bytes > int(source_pin["bytes"])
                or extract["append_final_lf"] is not True
            ):
                raise RuntimeError(f"invalid bounded notice extraction range: {item.get('file')}")
            with source.open("rb") as stream:
                stream.seek(offset)
                excerpt = stream.read(extract_bytes)
            if len(excerpt) != extract_bytes or excerpt.endswith((b"\r", b"\n")):
                raise RuntimeError(f"notice excerpt does not allow the documented final LF: {item.get('file')}")
            contents = excerpt + b"\n"
            expected_bytes = item.get("bytes")
            expected_sha = item.get("sha256")
            if (
                type(expected_bytes) is not int
                or expected_bytes != len(contents)
                or not isinstance(expected_sha, str)
                or hashlib.sha256(contents).hexdigest() != expected_sha
            ):
                raise RuntimeError(f"derived notice pin mismatch: {item.get('file')}")
        destination = output / "licenses" / str(item["destination"])
        destination.parent.mkdir(parents=True, exist_ok=True)
        if contents is None:
            shutil.copyfile(source, destination)
        else:
            destination.write_bytes(contents)
        copied.append(destination)
    return copied


def copy_archive_notices(
    output: Path,
    notice_pins: list[dict[str, object]],
    acquired: dict[str, Path],
) -> list[Path]:
    copied = []
    grouped: dict[str, list[dict[str, object]]] = {}
    for item in notice_pins:
        grouped.setdefault(str(item["input"]), []).append(item)
    for archive_key, items in grouped.items():
        archive_path = acquired[archive_key]
        nested_archives: dict[tuple[str, ...], tarfile.TarFile] = {}
        buffers: list[io.BytesIO] = []
        base = tarfile.open(archive_path, "r:*")
        nested_archives[()] = base
        try:
            for item in items:
                member_parts = str(item["member"]).split("!")
                for depth, suffix in enumerate(member_parts[:-1], start=1):
                    key = tuple(member_parts[:depth])
                    if key not in nested_archives:
                        parent = nested_archives[key[:-1]]
                        matches = [member for member in parent.getmembers() if member.name.endswith(suffix)]
                        if len(matches) != 1 or not matches[0].isfile():
                            raise RuntimeError(f"expected one nested archive {suffix!r} in {archive_path.name}")
                        nested = parent.extractfile(matches[0])
                        if nested is None:
                            raise RuntimeError(f"cannot read nested archive {matches[0].name}")
                        buffer = io.BytesIO(nested.read())
                        buffers.append(buffer)
                        nested_archives[key] = tarfile.open(fileobj=buffer, mode="r:*")
                archive = nested_archives[tuple(member_parts[:-1])]
                suffix = member_parts[-1]
                matches = [member for member in archive.getmembers() if member.name.endswith(suffix)]
                if len(matches) != 1 or not matches[0].isfile():
                    raise RuntimeError(f"expected one regular {suffix!r} member in {archive_path.name}")
                member_path = PurePosixPath(matches[0].name)
                if member_path.is_absolute() or ".." in member_path.parts:
                    raise RuntimeError(f"unsafe license archive member: {matches[0].name}")
                source = archive.extractfile(matches[0])
                if source is None:
                    raise RuntimeError(f"cannot read license member {matches[0].name}")
                expected_bytes = item.get("bytes")
                if (
                    type(expected_bytes) is not int
                    or expected_bytes < 0
                    or expected_bytes > MAX_GIT_FILE_BYTES
                    or matches[0].size != expected_bytes
                ):
                    raise RuntimeError(f"invalid bounded license notice size: {item.get('file')}")
                contents = source.read(expected_bytes + 1)
                if len(contents) != expected_bytes or hashlib.sha256(contents).hexdigest() != item["sha256"]:
                    raise RuntimeError(f"license notice mismatch: {item.get('file')}")
                destination = output / "licenses" / str(item["destination"])
                destination.parent.mkdir(parents=True, exist_ok=True)
                destination.write_bytes(contents)
                copied.append(destination)
        finally:
            for opened in nested_archives.values():
                with contextlib.suppress(tarfile.TarError):
                    opened.close()
            for buffer in buffers:
                buffer.close()
    return copied


def copy_cargo_notices(
    output: Path,
    cargo_home: Path,
    notice_pins: list[dict[str, object]],
    libraries: list[Path],
) -> list[Path]:
    copied = []
    registries = list((cargo_home / "registry" / "src").glob("*"))
    for item in notice_pins:
        crate = str(item["crate"])
        library_prefix = f"lib{crate.rsplit('-', 1)[0].replace('-', '_')}-"
        if not any(path.name.startswith(library_prefix) for path in libraries):
            continue
        relative = str(item["file"])
        matches = [root / crate / relative for root in registries if (root / crate / relative).is_file()]
        if len(matches) != 1:
            raise RuntimeError(f"expected one locked Cargo license file for {crate}/{relative}")
        source = matches[0]
        if source.stat().st_size != int(item["bytes"]) or sha256(source) != item["sha256"]:
            raise RuntimeError(f"Cargo license pin mismatch: {crate}/{relative}")
        destination = output / "licenses" / str(item["destination"])
        destination.parent.mkdir(parents=True, exist_ok=True)
        shutil.copyfile(source, destination)
        copied.append(destination)
    return copied


def verify_debian_source_descriptors(
    acquired: dict[str, Path],
    source_pins: list[dict[str, object]],
) -> None:
    hashes = {str(item["file"]): (str(item["sha256"]), int(item["bytes"])) for item in source_pins}
    descriptors = [name for name in hashes if name.endswith(".dsc")]
    for name in descriptors:
        text = acquired[name].read_text(encoding="utf-8")
        section = re.search(
            r"(?m)^Checksums-Sha256:\s*\n((?:[ \t]+[^\n]+\n)+)", text
        )
        if section is None:
            raise RuntimeError(f"Debian source descriptor lacks Checksums-Sha256: {name}")
        declared = {}
        for line in section.group(1).splitlines():
            fields = line.split()
            if len(fields) == 3:
                declared[fields[2]] = (fields[0], int(fields[1]))
        package_stem = name.removesuffix(".dsc")
        expected_members = [
            source_name for source_name in hashes
            if source_name.startswith(package_stem.split("-")[0])
            and (".orig." in source_name or ".debian." in source_name)
        ]
        for source_name in expected_members:
            if declared.get(source_name) != hashes[source_name]:
                raise RuntimeError(f"Debian source descriptor does not match pinned source: {name}: {source_name}")


def cargo_rlibs(messages: str, target_root: Path) -> list[Path]:
    libraries = set()
    target_root = target_root.resolve()
    for line in messages.splitlines():
        if not line.lstrip().startswith("{"):
            continue
        message = json.loads(line)
        if message.get("reason") != "compiler-artifact":
            continue
        artifact_target = message.get("target", {})
        if artifact_target.get("name") == "pyo3_no_macros_rlib":
            # This local anchor only forces Cargo to build PyO3. Its archive
            # contains a randomized CGU and is not a runtime dependency.
            continue
        for filename in message.get("filenames", []):
            path = Path(filename)
            if path.suffix != ".rlib":
                continue
            path = path.resolve()
            if path.is_relative_to(target_root):
                libraries.add(path)
    return sorted(libraries, key=lambda path: path.name)


def pyo3_toolchain(cache: Path, rustc: str | None, cargo: str | None) -> tuple[str, str, Path | None]:
    rustup_home = None
    if not rustc or not cargo:
        rustup = shutil.which("rustup")
        if not rustup:
            raise RuntimeError("rustup is required to provision the pinned private Rust 1.100.0 toolchain")
        rustup_home = cache / "rustup-home"
        cargo_home = cache / "cargo-home"
        tool_env = os.environ.copy()
        tool_env.update({"RUSTUP_HOME": str(rustup_home), "CARGO_HOME": str(cargo_home)})
        subprocess.run(
            [rustup, "toolchain", "install", "1.100.0", "--profile", "minimal", "--target", "wasm32-unknown-emscripten", "--no-self-update"],
            env=tool_env,
            check=True,
        )
        tool_bin = rustup_home / "toolchains" / "1.100.0-x86_64-unknown-linux-gnu" / "bin"
        rustc = rustc or str(tool_bin / "rustc")
        cargo = cargo or str(tool_bin / "cargo")
    version = subprocess.run([rustc, "--version"], check=True, capture_output=True, text=True).stdout.strip()
    if not version.startswith("rustc 1.100.0 "):
        raise RuntimeError(f"PyO3 asset build requires rustc 1.100.0, found {version}")
    return rustc, cargo, rustup_home


def pyo3_build_environment(
    scratch: Path,
    target: Path,
    cargo_home: Path,
    rustc: str,
    rustup_home: Path | None,
) -> dict[str, str]:
    env = os.environ.copy()
    for key in tuple(env):
        if key.startswith(("CARGO_BUILD_", "CARGO_TARGET_", "CARGO_PROFILE_", "PYO3_")):
            env.pop(key)
    for key in (
        "LD_PRELOAD",
        "RUSTC_WRAPPER",
        "RUSTC_WORKSPACE_WRAPPER",
        "CARGO_ENCODED_RUSTFLAGS",
        "RUSTFLAGS",
    ):
        env.pop(key, None)
    env.update(
        {
            "CARGO_HOME": str(cargo_home),
            "CARGO_TARGET_DIR": str(target),
            "CARGO_TARGET_WASM32_UNKNOWN_EMSCRIPTEN_RUSTFLAGS": (
                "-C link-arg=-sSIDE_MODULE=2 -C link-arg=-sWASM_BIGINT"
            ),
            "CARGO_BUILD_JOBS": "2",
            "CARGO_INCREMENTAL": "0",
            "CARGO_PROFILE_DEV_DEBUG": "0",
            "RUSTC": rustc,
            "RUSTUP_AUTO_INSTALL": "0",
            "PYO3_CROSS": "1",
            "PYO3_CROSS_PYTHON_VERSION": "3.14",
            "TMPDIR": str(scratch),
        }
    )
    if rustup_home is not None:
        env.update({"RUSTUP_HOME": str(rustup_home), "RUSTUP_TOOLCHAIN": "1.100.0"})
    return env


def compile_pyo3(scratch: Path, cache: Path, rustc: str | None, cargo: str | None) -> list[Path]:
    rustc, cargo, rustup_home = pyo3_toolchain(cache, rustc, cargo)
    emcc = shutil.which("emcc")
    if not emcc:
        raise RuntimeError("Emscripten 5.0.3 environment missing: emcc is not on PATH")
    emcc_version = subprocess.run([emcc, "--version"], check=True, capture_output=True, text=True).stdout
    if "5.0.3" not in emcc_version:
        raise RuntimeError("PyO3 asset build requires Emscripten 5.0.3")
    target = scratch / "cargo-target"
    env = pyo3_build_environment(scratch, target, cache / "cargo-home", rustc, rustup_home)
    result = subprocess.run(
        [
            cargo,
            "build",
            "--manifest-path",
            str(ROOT / "compiler" / "Cargo.toml"),
            "--target",
            "wasm32-unknown-emscripten",
            "--locked",
            "--message-format=json-render-diagnostics",
        ],
        cwd=ROOT,
        env=env,
        stdout=subprocess.PIPE,
        text=True,
        check=True,
    )
    return cargo_rlibs(result.stdout, target / "wasm32-unknown-emscripten")


def build(args: argparse.Namespace) -> None:
    pins = json.loads(PINS_PATH.read_text(encoding="utf-8"))
    if not isinstance(pins, dict):
        raise RuntimeError("compiler assets pins must be a JSON object")
    validate_pin_metadata(pins)
    validate_cargo_notice_lock(pins.get("cargo_notices", []), ROOT / "compiler" / "Cargo.lock")
    cache = args.cache_dir.resolve()
    cache.mkdir(parents=True, exist_ok=True)
    output = args.output.resolve()
    if output.exists() and any(output.iterdir()):
        raise RuntimeError(f"compiler output directory must be empty: {output}")
    output.mkdir(parents=True, exist_ok=True)
    scratch_parent = Path(args.scratch_dir).resolve() if args.scratch_dir else None
    with tempfile.TemporaryDirectory(prefix="pyo3-browser-compiler-", dir=scratch_parent) as temporary:
        scratch = Path(temporary)
        acquired = {key: acquire(cache, item) for key, item in pins["inputs"].items()}
        source_acquired = copy_sources(cache, output, pins.get("sources", []))
        notice_inputs = {**acquired, **source_acquired}
        verify_debian_source_descriptors(notice_inputs, pins.get("sources", []))
        copy_notices(cache, output, pins.get("notices", []), notice_inputs, pins.get("sources", []))
        copy_archive_notices(output, pins.get("archive_notices", []), notice_inputs)
        runtime = extract_rust_runtime(acquired, scratch)
        linker = scratch / "llvm_opt-module.wasm"
        linker_tar = scratch / "llvm_opt.tar"
        linker_tar.write_bytes(brotli_decompress(acquired["linker_br"].read_bytes()))
        with tarfile.open(linker_tar, "r:") as archive:
            members = safe_members(archive)
            matches = [member for member in members if member.name == "llvm_opt.wasm" and member.isfile()]
            if len(matches) != 1:
                raise RuntimeError("pinned LLD archive must contain exactly one llvm_opt.wasm member")
            with archive.extractfile(matches[0]) as source, linker.open("wb") as target:
                shutil.copyfileobj(source, target)
        expected_linker = pins["linker_output"]
        if linker.stat().st_size != int(expected_linker["bytes"]) or sha256(linker) != expected_linker["sha256"]:
            raise RuntimeError("decompressed pinned browser LLD module checksum mismatch")

        vendor = output / "vendor"
        extract_member(acquired["v86"], "package/build/libv86.mjs", vendor / "v86" / "libv86.mjs")
        extract_member(acquired["v86"], "package/build/v86.wasm", vendor / "v86" / "v86.wasm")
        extract_member(acquired["v86"], "package/LICENSE", output / "licenses" / "v86-LICENSE")
        extract_prefix(acquired["wasi"], "package/dist/", vendor / "wasi")
        extract_member(acquired["wasi"], "package/LICENSE-MIT", output / "licenses" / "wasi-LICENSE-MIT")
        extract_member(acquired["wasi"], "package/LICENSE-APACHE", output / "licenses" / "wasi-LICENSE-APACHE")

        v86_wasm = vendor / "v86" / "v86.wasm"
        vm_build_dir = scratch / "vm-build"
        subprocess.run(
            [
                sys.executable,
                str(ROOT / "compiler" / "prepare-vm.py"),
                "--cache-dir",
                str(cache),
                "--output-dir",
                str(vm_build_dir),
            ],
            cwd=ROOT,
            check=True,
            env={**os.environ, "RUSTUP_AUTO_INSTALL": "0"},
        )
        vm_receipt = json.loads((vm_build_dir / "vm-build.json").read_text(encoding="utf-8"))
        if not isinstance(vm_receipt, dict):
            raise RuntimeError("VM build receipt must be a JSON object")
        vm_outputs = vm_receipt.get("outputs")
        expected_vm_files = {"seabios-built.bin", "bzImage", "initramfs.cpio.gz"}
        if not isinstance(vm_outputs, dict) or set(vm_outputs) != expected_vm_files:
            raise RuntimeError("VM builder receipt has unexpected outputs")
        vm_dest = output / "vm"
        vm_dest.mkdir(parents=True, exist_ok=True)
        for name, receipt_asset in vm_outputs.items():
            source = vm_build_dir / str(receipt_asset["file"])
            if (
                source.stat().st_size != int(receipt_asset["bytes"])
                or sha256(source) != receipt_asset["sha256"]
            ):
                raise RuntimeError(f"VM builder output does not match receipt: {name}")
            shutil.copyfile(source, vm_dest / name)
        provenance_dir = output / "provenance"
        provenance_dir.mkdir(parents=True, exist_ok=True)
        shutil.copyfile(vm_build_dir / "vm-build.json", provenance_dir / "vm-build.json")
        # Publish the VM reconstruction inputs with paths that remain usable
        # when this compiler directory is served as /compiler/.
        for name in ("assets.json", "prepare-vm.py", "VM_BUILD.md"):
            shutil.copyfile(ROOT / "compiler" / name, output / name)
        for name in (
            "linux-7.3.6.config",
            "busybox-1.36.1.config",
            "seabios-default.config",
            "init",
            "zig-cc",
        ):
            shutil.copyfile(ROOT / "compiler" / "provenance" / name, provenance_dir / name)
        vm_bios = vm_outputs["seabios-built.bin"]
        vm_kernel = vm_outputs["bzImage"]
        vm_initrd = vm_outputs["initramfs.cpio.gz"]
        v86_manifest = {
            "module": "vendor/v86/libv86.mjs",
            "wasm": {"path": "vendor/v86/v86.wasm", "sha256": sha256(v86_wasm), "bytes": v86_wasm.stat().st_size},
            "bios": {"path": "vm/seabios-built.bin", "sha256": vm_bios["sha256"], "bytes": int(vm_bios["bytes"])},
            "vga_bios": None,
            "kernel": {"path": "vm/bzImage", "sha256": vm_kernel["sha256"], "bytes": int(vm_kernel["bytes"])},
            "cmdline": "console=ttyS0,115200n8 rdinit=/init tsc=reliable mitigations=off random.trust_cpu=on",
            "ready_marker": "BINDGEN_VM_READY",
            "initrd": {"path": "vm/initramfs.cpio.gz", "sha256": vm_initrd["sha256"], "bytes": int(vm_initrd["bytes"])},
        }

        runtime_chunks = chunks(runtime, output, "runtime")
        libraries = compile_pyo3(scratch, cache, args.rustc, args.cargo)
        copy_cargo_notices(output, cache / "cargo-home", pins.get("cargo_notices", []), libraries)
        dependencies_gz = scratch / "dependencies.tar.gz"
        pyo3_rlib = deterministic_dependencies(libraries, dependencies_gz)
        dependencies_chunks = chunks(dependencies_gz, output, "dependencies")

        linker_gz = scratch / "linker.wasm.gz"
        with linker.open("rb") as source, linker_gz.open("wb") as target:
            with gzip.GzipFile(filename="", mode="wb", fileobj=target, mtime=0, compresslevel=9) as compressed:
                shutil.copyfileobj(source, compressed)
        linker_chunks = chunks(linker_gz, output, "linker")

        manifest = {
            "rust_version": "1.100.0",
            "pyo3_version": "0.30.1",
            "pyodide_version": "314.0.8",
            "target": "wasm32-unknown-emscripten",
            "memory_bytes": 1073741824,
            "v86": v86_manifest,
            "wasi_module": "vendor/wasi/index.js",
            "runtime": {"chunks": runtime_chunks},
            "dependencies": {"chunks": dependencies_chunks, "pyo3_rlib": pyo3_rlib},
            "linker": {
                "chunks": linker_chunks,
                "encoding": "gzip",
                "sha256": sha256(linker),
                "bytes": linker.stat().st_size,
            },
            "input_hashes": {key: sha256(path) for key, path in acquired.items()},
        }
        make_notices(output, pins)

        expanded = []
        for asset in (manifest["runtime"]["chunks"], manifest["dependencies"]["chunks"], manifest["linker"]["chunks"]):
            expanded.extend(asset)
        expanded.extend([manifest["v86"]["wasm"]])
        expanded.extend([manifest["v86"]["bios"], manifest["v86"]["kernel"]])
        if manifest["v86"].get("initrd"):
            expanded.append(manifest["v86"]["initrd"])
        expanded.append({"path": "vendor/v86/libv86.mjs", "bytes": (vendor / "v86" / "libv86.mjs").stat().st_size})
        expanded.extend(
            {"path": path.relative_to(output).as_posix(), "bytes": path.stat().st_size}
            for path in (vendor / "wasi").rglob("*") if path.is_file()
        )
        manifest["download_bytes"] = sum(int(asset["bytes"]) for asset in expanded)
        (output / "manifest.json").write_text(json.dumps(manifest, indent=2) + "\n", encoding="utf-8")
        tree_sums = [
            f"{sha256(path)}  {path.relative_to(output).as_posix()}"
            for path in sorted(output.rglob("*"))
            if path.is_file() and path.name != "BUILD_TREE.sha256"
        ]
        (output / "BUILD_TREE.sha256").write_text("\n".join(tree_sums) + "\n", encoding="ascii")
        total_bytes, maximum_file = verify_output(output, manifest)
        print(f"compiler assets built: download={manifest['download_bytes']} tree={total_bytes} max_file={maximum_file}; PyO3 rlib {pyo3_rlib}")


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--cache-dir", type=Path, default=Path(tempfile.gettempdir()) / "pyo3-bindgen-compiler-cache")
    parser.add_argument("--scratch-dir", type=Path, help="temporary work directory; defaults to the system temporary directory")
    parser.add_argument("--rustc", default=os.environ.get("PLAYGROUND_COMPILER_RUSTC"))
    parser.add_argument("--cargo", default=os.environ.get("PLAYGROUND_COMPILER_CARGO"))
    args = parser.parse_args()
    try:
        build(args)
    except (OSError, RuntimeError, subprocess.CalledProcessError, tarfile.TarError, json.JSONDecodeError) as error:
        print(f"build-compiler.py: {error}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
