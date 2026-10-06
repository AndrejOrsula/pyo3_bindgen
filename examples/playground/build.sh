#!/usr/bin/env bash
# Builds the browser playground into a static directory.
#
# Usage: examples/playground/build.sh [OUTPUT_DIR]
#
# Compiles pyo3_bindgen for Pyodide with the toolchain that Pyodide pins, then
# copies the page, its Python glue and the wheel into OUTPUT_DIR (default:
# examples/playground/target/site). Needs Python 3.14 (set PYTHON to choose
# it), rustup and network access for the Pyodide cross-build environment.
set -euo pipefail

PYODIDE_VERSION="314.0.7"
PYODIDE_BUILD_VERSION="0.39.1"

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
repo="$(cd "${here}/../.." && pwd)"
output="${1:-${here}/target/site}"
python="${PYTHON:-python3.14}"

# The output is replaced, so it must be new, empty, or an earlier build: a
# playground.json naming its Pyodide beside the page and its wheels.
earlier_build() {
    [[ -f "$1/playground.json" && -f "$1/index.html" && -d "$1/wheels" ]] &&
    grep -q '"pyodide_url"' "$1/playground.json"
}
if [[ -e "${output}" && -n "$(ls -A "${output}")" ]] && ! earlier_build "${output}"; then
    echo "refusing to replace ${output}: it is not empty and holds no earlier playground build" >&2
    exit 1
fi

work="$(mktemp -d)"
trap 'rm -rf "${work}"' EXIT

if command -v uv >/dev/null; then
    uv venv --quiet --python "${python}" "${work}/venv"
    uv pip install --quiet --python "${work}/venv/bin/python" "pyodide-build==${PYODIDE_BUILD_VERSION}"
else
    "${python}" -m venv "${work}/venv"
    "${work}/venv/bin/python" -m pip install --quiet "pyodide-build==${PYODIDE_BUILD_VERSION}"
fi
export PATH="${work}/venv/bin:${PATH}"

pyodide xbuildenv install "${PYODIDE_VERSION}"
pyodide xbuildenv install-emscripten
emsdk="$(pyodide config get emsdk_dir)"
# shellcheck source=/dev/null
source "${emsdk}/emsdk_env.sh" >/dev/null 2>&1

toolchain="$(pyodide config get rust_toolchain)"
rustup toolchain install "${toolchain}" --profile minimal --target wasm32-unknown-emscripten
export RUSTUP_TOOLCHAIN="${toolchain}"
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-${here}/target}"

(cd "${here}" && pyodide build --outdir "${work}/dist")
wheels=("${work}"/dist/pyo3_bindgen_playground-*.whl)
if [[ ! -f "${wheels[0]}" || -n "${wheels[1]:-}" ]]; then
    echo "expected exactly one playground wheel in ${work}/dist" >&2
    exit 1
fi
wheel="$(basename "${wheels[0]}")"

revision="$(git -C "${repo}" rev-parse HEAD)"
# The starter crate may pin the generator to this commit when a branch of the
# public repository, which its README names, contains it and the generator's
# own sources are unmodified, even if the playground or documentation are.
public="https://github.com/AndrejOrsula/pyo3_bindgen.git"
generator_revision=""
if [[ -z "$(git -C "${repo}" status --porcelain -- crates Cargo.toml Cargo.lock)" ]]; then
    while read -r head _; do
        if git -C "${repo}" merge-base --is-ancestor "${revision}" "${head}" 2>/dev/null; then
            generator_revision="${revision}"
            break
        fi
    done < <(git ls-remote --heads "${public}" 2>/dev/null || true)
fi
[[ -z "$(git -C "${repo}" status --porcelain)" ]] || revision="${revision}-dirty"
generator="$("${python}" -c 'import sys, tomllib; print(tomllib.load(open(sys.argv[1], "rb"))["workspace"]["package"]["version"])' "${repo}/Cargo.toml")"

rm -rf "${output}"
mkdir -p "${output}/wheels" "${output}/examples"
cp "${here}"/site/{index.html,style.css,theme.js,app.js,worker.js,highlight.js,overview.js,playground.py} "${output}/"
cp "${here}"/site/examples/*.py "${output}/examples/"
cp "${wheels[0]}" "${output}/wheels/${wheel}"
cat >"${output}/playground.json" <<EOF
{
  "build": "${revision}",
  "generator": "${generator}",
  "generator_revision": "${generator_revision}",
  "pyodide": "${PYODIDE_VERSION}",
  "pyodide_url": "https://cdn.jsdelivr.net/pyodide/v${PYODIDE_VERSION}/full/",
  "wheel": "wheels/${wheel}"
}
EOF
echo "playground built in ${output} (${wheel}, build ${revision})"
