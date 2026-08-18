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
source "${SCRIPT_DIR}/release-common.sh"
CARGO_BIN="${CARGO_BIN:-cargo}"
PYTHON_BIN="${PYTHON_BIN:-python3}"
GIT_BIN="${GIT_BIN:-git}"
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

release_common_resolve_executable "$CARGO_BIN" CARGO_BIN
release_common_resolve_executable "$PYTHON_BIN" PYTHON_BIN
release_common_resolve_executable "$GIT_BIN" GIT_BIN
readonly CARGO_BIN PYTHON_BIN GIT_BIN
release_common_reject_pyo3_environment_overrides
release_common_validate_release_versions "$CHECK_ONLY" "$RUST_TOOLCHAIN" "$PYTHON_VERSION"
release_common_validate_python "$PYTHON_BIN" "$PYTHON_VERSION" true

cd -- "$REPOSITORY_ROOT"

metadata_line="$(release_common_workspace_metadata "$CARGO_BIN" "$PYTHON_BIN" "$RUST_TOOLCHAIN" sorted)" || die "could not read release metadata with stable Cargo"

IFS=$'\t' read -r workspace_version _target_directory repository_url <<<"$metadata_line"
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
"$CARGO_BIN" "+${RUST_TOOLCHAIN}" package --workspace --exclude pyo3_bindgen_examples --locked
note "running locked Rust ${RUST_TOOLCHAIN} package gate (all features)"
"$CARGO_BIN" "+${RUST_TOOLCHAIN}" package --workspace --exclude pyo3_bindgen_examples --all-features --locked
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
