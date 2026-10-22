#![allow(clippy::unwrap_used)]
#[path = "support/owned_temp.rs"]
mod owned_temp;

use assert_cmd::cargo::cargo_bin_cmd;
use owned_temp::TempDir;
use serde_json::Value;
use std::{env, fs, time::Duration};

const OVERLOADS: &str = "pyo3_bindgen.overloads";
const RUNTIME_PROBE: &str = "_capture_runtime_probe.json";

fn command(directory: &TempDir) -> assert_cmd::Command {
    fs::write(
        directory.join("sitecustomize.py"),
        r#"import json as _json
import pathlib as _pathlib
import sys as _sys
import typing as _typing
try:
    import typing_extensions as _typing_extensions
except ImportError:
    _typing_extensions = None

_pathlib.Path("_capture_runtime_probe.json").write_text(_json.dumps({
    "path": _sys.path,
    "version": list(_sys.version_info[:3]),
    "typing_provider": callable(getattr(_typing, "get_overloads", None)),
    "typing_extensions_provider": callable(
        getattr(_typing_extensions, "get_overloads", None)
    ),
}))
"#,
    )
    .unwrap();

    let mut python_paths = env::var_os("PYTHONPATH")
        .map(|value| env::split_paths(&value).collect::<Vec<_>>())
        .unwrap_or_default();
    python_paths.insert(0, directory.path().to_path_buf());
    let python_path = env::join_paths(python_paths).expect("valid PYTHONPATH entries");

    let mut command = cargo_bin_cmd!("pyo3_bindgen");
    command
        .current_dir(directory)
        .timeout(Duration::from_secs(45))
        .env_remove("RUST_LOG")
        .env_remove("PYTHONHOME")
        .env_remove("PYTHONSTARTUP")
        .env("PYTHONPATH", python_path)
        .arg("capture");
    command
}

fn child_runtime(directory: &TempDir) -> Value {
    let probe: Value =
        serde_json::from_slice(&fs::read(directory.join(RUNTIME_PROBE)).unwrap()).unwrap();
    let child_path = probe["path"].as_array().unwrap();
    assert!(
        child_path
            .iter()
            .any(|path| path.as_str() == directory.path().to_str()),
        "child interpreter lost fixture path: {child_path:?}"
    );
    let inherited_paths = env::var_os("PYTHONPATH")
        .map(|value| env::split_paths(&value).collect::<Vec<_>>())
        .unwrap_or_default();
    for inherited in inherited_paths {
        assert!(
            child_path
                .iter()
                .any(|path| path.as_str() == inherited.to_str()),
            "child interpreter lost inherited PYTHONPATH entry {}: {child_path:?}",
            inherited.display()
        );
    }
    probe
}

fn capture_bytes(directory: &TempDir, args: &[&str]) -> Vec<u8> {
    capture_bytes_with_expected_annotation_loss(directory, args, None)
}

fn stdlib_overload_provider_available(runtime: &Value) -> bool {
    runtime["typing_provider"] == true
}

fn capture_bytes_with_expected_annotation_loss(
    directory: &TempDir,
    args: &[&str],
    expected_annotation_loss: Option<(&str, usize)>,
) -> Vec<u8> {
    let strict = command(directory).args(args).output().unwrap();
    let runtime = child_runtime(directory);
    if strict.status.success() {
        assert!(
            expected_annotation_loss.is_none(),
            "capture unexpectedly succeeded despite expected annotation loss"
        );
        return strict.stdout;
    }

    assert_eq!(
        strict.stdout.as_slice(),
        b"",
        "incomplete strict capture wrote stdout"
    );
    let stderr = String::from_utf8_lossy(&strict.stderr);
    assert!(stderr.contains("capture_incomplete"), "{stderr}");
    if expected_annotation_loss.is_none() {
        assert!(
            !stdlib_overload_provider_available(&runtime),
            "strict capture failed without the expected overload capability: {runtime}"
        );
    }

    let partial = command(directory)
        .args(args)
        .arg("--allow-partial")
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let captured = envelope(&partial);
    let losses =
        captured["extensions"]["pyo3_bindgen.capture"]["assessment"]["representation"]["losses"]
            .as_array()
            .unwrap();
    let has_overloads_loss = losses
        .iter()
        .any(|loss| loss["reason"] == "overloads_unavailable");
    assert_eq!(
        has_overloads_loss,
        !stdlib_overload_provider_available(&runtime),
        "overload loss did not match runtime provider availability: {captured}"
    );
    if let Some((symbol, position)) = expected_annotation_loss {
        let matching_annotation_losses = losses
            .iter()
            .filter(|loss| {
                loss["position"]["kind"] == "parameter"
                    && loss["position"]["value"] == position
                    && loss["reason"] == "annotation_not_representable"
                    && loss["symbol"] == symbol
            })
            .count();
        assert_eq!(
            matching_annotation_losses, 1,
            "expected exactly one unsupported annotation loss: {captured}"
        );
        assert_eq!(
            losses.len(),
            1 + usize::from(has_overloads_loss),
            "{captured}"
        );
    } else {
        assert_eq!(losses.len(), 1, "{captured}");
        assert_eq!(losses[0]["reason"], "overloads_unavailable", "{captured}");
    }
    partial
}

fn envelope(bytes: &[u8]) -> Value {
    assert_eq!(bytes.last(), Some(&b'\n'));
    serde_json::from_slice(bytes).unwrap()
}

#[test]
fn capture_help_lists_independent_type_family_acquisition_flags() {
    let directory = TempDir::create("capture_type_families_help");
    let result = command(&directory).arg("--help").assert().success();
    let help = String::from_utf8_lossy(&result.get_output().stdout);
    for flag in ["--typed-numpy", "--literal-unions", "--overloads"] {
        assert!(help.contains(flag), "missing {flag}: {help}");
    }
}

#[test]
fn omitted_type_family_flags_keep_deterministic_default_capture_bytes() {
    let directory = TempDir::create("capture_type_families_default");
    fs::write(
        directory.join("sample.py"),
        "def answer(value: int) -> int:\n    return value\n",
    )
    .unwrap();
    let args = ["-m", "sample", "--no-traverse-submodules"];
    let first = capture_bytes(&directory, &args);
    let second = capture_bytes(&directory, &args);
    assert_eq!(first, second);
    let captured = envelope(&first);
    assert_eq!(
        captured["schema"]["modules"][0]["functions"][0]["name"],
        "sample.answer"
    );
    assert!(captured["extensions"].get(OVERLOADS).is_none());
    assert!(
        captured["extensions"]
            .get("pyo3_bindgen.literal_unions")
            .is_none()
    );
}

#[test]
fn typed_numpy_flag_is_accepted_independently() {
    let directory = TempDir::create("capture_type_families_numpy");
    fs::write(
        directory.join("sample.py"),
        "def identity(value: 'numpy.ndarray[tuple[int, int], numpy.dtype[numpy.float32]]'):\n    return value\n",
    )
    .unwrap();
    let args = ["-m", "sample", "--no-traverse-submodules", "--typed-numpy"];
    let output = if cfg!(feature = "numpy") {
        capture_bytes(&directory, &args)
    } else {
        capture_bytes_with_expected_annotation_loss(&directory, &args, Some(("sample.identity", 0)))
    };
    let captured = envelope(&output);
    let annotation = &captured["schema"]["modules"][0]["functions"][0]["params"][0]["annotation"];
    if cfg!(feature = "numpy") {
        assert_eq!(
            annotation,
            "numpy.ndarray[tuple[int, int], numpy.dtype[numpy.float32]]"
        );
    } else {
        // Typed NumPy normalization is gated by the engine's `numpy` Cargo feature.
        // Without it, capture keeps the existing dynamic fallback even when the flag is set.
        assert_eq!(annotation, "typing.Any");
    }
}

#[test]
fn literal_union_flag_preserves_runtime_annotation_in_capture() {
    let directory = TempDir::create("capture_type_families_literal");
    fs::write(
        directory.join("sample.py"),
        "from typing import Literal\ndef choose(value: Literal['red', 'blue']) -> Literal['red', 'blue']:\n    return value\n",
    )
    .unwrap();
    let output = capture_bytes(
        &directory,
        &[
            "-m",
            "sample",
            "--no-traverse-submodules",
            "--literal-unions",
        ],
    );
    let captured = envelope(&output);
    let probe: Value =
        serde_json::from_slice(&fs::read(directory.join(RUNTIME_PROBE)).unwrap()).unwrap();
    // Python 3.14 keeps annotations as strings, so capture qualifies the module-bound
    // `Literal` name through the module globals.
    let expected = if probe["version"][0] == 3 && probe["version"][1].as_u64() >= Some(14) {
        "typing.Literal['red', 'blue']"
    } else {
        "Literal['red', 'blue']"
    };
    assert_eq!(
        captured["schema"]["modules"][0]["functions"][0]["params"][0]["annotation"],
        expected
    );
    assert_eq!(
        captured["schema"]["modules"][0]["functions"][0]["return_type"],
        expected
    );
}

#[test]
fn overload_capture_extension_replays_when_available_and_reports_the_real_fallback() {
    let directory = TempDir::create("capture_type_families_overloads");
    fs::write(
        directory.join("sample.py"),
        r#"import json as _json
import pathlib as _pathlib
import sys as _sys
import typing as _typing

try:
    import typing_extensions as _typing_extensions
except ImportError:
    _typing_extensions = None

_typing_provider = callable(getattr(_typing, "get_overloads", None))
_extensions_provider = callable(
    getattr(_typing_extensions, "get_overloads", None)
)
if _typing_provider:
    from typing import overload as _overload
    _provider = "typing"
elif _extensions_provider:
    from typing_extensions import overload as _overload
    _provider = "typing_extensions"
else:
    from typing import overload as _overload
    _provider = None

_pathlib.Path("runtime-probe.json").write_text(_json.dumps({
    "path": _sys.path,
    "version": list(_sys.version_info[:3]),
    "typing_provider": _typing_provider,
    "typing_extensions_provider": _extensions_provider,
    "provider": _provider,
}))

@_overload
def choose(value: int) -> int: ...
@_overload
def choose(value: str) -> str: ...
def choose(value):
    return value
"#,
    )
    .unwrap();
    let result = command(&directory)
        .args(["-m", "sample", "--no-traverse-submodules", "--overloads"])
        .output()
        .unwrap();
    let child_runtime = child_runtime(&directory);
    let probe: Value =
        serde_json::from_slice(&fs::read(directory.join("runtime-probe.json")).unwrap()).unwrap();
    assert_eq!(probe["version"], child_runtime["version"]);
    assert_eq!(probe["typing_provider"], child_runtime["typing_provider"]);
    assert_eq!(
        probe["typing_extensions_provider"],
        child_runtime["typing_extensions_provider"]
    );
    let expected_provider = if probe["typing_provider"] == true {
        Some("typing")
    } else if probe["typing_extensions_provider"] == true {
        Some("typing_extensions")
    } else {
        None
    };
    assert_eq!(probe["provider"].as_str(), expected_provider);
    let capability = stdlib_overload_provider_available(&probe);
    if capability {
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
    } else {
        assert!(!result.status.success());
        let stderr = String::from_utf8_lossy(&result.stderr);
        assert!(stderr.contains("capture_incomplete"), "{stderr}");
    }

    let captured = if result.status.success() {
        result.stdout
    } else {
        capture_bytes(
            &directory,
            &["-m", "sample", "--no-traverse-submodules", "--overloads"],
        )
    };
    let value = envelope(&captured);
    assert_eq!(
        value["extensions"]["pyo3_bindgen.capture"]["runtime"]["version"],
        probe["version"]
    );
    let groups = value["extensions"][OVERLOADS]["groups"].as_array().unwrap();
    let expected_groups = usize::from(expected_provider.is_some());
    assert_eq!(groups.len(), expected_groups);
    if let Some(group) = groups.first() {
        assert_eq!(group["path"], "sample.choose");
        fs::write(directory.join("capture.json"), captured).unwrap();

        let replay = cargo_bin_cmd!("pyo3_bindgen")
            .current_dir(&directory)
            .args(["--ir", "capture.json", "--overloads"])
            .assert()
            .success();
        let rust = String::from_utf8_lossy(&replay.get_output().stdout);
        assert!(rust.contains("choose_overload_1"), "{rust}");
        assert!(rust.contains("choose_overload_2"), "{rust}");
    } else {
        let losses =
            value["extensions"]["pyo3_bindgen.capture"]["assessment"]["representation"]["losses"]
                .as_array()
                .unwrap();
        assert!(
            losses
                .iter()
                .any(|loss| loss["reason"] == "overloads_unavailable"),
            "unavailable overload inspection was not reported: {value}"
        );
    }
}
