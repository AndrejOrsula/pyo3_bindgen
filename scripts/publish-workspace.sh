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
readonly PREFLIGHT="${SCRIPT_DIR}/release-preflight.sh"
readonly CARGO_BIN="${CARGO_BIN:-cargo}"
readonly PYTHON_BIN="${PYTHON_BIN:-python3}"
readonly RUST_TOOLCHAIN="${RELEASE_RUST_TOOLCHAIN:-1.97.0}"
readonly PYTHON_VERSION="${RELEASE_PYTHON_VERSION:-3.10.20}"
readonly CRATES_IO_API="https://crates.io/api/v1"
readonly POLL_TIMEOUT_SECONDS="${PUBLISH_POLL_TIMEOUT_SECONDS:-300}"
readonly POLL_INTERVAL_SECONDS="${PUBLISH_POLL_INTERVAL_SECONDS:-10}"
readonly CURL_TIMEOUT_SECONDS="${PUBLISH_CURL_TIMEOUT_SECONDS:-30}"
readonly -a PACKAGES=(
    pyo3_bindgen_engine
    pyo3_bindgen_macros
    pyo3_bindgen
    pyo3_bindgen_cli
)

CHECK_ONLY=false
REQUESTED_TAG=""
REMOTE_STATE=""
REMOTE_CHECKSUM=""
TEMP_FILES=()
LOCAL_CHECKSUMS=()
PUBLISH_NEEDED=()

usage() {
    cat <<'EOF'
Usage: scripts/publish-workspace.sh [--check] [--tag vX.Y.Z]

Publish the four pyo3_bindgen crates in dependency order. Normal mode runs the
full release preflight first. Reruns are safe only when crates.io's checksum for
an already-published exact version equals the locally packaged .crate checksum.

  --check       Validate metadata and print the publish plan only. No token,
                network access, build, or publication occurs.
  --tag TAG     Require TAG to equal v<workspace version> and pass it through to
                the release preflight.
  -h, --help    Show this help.

Polling can be tuned with PUBLISH_POLL_TIMEOUT_SECONDS,
PUBLISH_POLL_INTERVAL_SECONDS, and PUBLISH_CURL_TIMEOUT_SECONDS.
The checked-in release defaults require Rust 1.97.0 and CPython 3.10.20.
EOF
}

die() {
    printf 'crate publisher: %s\n' "$*" >&2
    exit 1
}

note() {
    printf 'crate publisher: %s\n' "$*"
}

require_command() {
    command -v "$1" >/dev/null 2>&1 || die "required command not found: $1"
}

cleanup() {
    if ((${#TEMP_FILES[@]} > 0)); then
        rm -f -- "${TEMP_FILES[@]}"
    fi
}
trap cleanup EXIT

is_positive_integer() {
    [[ "$1" =~ ^[1-9][0-9]*$ ]]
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

is_positive_integer "$POLL_TIMEOUT_SECONDS" || die "PUBLISH_POLL_TIMEOUT_SECONDS must be a positive integer"
is_positive_integer "$POLL_INTERVAL_SECONDS" || die "PUBLISH_POLL_INTERVAL_SECONDS must be a positive integer"
is_positive_integer "$CURL_TIMEOUT_SECONDS" || die "PUBLISH_CURL_TIMEOUT_SECONDS must be a positive integer"

require_command "$CARGO_BIN"
require_command "$PYTHON_BIN"
require_command curl
[[ "$RUST_TOOLCHAIN" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]] || die "RELEASE_RUST_TOOLCHAIN must be an exact X.Y.Z version"
[[ "$PYTHON_VERSION" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]] || die "RELEASE_PYTHON_VERSION must be an exact X.Y.Z version"
actual_python_version="$("$PYTHON_BIN" -c 'import sys; print(".".join(map(str, sys.version_info[:3])))')" || die "could not query ${PYTHON_BIN} version"
[[ "$actual_python_version" == "$PYTHON_VERSION" ]] || die "${PYTHON_BIN} is Python ${actual_python_version}; release requires ${PYTHON_VERSION}"
export PYO3_PYTHON="$PYTHON_BIN"
[[ -x "$PREFLIGHT" ]] || die "release preflight is not executable: ${PREFLIGHT}"

preflight_args=()
if [[ "$CHECK_ONLY" == true ]]; then
    preflight_args+=(--check)
fi
if [[ -n "$REQUESTED_TAG" ]]; then
    preflight_args+=(--tag "$REQUESTED_TAG")
fi
"$PREFLIGHT" "${preflight_args[@]}"

cd -- "$REPOSITORY_ROOT"

metadata_line="$({
    "$CARGO_BIN" "+${RUST_TOOLCHAIN}" metadata --format-version 1 --no-deps --locked
} | "$PYTHON_BIN" -c '
import json
import sys

ordered = [
    "pyo3_bindgen_engine",
    "pyo3_bindgen_macros",
    "pyo3_bindgen",
    "pyo3_bindgen_cli",
]
metadata = json.load(sys.stdin)
packages = {package["name"]: package for package in metadata["packages"]}
missing = [name for name in ordered if name not in packages]
if missing:
    raise SystemExit("missing release packages: " + ", ".join(missing))
versions = {packages[name]["version"] for name in ordered}
if len(versions) != 1:
    raise SystemExit("release packages do not share one version")
print(next(iter(versions)) + "\t" + metadata["target_directory"])
')" || die "could not read release package metadata"

IFS=$'\t' read -r workspace_version target_directory <<<"$metadata_line"
[[ -n "$workspace_version" && -n "$target_directory" ]] || die "incomplete package metadata"

if command -v sha256sum >/dev/null 2>&1; then
    readonly SHA256_TOOL=sha256sum
elif command -v shasum >/dev/null 2>&1; then
    readonly SHA256_TOOL=shasum
elif command -v openssl >/dev/null 2>&1; then
    readonly SHA256_TOOL=openssl
else
    die "required SHA-256 tool not found (sha256sum, shasum, or openssl)"
fi

if [[ "$CHECK_ONLY" == true ]]; then
    note "check OK: would publish version ${workspace_version} with Rust ${RUST_TOOLCHAIN} and Python ${PYTHON_VERSION} in this order:"
    printf '  %s\n' "${PACKAGES[@]}"
    exit 0
fi

sha256_file() {
    local file="$1"
    local checksum

    case "$SHA256_TOOL" in
        sha256sum)
            checksum="$(sha256sum -- "$file")"
            checksum="${checksum%% *}"
            ;;
        shasum)
            checksum="$(shasum -a 256 -- "$file")"
            checksum="${checksum%% *}"
            ;;
        openssl)
            checksum="$(openssl dgst -sha256 -r -- "$file")"
            checksum="${checksum%% *}"
            ;;
        *)
            die "internal error: unknown SHA-256 tool"
            ;;
    esac
    [[ "$checksum" =~ ^[0-9a-fA-F]{64}$ ]] || die "invalid local SHA-256 for ${file}"
    printf '%s\n' "$checksum" | tr '[:upper:]' '[:lower:]'
}

fetch_remote_checksum() {
    local package="$1"
    local version="$2"
    local body_file http_status version_state checksum

    body_file="$(mktemp)"
    TEMP_FILES+=("$body_file")
    if ! http_status="$(curl --silent --show-error --location --connect-timeout "$CURL_TIMEOUT_SECONDS" \
        --max-time "$CURL_TIMEOUT_SECONDS" --output "$body_file" --write-out '%{http_code}' \
        --user-agent "pyo3_bindgen-release-publisher/${version}" "${CRATES_IO_API}/crates/${package}/${version}")"; then
        return 1
    fi

    case "$http_status" in
        200)
            version_state="$("$PYTHON_BIN" -c '
import json
import re
import sys

with open(sys.argv[1], "rb") as response:
    version = json.load(response)["version"]
value = version["checksum"]
if not isinstance(value, str) or not re.fullmatch(r"[0-9a-fA-F]{64}", value):
    raise SystemExit("crates.io returned an invalid checksum")
state = "yanked" if version.get("yanked") else "active"
print(state + ":" + value.lower())
' "$body_file")" || return 1
            if [[ "$version_state" == yanked:* ]]; then
                die "${package} ${version} exists on crates.io but is yanked; resolve that release state manually"
            fi
            [[ "$version_state" == active:* ]] || return 1
            checksum="${version_state#active:}"
            REMOTE_STATE=exists
            REMOTE_CHECKSUM="$checksum"
            ;;
        404)
            REMOTE_STATE=missing
            REMOTE_CHECKSUM=""
            ;;
        *)
            printf 'crate publisher: crates.io returned HTTP %s for %s %s\n' "$http_status" "$package" "$version" >&2
            return 1
            ;;
    esac
}

wait_for_exact_checksum() {
    local package="$1"
    local version="$2"
    local local_checksum="$3"
    local deadline=$((SECONDS + POLL_TIMEOUT_SECONDS))

    while ((SECONDS < deadline)); do
        if fetch_remote_checksum "$package" "$version"; then
            if [[ "$REMOTE_STATE" == exists ]]; then
                if [[ "$REMOTE_CHECKSUM" == "$local_checksum" ]]; then
                    if CARGO_HTTP_TIMEOUT="$CURL_TIMEOUT_SECONDS" \
                        "$CARGO_BIN" "+${RUST_TOOLCHAIN}" info "${package}@${version}" \
                        --registry crates-io >/dev/null 2>&1; then
                        note "crates.io API and registry index confirm ${package} ${version} checksum ${local_checksum}"
                        return 0
                    fi
                    note "${package} ${version} has reached the API but not the Cargo registry index; retrying"
                fi
                if [[ "$REMOTE_CHECKSUM" != "$local_checksum" ]]; then
                    die "checksum mismatch for ${package} ${version}: crates.io=${REMOTE_CHECKSUM} local=${local_checksum}"
                fi
            fi
        else
            note "transient crates.io query failure for ${package} ${version}; retrying"
        fi
        sleep "$POLL_INTERVAL_SECONDS"
    done
    return 1
}

note "checking every local archive against crates.io before any publication"
for package in "${PACKAGES[@]}"; do
    crate_file="${target_directory}/package/${package}-${workspace_version}.crate"
    [[ -f "$crate_file" ]] || die "preflight did not produce expected package archive: ${crate_file}"
    local_checksum="$(sha256_file "$crate_file")"
    LOCAL_CHECKSUMS+=("$local_checksum")

    if ! fetch_remote_checksum "$package" "$workspace_version"; then
        die "could not determine crates.io state for ${package} ${workspace_version}"
    fi

    if [[ "$REMOTE_STATE" == exists ]]; then
        if [[ "$REMOTE_CHECKSUM" == "$local_checksum" ]]; then
            note "verified ${package} ${workspace_version}: exact checksum already published"
            PUBLISH_NEEDED+=(false)
        else
            die "refusing release: ${package} ${workspace_version} has crates.io=${REMOTE_CHECKSUM} local=${local_checksum}"
        fi
    else
        PUBLISH_NEEDED+=(true)
    fi
done

for index in "${!PACKAGES[@]}"; do
    package="${PACKAGES[$index]}"
    local_checksum="${LOCAL_CHECKSUMS[$index]}"

    if [[ "${PUBLISH_NEEDED[$index]}" == false ]]; then
        wait_for_exact_checksum "$package" "$workspace_version" "$local_checksum" || die "existing ${package} ${workspace_version} did not reach the Cargo registry index within ${POLL_TIMEOUT_SECONDS}s"
        note "skip ${package} ${workspace_version}: exact checksum already published"
        continue
    fi

    # Close the race between the all-package scan and this upload. A concurrent
    # matching upload is safe to skip; any other exact-version upload is fatal.
    if ! fetch_remote_checksum "$package" "$workspace_version"; then
        die "could not recheck crates.io state for ${package} ${workspace_version}"
    fi
    if [[ "$REMOTE_STATE" == exists ]]; then
        if [[ "$REMOTE_CHECKSUM" == "$local_checksum" ]]; then
            wait_for_exact_checksum "$package" "$workspace_version" "$local_checksum" || die "matching concurrent upload did not reach the Cargo registry index within ${POLL_TIMEOUT_SECONDS}s"
            note "skip ${package} ${workspace_version}: matching upload appeared concurrently"
            continue
        fi
        die "refusing concurrent version conflict for ${package} ${workspace_version}: crates.io=${REMOTE_CHECKSUM} local=${local_checksum}"
    fi

    note "publishing ${package} ${workspace_version}"
    if ! "$CARGO_BIN" "+${RUST_TOOLCHAIN}" publish --package "$package" --registry crates-io --locked; then
        note "cargo publish failed; checking whether an identical upload became visible"
        if wait_for_exact_checksum "$package" "$workspace_version" "$local_checksum"; then
            continue
        fi
        die "publish failed and no matching crates.io release appeared for ${package} ${workspace_version}"
    fi

    wait_for_exact_checksum "$package" "$workspace_version" "$local_checksum" || die "timed out after ${POLL_TIMEOUT_SECONDS}s waiting for ${package} ${workspace_version} on crates.io"
done

note "all release crates are present on crates.io with matching checksums"
