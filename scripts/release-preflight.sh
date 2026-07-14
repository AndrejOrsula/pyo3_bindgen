#!/usr/bin/env bash

set -Eeuo pipefail
IFS=$'\n\t'
umask 077

# Never allow a caller's `bash -x` to expose CARGO_REGISTRY_TOKEN.
case $- in
    *x*) set +x ;;
esac

SCRIPT_DIR="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd -P)"
readonly SCRIPT_DIR
REPOSITORY_ROOT="$(cd -- "${SCRIPT_DIR}/.." && pwd -P)"
readonly REPOSITORY_ROOT
readonly CARGO_BIN="${CARGO_BIN:-cargo}"
readonly PYTHON_BIN="${PYTHON_BIN:-python3}"
readonly RUST_TOOLCHAIN="${RELEASE_RUST_TOOLCHAIN:-1.97.0}"
readonly PYTHON_VERSION="${RELEASE_PYTHON_VERSION:-3.10.20}"

CHECK_ONLY=false
REQUESTED_TAG=""

usage() {
    cat <<'EOF'
Usage: scripts/release-preflight.sh [--check] [--tag vX.Y.Z]

Fail-closed release preflight for the pyo3_bindgen workspace.

  --check       Validate local configuration and print the release plan only.
                This mode does not require a token, access the network, or build.
  --tag TAG     Require TAG to equal v<workspace version>. Normal mode also
                requires HEAD and the advertised public GitHub tag to resolve
                to the exact same commit.
  -h, --help    Show this help.

The checked-in release defaults require Rust 1.97.0 and CPython 3.10.20.
EOF
}

die() {
    printf 'release preflight: %s\n' "$*" >&2
    exit 1
}

note() {
    printf 'release preflight: %s\n' "$*"
}

require_command() {
    command -v "$1" >/dev/null 2>&1 || die "required command not found: $1"
}

while (($# > 0)); do
    case "$1" in
        --check)
            CHECK_ONLY=true
            shift
            ;;
        --tag)
            (($# >= 2)) || die "--tag requires a value"
            REQUESTED_TAG="$2"
            shift 2
            ;;
        -h|--help)
            usage
            exit 0
            ;;
        *)
            die "unknown argument: $1"
            ;;
    esac
done

require_command "$CARGO_BIN"
require_command "$PYTHON_BIN"
require_command git
require_command curl
[[ "$RUST_TOOLCHAIN" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]] || die "RELEASE_RUST_TOOLCHAIN must be an exact X.Y.Z version"
[[ "$PYTHON_VERSION" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]] || die "RELEASE_PYTHON_VERSION must be an exact X.Y.Z version"
actual_python_version="$("$PYTHON_BIN" -c 'import sys; print(".".join(map(str, sys.version_info[:3])))')" || die "could not query ${PYTHON_BIN} version"
[[ "$actual_python_version" == "$PYTHON_VERSION" ]] || die "${PYTHON_BIN} is Python ${actual_python_version}; release requires ${PYTHON_VERSION}"
export PYO3_PYTHON="$PYTHON_BIN"

cd -- "$REPOSITORY_ROOT"

metadata_line="$({
    "$CARGO_BIN" "+${RUST_TOOLCHAIN}" metadata --format-version 1 --no-deps --locked
} | "$PYTHON_BIN" -c '
import json
import sys

required = {
    "pyo3_bindgen_engine",
    "pyo3_bindgen_macros",
    "pyo3_bindgen",
    "pyo3_bindgen_cli",
}
metadata = json.load(sys.stdin)
packages = {package["name"]: package for package in metadata["packages"]}
missing = sorted(required - packages.keys())
if missing:
    raise SystemExit("missing release packages: " + ", ".join(missing))

selected = [packages[name] for name in sorted(required)]
versions = {package["version"] for package in selected}
repositories = {package.get("repository") for package in selected}
if len(versions) != 1:
    raise SystemExit("release packages do not share one version")
if len(repositories) != 1 or None in repositories:
    raise SystemExit("release packages do not share one repository URL")
for package in selected:
    registries = package.get("publish")
    if registries is not None and "crates-io" not in registries:
        raise SystemExit(
            "{} does not permit publishing to crates-io".format(package["name"])
        )

print(next(iter(versions)) + "\t" + next(iter(repositories)))
')" || die "could not read release metadata with stable Cargo"

IFS=$'\t' read -r workspace_version repository_url <<<"$metadata_line"
[[ -n "$workspace_version" && -n "$repository_url" ]] || die "incomplete release metadata"

expected_tag="v${workspace_version}"
if [[ -n "$REQUESTED_TAG" && "$REQUESTED_TAG" != "$expected_tag" ]]; then
    die "requested tag ${REQUESTED_TAG} does not equal workspace tag ${expected_tag}"
fi

repository_url="${repository_url%/}"
repository_url="${repository_url%.git}"
if [[ ! "$repository_url" =~ ^https://github\.com/[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+$ ]]; then
    die "workspace repository must be a public HTTPS GitHub URL, got: ${repository_url}"
fi
readonly public_remote="${repository_url}.git"

if [[ "$CHECK_ONLY" == true ]]; then
    note "check OK: version=${workspace_version} tag=${expected_tag} repository=${repository_url} Rust=${RUST_TOOLCHAIN} Python=${PYTHON_VERSION}"
    note "normal mode will verify a clean tagged tree, token presence, public tag parity, and locked packages"
    exit 0
fi

tree_status="$(git status --porcelain=v1 --untracked-files=all)" || die "could not inspect working tree"
[[ -z "$tree_status" ]] || die "working tree is not clean; commit or remove every tracked and untracked change"

head_commit="$(git rev-parse --verify "HEAD^{commit}")" || die "could not resolve HEAD"
tag_commit="$(git rev-parse --verify "refs/tags/${expected_tag}^{commit}")" || die "required local tag does not exist: ${expected_tag}"
[[ "$head_commit" == "$tag_commit" ]] || die "HEAD ${head_commit} is not exactly local tag ${expected_tag} (${tag_commit})"

if [[ -z "${CARGO_REGISTRY_TOKEN:-}" ]]; then
    die "CARGO_REGISTRY_TOKEN is required"
fi
unset CARGO_REGISTRY_TOKEN

remote_refs="$(git ls-remote --exit-code "$public_remote" \
    "refs/tags/${expected_tag}" "refs/tags/${expected_tag}^{}")" \
    || die "public tag ${expected_tag} is missing or unreadable at ${repository_url}"

remote_commit="$(awk '$2 ~ /\^\{\}$/ { print $1; exit }' <<<"$remote_refs")"
if [[ -z "$remote_commit" ]]; then
    remote_commit="$(awk 'NR == 1 { print $1 }' <<<"$remote_refs")"
fi
[[ -n "$remote_commit" ]] || die "public tag ${expected_tag} did not resolve to a commit"
[[ "$remote_commit" == "$head_commit" ]] || die "public tag ${expected_tag} resolves to ${remote_commit}, expected ${head_commit}"

note "public tag parity OK: ${expected_tag} -> ${head_commit}"
note "running locked Rust ${RUST_TOOLCHAIN} package gate (default features)"
"$CARGO_BIN" "+${RUST_TOOLCHAIN}" package --workspace --exclude examples --locked
note "running locked Rust ${RUST_TOOLCHAIN} package gate (all features)"
"$CARGO_BIN" "+${RUST_TOOLCHAIN}" package --workspace --exclude examples --all-features --locked
final_head_commit="$(git rev-parse --verify "HEAD^{commit}")" || die "could not re-resolve HEAD"
[[ "$final_head_commit" == "$head_commit" ]] || die "HEAD changed during preflight: started at ${head_commit}, ended at ${final_head_commit}"
final_tree_status="$(git status --porcelain=v1 --untracked-files=all)" || die "could not re-inspect working tree"
[[ -z "$final_tree_status" ]] || die "working tree changed during package verification"
final_tag_commit="$(git rev-parse --verify "refs/tags/${expected_tag}^{commit}")" || die "local tag ${expected_tag} disappeared during package verification"
[[ "$final_tag_commit" == "$head_commit" ]] || die "local tag ${expected_tag} changed during package verification: now ${final_tag_commit}, expected ${head_commit}"
final_remote_refs="$(git ls-remote --exit-code "$public_remote" \
    "refs/tags/${expected_tag}" "refs/tags/${expected_tag}^{}")" \
    || die "public tag ${expected_tag} disappeared during package verification"
final_remote_commit="$(awk '$2 ~ /\^\{\}$/ { print $1; exit }' <<<"$final_remote_refs")"
if [[ -z "$final_remote_commit" ]]; then
    final_remote_commit="$(awk 'NR == 1 { print $1 }' <<<"$final_remote_refs")"
fi
[[ "$final_remote_commit" == "$head_commit" ]] || die "public tag ${expected_tag} changed during package verification: now ${final_remote_commit}, expected ${head_commit}"
note "all release preflight gates passed"
