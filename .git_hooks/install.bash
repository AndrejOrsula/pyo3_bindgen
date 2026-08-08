#!/usr/bin/env bash
set -e

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" >/dev/null 2>&1 && pwd -P)"
REPOSITORY_DIR="$(dirname "${SCRIPT_DIR}")"

# Install pre-commit if not detected
if ! command -v pre-commit >/dev/null 2>&1; then
    if command -v python >/dev/null 2>&1; then
        PYTHON_BIN=python
    elif command -v python3 >/dev/null 2>&1; then
        PYTHON_BIN=python3
    else
        printf '%s\n' 'python or python3 is required to install pre-commit' >&2
        exit 1
    fi
    "${PYTHON_BIN}" -m pip install --user "pre-commit==4.6.0"
fi

# Install local git hooks for this repository
cd "${REPOSITORY_DIR}"
pre-commit install --install-hooks --config "${REPOSITORY_DIR}/.pre-commit-config.yaml"
cd -
