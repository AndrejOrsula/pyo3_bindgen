#!/usr/bin/env bash
set -euo pipefail

readonly zig_version="0.17.1"
# One pinned Zig release per supported Linux architecture.
case "$(uname -m)" in
    x86_64)
        zig_host="x86_64-linux"
        zig_sha256="3581863e3cbcfd0fce0efc682ce7e9e93da96668a977791d356a26d2a7e9b17a"
        ;;
    aarch64)
        zig_host="aarch64-linux"
        zig_sha256="a1546d5646eb184437918d6635ca6b762a0e889eac09cef720ee7a1ed3fe7795"
        ;;
    *)
        printf 'no pinned Zig for host architecture: %s\n' "$(uname -m)" >&2
        exit 2
        ;;
esac
readonly zig_host zig_sha256
readonly zig_archive="zig-${zig_host}-${zig_version}.tar.xz"

if [[ "$#" -ne 1 ]]; then
    printf 'usage: %s <rust-target>\n' "$0" >&2
    exit 2
fi
target="$1"
case "$target" in
    aarch64-apple-darwin) zig_target="aarch64-macos" ;;
    x86_64-apple-darwin) zig_target="x86_64-macos" ;;
    x86_64-pc-windows-gnu) zig_target="x86_64-windows-gnu" ;;
    *)
        printf 'unsupported cross target: %s\n' "$target" >&2
        exit 2
        ;;
esac

runner_temp="${RUNNER_TEMP:?RUNNER_TEMP must name the job temporary directory}"
github_env="${GITHUB_ENV:?GITHUB_ENV must name the workflow environment file}"
[[ "$runner_temp" == /* && -d "$runner_temp" ]] || {
    printf 'RUNNER_TEMP must be an existing absolute directory: %s\n' "$runner_temp" >&2
    exit 1
}
[[ "$github_env" == /* ]] || {
    printf 'GITHUB_ENV must be an absolute path: %s\n' "$github_env" >&2
    exit 1
}

archive_path="${runner_temp}/${zig_archive}"
if [[ ! -e "$archive_path" ]]; then
    download_path="$(mktemp "${runner_temp}/zig-download.XXXXXX")"
    trap 'rm -f -- "$download_path"' EXIT
    curl --fail --location --retry 3 --output "$download_path" \
        "https://ziglang.org/download/${zig_version}/${zig_archive}"
    printf '%s  %s\n' "$zig_sha256" "$download_path" | sha256sum --check --status || {
        printf 'Zig archive SHA-256 mismatch\n' >&2
        exit 1
    }
    mv -- "$download_path" "$archive_path"
    trap - EXIT
fi
printf '%s  %s\n' "$zig_sha256" "$archive_path" | sha256sum --check --status || {
    printf 'cached Zig archive SHA-256 mismatch: %s\n' "$archive_path" >&2
    exit 1
}

tool_dir="$(mktemp -d "${runner_temp}/pyo3-bindgen-zig.XXXXXX")"
tar -xJf "$archive_path" -C "$tool_dir" --strip-components=1
zig="${tool_dir}/zig"
[[ -x "$zig" ]] || {
    printf 'verified Zig archive did not contain an executable compiler\n' >&2
    exit 1
}
[[ "$("$zig" version)" == "$zig_version" ]] || {
    printf 'unexpected Zig compiler version: %s\n' "$("$zig" version)" >&2
    exit 1
}

cc_wrapper="${tool_dir}/zig-cc"
ar_wrapper="${tool_dir}/zig-ar"
cat > "$cc_wrapper" <<EOF
#!/usr/bin/env bash
set -euo pipefail
args=()
while (( \$# )); do
  arg="\$1"
  shift
  case "\$arg" in
    --target=arm64-apple-macosx|--target=aarch64-apple-darwin)
      arg=--target=aarch64-macos
      ;;
    --target=x86_64-apple-macosx|--target=x86_64-apple-darwin)
      arg=--target=x86_64-macos
      ;;
    --target=x86_64-pc-windows-gnu)
      arg=--target=x86_64-windows-gnu
      ;;
    --target)
      if (( \$# )); then
        case "\$1" in
          arm64-apple-macosx|aarch64-apple-darwin) arg=--target=aarch64-macos ; shift ;;
          x86_64-apple-macosx|x86_64-apple-darwin) arg=--target=x86_64-macos ; shift ;;
          x86_64-pc-windows-gnu) arg=--target=x86_64-windows-gnu ; shift ;;
        esac
      fi
      ;;
  esac
  args+=("\$arg")
done
exec "$zig" cc -target "$zig_target" "\${args[@]}"
EOF
cat > "$ar_wrapper" <<EOF
#!/usr/bin/env bash
set -euo pipefail
exec "$zig" ar "\$@"
EOF
chmod 755 "$cc_wrapper" "$ar_wrapper"

normalized_target="${target//-/_}"
printf 'CC_%s=%s\nAR_%s=%s\n' "$normalized_target" "$cc_wrapper" "$normalized_target" "$ar_wrapper" >> "$github_env"
printf 'Configured verified Zig %s for %s (%s)\n' "$zig_version" "$target" "$zig_target"
