#!/usr/bin/env bash
# Builds the browser playground into a static directory.
#
# Usage: examples/playground/build.sh [OUTPUT_DIR]
#
# Builds the curated examples with the native CLI, then compiles pyo3_bindgen
# for Pyodide and copies both pages into OUTPUT_DIR (default:
# examples/playground/target/site). Needs Python 3.14.2 (set PYTHON to choose
# it), rustup, Node.js from Emscripten, and network access for pinned assets.
set -euo pipefail

PYODIDE_VERSION="314.0.8"
PYODIDE_BUILD_VERSION="0.39.4"
PLAYGROUND_COMPILER_CACHE="${PLAYGROUND_COMPILER_CACHE:-${TMPDIR:-/tmp}/pyo3-bindgen-compiler-cache}"

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# The site serves Pyodide's core runtime itself; these SHA-256 pins name its exact
# bytes. A version bump replaces the pins file with one for the new version.
pyodide_pins="${here}/pyodide-${PYODIDE_VERSION}.sha256"
repo="$(cd "${here}/../.." && pwd)"
output="${1:-${here}/target/site}"
python="${PYTHON:-python3.14}"
native_cli="${PLAYGROUND_NATIVE_CLI:-}"

# Validate before expensive generation so malformed or user-owned output is
# rejected without doing the build work. Revalidate immediately before removal
# in case anything changed while the build was running.
validate_output() {
    "${python}" "${here}/validate-build-output.py" "$1"
}
if [[ -L "${output}" ]]; then
    echo "refusing to replace ${output}: output directory is a symlink" >&2
    exit 1
elif [[ -e "${output}" ]] && ! validate_output "${output}"; then
    echo "refusing to replace ${output}: use a fresh build output, then carry forward Pages notices during delivery" >&2
    exit 1
fi

if [[ ! -f "${pyodide_pins}" ]]; then
    echo "no SHA-256 pins for the Pyodide ${PYODIDE_VERSION} runtime: ${pyodide_pins}" >&2
    exit 1
fi

work="$(mktemp -d)"
trap 'rm -rf "${work}"' EXIT

# The native CLI must be linked before the Pyodide environment changes Rust's
# toolchain and Python-related environment. CI can supply its already-built CLI.
if [[ -z "${native_cli}" ]]; then
    native_target="${here}/target/native-cli"
    (cd "${repo}" && PYO3_PYTHON="${python}" CARGO_TARGET_DIR="${native_target}" cargo build --locked --package pyo3_bindgen_cli)
    native_cli="${native_target}/debug/pyo3_bindgen"
fi
if [[ ! -x "${native_cli}" ]]; then
    echo "native CLI is missing or not executable: ${native_cli}" >&2
    exit 1
fi
"${python}" "${here}/build-curated.py" --cli "${native_cli}" --python "${python}" --output "${work}/curated"

if command -v uv >/dev/null; then
    uv venv --quiet --python "${python}" "${work}/venv"
    uv pip install --quiet --python "${work}/venv/bin/python" "pyodide-build==${PYODIDE_BUILD_VERSION}"
else
    "${python}" -m venv "${work}/venv"
    "${work}/venv/bin/python" -m pip install --quiet "pyodide-build==${PYODIDE_BUILD_VERSION}"
fi
export PATH="${work}/venv/bin:${PATH}"

pyodide xbuildenv install "${PYODIDE_VERSION}"
# pyodide-build does not verify the cross-build environment it downloads, so the
# runtime copied from it must match the committed pins.
pyodide_dist="$(pyodide config get dist_dir)"
mapfile -t pyodide_runtime < <(sed -n 's/^[0-9a-f]\{64\}  //p' "${pyodide_pins}")
mkdir "${work}/pyodide"
cp "${pyodide_runtime[@]/#/${pyodide_dist}/}" "${work}/pyodide/"
(cd "${work}/pyodide" && sha256sum --check --strict --quiet "${pyodide_pins}")
pyodide xbuildenv install-emscripten
emsdk="$(pyodide config get emsdk_dir)"
# shellcheck source=/dev/null
source "${emsdk}/emsdk_env.sh" >/dev/null 2>&1

# The compiler assets use a private Rust 1.100.0 toolchain and the same
# Emscripten environment. The builder verifies every cached/downloaded input.
"${python}" "${here}/build-compiler.py" --output "${work}/compiler" --cache-dir "${PLAYGROUND_COMPILER_CACHE}"

toolchain="$(pyodide config get rust_toolchain)"
rustup toolchain install "${toolchain}" --profile minimal --target wasm32-unknown-emscripten
if ! rustup target list --installed --toolchain "${toolchain}" | grep -Fxq wasm32-unknown-emscripten; then
    echo "wasm32-unknown-emscripten is not installed for Rust toolchain ${toolchain}" >&2
    exit 1
fi
export RUSTUP_TOOLCHAIN="${toolchain}"
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-${here}/target}"

(cd "${here}" && pyodide build --outdir "${work}/dist")
wheels=("${work}"/dist/pyo3_bindgen_playground-*.whl)
if [[ ! -f "${wheels[0]}" || -n "${wheels[1]:-}" ]]; then
    echo "expected exactly one playground wheel in ${work}/dist" >&2
    exit 1
fi
wheel="$(basename "${wheels[0]}")"
wheel_sha256="$("${python}" -c 'import hashlib,sys; f=open(sys.argv[1], "rb"); print(hashlib.file_digest(f, "sha256").hexdigest()); f.close()' "${wheels[0]}")"

revision="$(git -C "${repo}" rev-parse HEAD)"
# The starter crate may pin the generator to this commit when a branch of the
# public repository, which its README names, contains it and the generator's
# own sources are unmodified, even if the playground or documentation are.
public="https://github.com/AndrejOrsula/pyo3_bindgen.git"
generator_revision=""
if [[ -z "$(git -C "${repo}" status --porcelain -- crates Cargo.toml Cargo.lock)" ]]; then
    allow_unpinned="${PLAYGROUND_ALLOW_UNPINNED_GENERATOR:-0}"
    if remote_heads="$(git -C "${repo}" ls-remote --heads "${public}" 2>&1)"; then
        while read -r head _; do
            [[ -n "${head}" ]] || continue
            if git -C "${repo}" merge-base --is-ancestor "${revision}" "${head}" 2>/dev/null; then
                generator_revision="${revision}"
                break
            fi
        done <<<"${remote_heads}"
        # A private or unpublished commit is expected: the starter then names no revision.
        if [[ -z "${generator_revision}" ]]; then
            echo "note: public generator branches do not contain ${revision}; the starter crate names no generator revision" >&2
        fi
    elif [[ "${allow_unpinned}" == 1 ]]; then
        echo "WARNING: cannot query public generator branches; starter crate will use an unpinned generator dependency because PLAYGROUND_ALLOW_UNPINNED_GENERATOR=1: ${remote_heads}" >&2
    else
        echo "cannot query public generator branches: ${remote_heads}; set PLAYGROUND_ALLOW_UNPINNED_GENERATOR=1 to continue without a generator revision pin" >&2
        exit 1
    fi
fi
[[ -z "$(git -C "${repo}" status --porcelain)" ]] || revision="${revision}-dirty"
generator="$("${python}" -c 'import sys, tomllib; print(tomllib.load(open(sys.argv[1], "rb"))["workspace"]["package"]["version"])' "${repo}/Cargo.toml")"

compiler_download_bytes="$("${python}" -c 'import json,sys; print(json.load(open(sys.argv[1], encoding="utf-8"))["download_bytes"])' "${work}/compiler/manifest.json")"

# Validation and removal below are separate pathname operations. They assume that no
# other writer renames or replaces entries in the output's parent directory during
# the build, so keep the output under a directory that only this build writes.
if [[ -e "${output}" || -L "${output}" ]]; then
    if [[ -L "${output}" ]] || ! validate_output "${output}"; then
        echo "refusing to replace ${output}: output changed during the build; use a fresh build output, then carry forward Pages notices during delivery" >&2
        exit 1
    fi
    rm -rf "${output}"
fi
mkdir -p "${output}/wheels/${wheel_sha256}" "${output}/examples" "${output}/curated" "${output}/compiler" "${output}/fonts"
cp "${here}"/site/{index.html,style.css,theme.js,app.js,worker.js,compiler.js,compiler-worker.js,highlight.js,overview.js,examples.js,playground.py,zip.js} "${output}/"
cp "${here}/site/tokens.css" "${output}/"
cp "${here}/site/fonts/"{Inter4.woff2,OFL.txt} "${output}/fonts/"
cp "${here}"/site/examples/*.py "${output}/examples/"
cp "${here}"/site/curated/{index.html,style.css,app.js} "${output}/curated/"
cp "${work}/curated/examples.json" "${output}/curated/"
cp -R "${work}/curated/archives" "${output}/curated/"
cp -R "${work}/compiler/." "${output}/compiler/"
cp -R "${work}/pyodide" "${output}/pyodide"
cp "${wheels[0]}" "${output}/wheels/${wheel_sha256}/${wheel}"
cat >"${output}/playground.json" <<EOF
{
  "build": "${revision}",
  "generator": "${generator}",
  "generator_revision": "${generator_revision}",
  "pyodide": "${PYODIDE_VERSION}",
  "pyodide_url": "pyodide/",
  "pyodide_packages_url": "https://cdn.jsdelivr.net/pyodide/v${PYODIDE_VERSION}/full/",
  "compiler": "compiler/manifest.json",
  "compiler_download_bytes": ${compiler_download_bytes},
  "wheel": "wheels/${wheel_sha256}/${wheel}"
}
EOF
echo "playground built in ${output} (${wheel}, sha256 ${wheel_sha256}, build ${revision})"
