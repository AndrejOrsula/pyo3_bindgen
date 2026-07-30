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
CARGO_BIN="${CARGO_BIN:-cargo}"
PYTHON_BIN="${PYTHON_BIN:-python3}"
GIT_BIN="${GIT_BIN:-git}"
readonly PINNED_RUST_TOOLCHAIN="1.97.0"
readonly PINNED_PYTHON_VERSION="3.10.20"
readonly RUST_TOOLCHAIN="${RELEASE_RUST_TOOLCHAIN:-${PINNED_RUST_TOOLCHAIN}}"
readonly PYTHON_VERSION="${RELEASE_PYTHON_VERSION:-${PINNED_PYTHON_VERSION}}"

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

Normal releases require the checked-in Rust 1.97.0 and shared CPython 3.10.20
pins. --check accepts exact-version overrides for local structural validation.
EOF
}

die() {
    printf 'release preflight: %s\n' "$*" >&2
    exit 1
}

note() {
    printf 'release preflight: %s\n' "$*"
}

resolve_executable() {
    local requested="$1"
    local destination="$2"
    local candidate directory executable_name absolute_directory

    if [[ "$requested" == */* ]]; then
        candidate="$requested"
    else
        candidate="$(type -P -- "$requested")" || die "required executable not found in PATH: $requested"
    fi
    [[ -f "$candidate" && -x "$candidate" ]] || die "required command is not an executable file: $requested"

    if [[ "$candidate" == */* ]]; then
        directory="${candidate%/*}"
        executable_name="${candidate##*/}"
        [[ -n "$directory" ]] || directory="/"
    else
        directory="."
        executable_name="$candidate"
    fi
    absolute_directory="$(cd -- "$directory" && pwd -P)" || die "could not resolve executable directory for: $requested"
    candidate="${absolute_directory}/${executable_name}"
    [[ -f "$candidate" && -x "$candidate" ]] || die "resolved command is not an executable file: $candidate"
    printf -v "$destination" '%s' "$candidate"
}

reject_pyo3_environment_overrides() {
    local variable
    local -a variables=(
        PYO3_BUILD_EXTENSION_MODULE
        PYO3_CONFIG_FILE
        PYO3_CROSS
        PYO3_CROSS_LIB_DIR
        PYO3_CROSS_PYTHON_VERSION
        PYO3_CROSS_PYTHON_IMPLEMENTATION
        PYO3_NO_PYTHON
        PYO3_PRINT_CONFIG
        PYO3_USE_ABI3_FORWARD_COMPATIBILITY
        PYO3_USE_STABLE_ABI_FORWARD_COMPATIBILITY
        UNSAFE_PYO3_SKIP_VERSION_CHECK
    )
    for variable in "${variables[@]}"; do
        [[ ! -v "$variable" ]] || die "${variable} must be unset; release configuration is derived from PYTHON_BIN"
    done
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

resolve_executable "$CARGO_BIN" CARGO_BIN
resolve_executable "$PYTHON_BIN" PYTHON_BIN
resolve_executable "$GIT_BIN" GIT_BIN
readonly CARGO_BIN PYTHON_BIN GIT_BIN
reject_pyo3_environment_overrides
[[ "$RUST_TOOLCHAIN" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]] || die "RELEASE_RUST_TOOLCHAIN must be an exact X.Y.Z version"
[[ "$PYTHON_VERSION" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]] || die "RELEASE_PYTHON_VERSION must be an exact X.Y.Z version"
if [[ "$CHECK_ONLY" == false ]]; then
    [[ "$RUST_TOOLCHAIN" == "$PINNED_RUST_TOOLCHAIN" ]] || die "normal release requires RELEASE_RUST_TOOLCHAIN=${PINNED_RUST_TOOLCHAIN}; got ${RUST_TOOLCHAIN}"
    [[ "$PYTHON_VERSION" == "$PINNED_PYTHON_VERSION" ]] || die "normal release requires RELEASE_PYTHON_VERSION=${PINNED_PYTHON_VERSION}; got ${PYTHON_VERSION}"
fi
actual_python_implementation="$("$PYTHON_BIN" -c 'import sys; print(sys.implementation.name)')" || die "could not query ${PYTHON_BIN} implementation"
[[ "$actual_python_implementation" == "cpython" ]] || die "${PYTHON_BIN} is ${actual_python_implementation}; release requires CPython"
actual_python_version="$("$PYTHON_BIN" -c 'import sys; print(".".join(map(str, sys.version_info[:3])))')" || die "could not query ${PYTHON_BIN} version"
[[ "$actual_python_version" == "$PYTHON_VERSION" ]] || die "${PYTHON_BIN} is Python ${actual_python_version}; release requires ${PYTHON_VERSION}"
python_shared="$("$PYTHON_BIN" -c 'import sysconfig; print(int(sysconfig.get_config_var("Py_ENABLE_SHARED") == 1))')" || die "could not query whether ${PYTHON_BIN} provides shared libpython"
[[ "$python_shared" == "1" ]] || die "${PYTHON_BIN} is static-only; release requires a shared, linkable CPython"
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

tree_status="$("$GIT_BIN" status --porcelain=v1 --untracked-files=all)" || die "could not inspect working tree"
[[ -z "$tree_status" ]] || die "working tree is not clean; commit or remove every tracked and untracked change"

head_commit="$("$GIT_BIN" rev-parse --verify "HEAD^{commit}")" || die "could not resolve HEAD"
tag_commit="$("$GIT_BIN" rev-parse --verify "refs/tags/${expected_tag}^{commit}")" || die "required local tag does not exist: ${expected_tag}"
[[ "$head_commit" == "$tag_commit" ]] || die "HEAD ${head_commit} is not exactly local tag ${expected_tag} (${tag_commit})"

if [[ -z "${CARGO_REGISTRY_TOKEN:-}" ]]; then
    die "CARGO_REGISTRY_TOKEN is required"
fi
unset CARGO_REGISTRY_TOKEN

remote_refs="$("$GIT_BIN" ls-remote --exit-code "$public_remote" \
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
final_head_commit="$("$GIT_BIN" rev-parse --verify "HEAD^{commit}")" || die "could not re-resolve HEAD"
[[ "$final_head_commit" == "$head_commit" ]] || die "HEAD changed during preflight: started at ${head_commit}, ended at ${final_head_commit}"
final_tree_status="$("$GIT_BIN" status --porcelain=v1 --untracked-files=all)" || die "could not re-inspect working tree"
[[ -z "$final_tree_status" ]] || die "working tree changed during package verification"
final_tag_commit="$("$GIT_BIN" rev-parse --verify "refs/tags/${expected_tag}^{commit}")" || die "local tag ${expected_tag} disappeared during package verification"
[[ "$final_tag_commit" == "$head_commit" ]] || die "local tag ${expected_tag} changed during package verification: now ${final_tag_commit}, expected ${head_commit}"
final_remote_refs="$("$GIT_BIN" ls-remote --exit-code "$public_remote" \
    "refs/tags/${expected_tag}" "refs/tags/${expected_tag}^{}")" \
    || die "public tag ${expected_tag} disappeared during package verification"
final_remote_commit="$(awk '$2 ~ /\^\{\}$/ { print $1; exit }' <<<"$final_remote_refs")"
if [[ -z "$final_remote_commit" ]]; then
    final_remote_commit="$(awk 'NR == 1 { print $1 }' <<<"$final_remote_refs")"
fi
[[ "$final_remote_commit" == "$head_commit" ]] || die "public tag ${expected_tag} changed during package verification: now ${final_remote_commit}, expected ${head_commit}"
note "all release preflight gates passed"
