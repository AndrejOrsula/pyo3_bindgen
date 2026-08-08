#!/usr/bin/env bash

# Shared release-script policy. This file is sourced by the two public
# release entrypoints after they have enabled strict Bash mode.

readonly PINNED_RUST_TOOLCHAIN="1.97.0"
readonly PINNED_PYTHON_VERSION="3.10.20"
readonly -a RELEASE_PACKAGES=(
    pyo3_bindgen_engine
    pyo3_bindgen_macros
    pyo3_bindgen
    pyo3_bindgen_cli
)

release_common_resolve_executable() {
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

release_common_reject_pyo3_environment_overrides() {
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

release_common_validate_release_versions() {
    local check_only="$1"
    local rust_toolchain="$2"
    local python_version="$3"

    [[ "$rust_toolchain" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]] || die "RELEASE_RUST_TOOLCHAIN must be an exact X.Y.Z version"
    [[ "$python_version" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]] || die "RELEASE_PYTHON_VERSION must be an exact X.Y.Z version"
    if [[ "$check_only" == false ]]; then
        [[ "$rust_toolchain" == "$PINNED_RUST_TOOLCHAIN" ]] || die "normal release requires RELEASE_RUST_TOOLCHAIN=${PINNED_RUST_TOOLCHAIN}; got ${rust_toolchain}"
        [[ "$python_version" == "$PINNED_PYTHON_VERSION" ]] || die "normal release requires RELEASE_PYTHON_VERSION=${PINNED_PYTHON_VERSION}; got ${python_version}"
    fi
}

release_common_validate_python() {
    local python_bin="$1"
    local expected_version="$2"
    local require_linkable_cpython="$3"
    local actual_python_implementation actual_python_version python_shared

    if [[ "$require_linkable_cpython" == true ]]; then
        actual_python_implementation="$("$python_bin" -c 'import sys; print(sys.implementation.name)')" || die "could not query ${python_bin} implementation"
        [[ "$actual_python_implementation" == "cpython" ]] || die "${python_bin} is ${actual_python_implementation}; release requires CPython"
    elif [[ "$require_linkable_cpython" != false ]]; then
        die "internal error: invalid shared CPython validation mode"
    fi

    actual_python_version="$("$python_bin" -c 'import sys; print(".".join(map(str, sys.version_info[:3])))')" || die "could not query ${python_bin} version"
    [[ "$actual_python_version" == "$expected_version" ]] || die "${python_bin} is Python ${actual_python_version}; release requires ${expected_version}"

    if [[ "$require_linkable_cpython" == true ]]; then
        python_shared="$("$python_bin" -c \
            'import sysconfig; print(int(sysconfig.get_config_var("Py_ENABLE_SHARED") == 1))')" \
            || die "could not query whether ${python_bin} provides shared libpython"
        [[ "$python_shared" == "1" ]] || die "${python_bin} is static-only; release requires a shared, linkable CPython"
    fi
    export PYO3_PYTHON="$python_bin"
}

release_common_workspace_metadata() {
    local cargo_bin="$1"
    local python_bin="$2"
    local rust_toolchain="$3"
    local package_order="${4:-release}"

    {
        "$cargo_bin" "+${rust_toolchain}" metadata --format-version 1 --no-deps --locked
    } | "$python_bin" -c '
import json
import sys

package_order = sys.argv[1]
package_names = sys.argv[2:]
if package_order == "sorted":
    selected_names = sorted(package_names)
elif package_order == "release":
    selected_names = package_names
else:
    raise SystemExit("invalid release package ordering")

metadata = json.load(sys.stdin)
packages = {package["name"]: package for package in metadata["packages"]}
missing = [name for name in selected_names if name not in packages]
if missing:
    raise SystemExit("missing release packages: " + ", ".join(missing))

selected = [packages[name] for name in selected_names]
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

print(
    next(iter(versions))
    + "\t"
    + metadata["target_directory"]
    + "\t"
    + next(iter(repositories))
)
' "$package_order" "${RELEASE_PACKAGES[@]}"
}
