#!/usr/bin/env bash

set -Eeuo pipefail
IFS=$'\n\t'

SCRIPT_DIR="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd -P)"
readonly SCRIPT_DIR
REPOSITORY_ROOT="$(cd -- "${SCRIPT_DIR}/.." && pwd -P)"
readonly REPOSITORY_ROOT
PYTHON_BIN="${PYTHON_BIN:-python3}"

"$PYTHON_BIN" - "$REPOSITORY_ROOT" <<'PY'
from __future__ import annotations

from dataclasses import dataclass
from html.parser import HTMLParser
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
fence_pattern = re.compile(r"^ {0,3}(`{3,}|~{3,})(.*)$")
inline_code_pattern = re.compile(r"(?<!\\)(?P<ticks>`+)(?!`).*?(?<!`)(?P=ticks)(?!`)", re.DOTALL)
escaped_anchor_pattern = re.compile(r"(?<!\\)(?:\\\\)*\\<(?=a\b)", re.IGNORECASE)


def markdown_without_code(text: str, *, inline: bool = True):
    visible = []
    fence_char = None
    fence_length = 0
    for line in text.splitlines(keepends=True):
        content = line.rstrip("\r\n")
        if fence_char:
            closing = re.fullmatch(
                rf" {{0,3}}{re.escape(fence_char)}{{{fence_length},}}[ \t]*", content
            )
            visible.append(line[len(content):])
            if closing:
                fence_char = None
                fence_length = 0
            continue
        opening = fence_pattern.match(content)
        if opening and not (opening.group(1)[0] == "`" and "`" in opening.group(2)):
            fence_char = opening.group(1)[0]
            fence_length = len(opening.group(1))
            visible.append(line[len(content):])
            continue
        visible.append(line)

    text = "".join(visible)
    if inline:
        paragraphs = re.split(r"(\r?\n[ \t]*(?:\r?\n)+)", text)
        text = "".join(
            part if index % 2 else inline_code_pattern.sub(" ", part)
            for index, part in enumerate(paragraphs)
        )
    return text


def workspace_package_values():
    manifest = (root / "Cargo.toml").read_text(encoding="utf-8")
    section = re.search(r"(?ms)^\[workspace\.package\]\s*(.*?)(?=^\[|\Z)", manifest)
    if section is None:
        raise SystemExit("Cargo.toml is missing [workspace.package]")
    field_pattern = re.compile(
        r"(?m)^[ \t]*(repository|version)[ \t]*=[ \t]*(['\"])(.*?)\2[ \t]*(?:#.*)?$"
    )
    values = {
        key: value for key, _, value in field_pattern.findall(section.group(1))
    }
    if not {"repository", "version"} <= values.keys():
        raise SystemExit("[workspace.package] must set repository and version")
    return values


workspace_package = workspace_package_values()
repository = urlsplit(workspace_package["repository"])
repository_prefix = repository.path.rstrip("/") + "/"
release_ref = f"v{workspace_package['version']}"


@dataclass(frozen=True)
class MarkdownLink:
    target: str
    path: Path
    fragment: str
    source_kind: str | None = None
    source_ref: str | None = None
    policy_error: str | None = None


def workspace_source_link(target: str, parts):
    if (
        parts.scheme != repository.scheme
        or parts.netloc != repository.netloc
        or not parts.path.startswith(repository_prefix)
    ):
        return None
    route = parts.path[len(repository_prefix):]
    kind, _, remainder = route.partition("/")
    if kind not in {"blob", "tree"}:
        return None
    ref, _, path_part = remainder.partition("/")
    if not ref or not path_part:
        return MarkdownLink(
            target, root, unquote(parts.fragment), policy_error="incomplete workspace source URL"
        )
    return MarkdownLink(
        target,
        (root / unquote(path_part)).resolve(),
        unquote(parts.fragment),
        source_kind=kind,
        source_ref=ref,
    )


def markdown_link(raw: str, source: Path):
    target = raw[1:-1] if raw.startswith("<") and raw.endswith(">") else raw
    parts = urlsplit(target)
    if parts.scheme or parts.netloc:
        if source != root / "README.md":
            return None
        return workspace_source_link(target, parts)
    path_part = unquote(parts.path)
    policy_error = None
    if path_part.startswith("//"):
        target_path = root
        policy_error = "repository-root link must not use a network-path authority"
    elif path_part.startswith("/"):
        target_path = (root / path_part[1:]).resolve()
    else:
        target_path = source if not path_part else (source.parent / path_part).resolve()
    return MarkdownLink(
        target, target_path, unquote(parts.fragment), policy_error=policy_error
    )


def markdown_links(source: Path):
    text = markdown_without_code(source.read_text(encoding="utf-8"))
    for raw in link_pattern.findall(text):
        link = markdown_link(raw, source)
        if link is not None:
            yield link


emphasis_pattern = re.compile(r"(?<![\w])_{1,2}(?=\S)(.+?)(?<=\S)_{1,2}(?![\w])")


def heading_slugs(text: str):
    text = markdown_without_code(text, inline=False)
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


class MarkdownAnchorParser(HTMLParser):
    def __init__(self):
        super().__init__()
        self.anchors = set()

    def handle_starttag(self, tag, attrs):
        if tag == "a":
            self.anchors.update(value for name, value in attrs if name == "id" and value)


def markdown_anchors(source: Path):
    text = source.read_text(encoding="utf-8")
    visible = markdown_without_code(text)
    visible = escaped_anchor_pattern.sub(" ", visible)
    parser = MarkdownAnchorParser()
    parser.feed(visible)
    parser.close()
    anchors = parser.anchors
    anchors.update(f"user-content-{anchor}" for anchor in tuple(anchors))
    return anchors | heading_slugs(text)


indexed = {
    link.path
    for link in markdown_links(index)
    if link.path.suffix.lower() == ".md"
}
# Include nested and new documentation, but not ignored build/tool output.
paths = subprocess.check_output(
    ["git", "-C", str(root), "ls-files", "--cached", "--others", "--exclude-standard", "-z", "--", "*.md"]
).decode("utf-8").split("\0")
documents = {
    root / path for path in paths if path and (root / path).is_file()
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
    try:
        source.resolve().relative_to(root)
    except ValueError:
        errors.append(f"Markdown document escapes repository: {source.relative_to(root)}")
        continue
    if not source.is_file():
        errors.append(f"indexed document does not exist: {source.relative_to(root)}")
        continue
    for link in markdown_links(source):
        if link.policy_error:
            errors.append(f"{source.relative_to(root)}: {link.policy_error}: {link.target}")
        try:
            link.path.relative_to(root)
        except ValueError:
            errors.append(f"{source.relative_to(root)}: local link escapes repository: {link.target}")
            continue
        if not link.path.exists():
            description = "missing local Markdown target" if link.path.suffix.lower() == ".md" else "missing local target"
            if link.source_kind:
                description = "missing tagged workspace source path"
            errors.append(f"{source.relative_to(root)}: {description}: {link.target}")
            continue
        if link.source_kind:
            if link.source_ref != release_ref:
                errors.append(
                    f"{source.relative_to(root)}: workspace source link uses ref {link.source_ref!r}; expected {release_ref}: {link.target}"
                )
            if (link.source_kind == "blob" and not link.path.is_file()) or (
                link.source_kind == "tree" and not link.path.is_dir()
            ):
                errors.append(
                    f"{source.relative_to(root)}: workspace source link has the wrong path type: {link.target}"
                )
        if link.fragment and link.path.is_file() and link.path.suffix.lower() == ".md":
            if link.fragment not in markdown_anchors(link.path):
                errors.append(
                    f"{source.relative_to(root)}: missing Markdown heading anchor: {link.target}"
                )

if errors:
    raise SystemExit("\n".join(errors))

print(
    f"documentation contract OK: {len(active)} documents indexed; local targets, tagged workspace paths, and Markdown heading anchors exist"
)
PY
