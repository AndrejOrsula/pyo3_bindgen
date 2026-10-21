#!/usr/bin/env bash

set -Eeuo pipefail
IFS=$'\n\t'

SCRIPT_DIR="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd -P)"
readonly SCRIPT_DIR
REPOSITORY_ROOT="$(cd -- "${SCRIPT_DIR}/.." && pwd -P)"
readonly REPOSITORY_ROOT
PYTHON_BIN="${PYTHON_BIN:-python3}"

"$PYTHON_BIN" - "$REPOSITORY_ROOT" <<'PY'
from pathlib import Path
import re
import subprocess
import sys
import unicodedata
from urllib.parse import unquote, urlsplit

root = Path(sys.argv[1]).resolve()
docs = root / "docs"
index = docs / "README.md"
link_pattern = re.compile(r"!?\[[^]]*\]\(\s*(<[^>]+>|[^)\s]+)(?:\s+[^)]*)?\)")
heading_pattern = re.compile(r"^ {0,3}#{1,6}\s+(.+?)\s*#*\s*$")


def markdown_links(source: Path):
    text = source.read_text(encoding="utf-8")
    for raw in link_pattern.findall(text):
        target = raw[1:-1] if raw.startswith("<") and raw.endswith(">") else raw
        parts = urlsplit(target)
        if parts.scheme or parts.netloc:
            continue
        path_part = unquote(parts.path)
        fragment = unquote(parts.fragment)
        target_path = source if not path_part else (source.parent / path_part).resolve()
        yield target, target_path, fragment


emphasis_pattern = re.compile(r"(?<![\w])_{1,2}(?=\S)(.+?)(?<=\S)_{1,2}(?![\w])")


def heading_slugs(source: Path):
    text = source.read_text(encoding="utf-8")
    used = set()
    for line in text.splitlines():
        match = heading_pattern.match(line)
        if not match:
            continue
        heading = re.sub(r"!?\[([^]]*)\]\([^)]*\)", r"\1", match.group(1))
        heading = re.sub(r"<[^>]+>", "", heading)
        # GitHub slugs the rendered text, so underscore emphasis loses its delimiters
        # while underscores inside words and code spans remain.
        heading = "".join(
            part if part.startswith("`") else emphasis_pattern.sub(r"\1", part)
            for part in re.split(r"(`[^`]*`)", heading)
        ).replace("`", "")
        normalized = []
        for char in heading.lower():
            if char.isspace():
                normalized.append("-")
            elif char in "-_" or not unicodedata.category(char).startswith("P"):
                normalized.append(char)
        base = "".join(normalized)
        slug = base
        suffix = 1
        while slug in used:
            slug = f"{base}-{suffix}"
            suffix += 1
        used.add(slug)
    return used


indexed = {
    target
    for _, target, _ in markdown_links(index)
    if target.suffix.lower() == ".md"
}
# Include nested and new documentation, but not ignored build/tool output.
paths = subprocess.check_output(
    ["git", "-C", str(root), "ls-files", "--cached", "--others", "--exclude-standard", "-z", "--", "*.md"]
).decode("utf-8").split("\0")
documents = {
    (root / path).resolve() for path in paths if path and (root / path).is_file()
}
active = documents - {index.resolve()}
missing_from_index = sorted(active - indexed)
if missing_from_index:
    names = ", ".join(path.relative_to(root).as_posix() for path in missing_from_index)
    raise SystemExit(f"Markdown documents missing from docs/README.md: {names}")



errors = []
for source in sorted({index.resolve(), *documents, *indexed}):
    try:
        source.relative_to(root)
    except ValueError:
        errors.append(f"indexed document escapes repository: {source}")
        continue
    if not source.is_file():
        errors.append(f"indexed document does not exist: {source.relative_to(root)}")
        continue
    for raw, target, fragment in markdown_links(source):
        try:
            target.relative_to(root)
        except ValueError:
            errors.append(f"{source.relative_to(root)}: local link escapes repository: {raw}")
            continue
        if not target.exists():
            description = "missing local Markdown target" if target.suffix.lower() == ".md" else "missing local target"
            errors.append(f"{source.relative_to(root)}: {description}: {raw}")
            continue
        if fragment and target.is_file() and target.suffix.lower() == ".md":
            if fragment not in heading_slugs(target):
                errors.append(
                    f"{source.relative_to(root)}: missing Markdown heading anchor: {raw}"
                )

if errors:
    raise SystemExit("\n".join(errors))

print(
    f"documentation contract OK: {len(active)} documents indexed; local targets and Markdown heading anchors exist"
)
PY
