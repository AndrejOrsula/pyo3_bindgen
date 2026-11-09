//! Exhaustive doctor DTO fixtures; no environment inspection or Python execution.
use super::*;
use crate::schema_support;
use serde_json::Value;

fn encoded() -> EncodedString {
    EncodedString {
        value: "parity".into(),
        lossy: true,
    }
}

fn build() -> BuildDocument {
    BuildDocument {
        generator_version: "0.6.0",
        pyo3_version: Some("0.30.1"),
        rustc_version: Some("1.92.0"),
        host: "x86_64-unknown-linux-gnu",
        target: "x86_64-unknown-linux-gnu",
        effective_features: vec!["numpy"],
        python: PythonBuildDocument {
            implementation: "CPython",
            version: "3.12".into(),
            executable: Some("python3"),
            target_implementation: "CPython",
            target_version: "3.12".into(),
            target_abi: "exact",
            abi_kind: "exact",
            limited_api: false,
            free_threaded: false,
            shared: true,
            library: Some("python3.12"),
            library_directory: Some("lib"),
            pointer_width: Some(64),
            initialization_supported: true,
        },
    }
}

fn runtime() -> probe::Runtime {
    probe::Runtime {
        implementation: "CPython".into(),
        version: "3.12.0".into(),
        executable: encoded(),
        prefix: encoded(),
        base_prefix: encoded(),
        sys_path: vec![encoded()],
    }
}

fn inspection(status: &'static str) -> Inspection {
    let mut result = Inspection {
        status,
        runtime: Some(runtime()),
        modules: vec![probe::Module {
            name: "parity".into(),
            status: "ok".into(),
            error: None,
        }],
        stdout: Some(encoded()),
        stderr: Some(encoded()),
        exit_code: Some(0),
    };
    if status == "failed" {
        result.modules.extend(
            ["error", "unavailable"]
                .into_iter()
                .map(|status| probe::Module {
                    name: "parity".into(),
                    status: status.into(),
                    error: (status == "error").then(|| "failure".into()),
                }),
        );
    }
    if status == "not_requested" {
        result.runtime = None;
        result.modules.clear();
        result.stdout = None;
        result.stderr = None;
        result.exit_code = None;
    }
    result
}

fn diagnostics() -> Vec<Diagnostic> {
    [
        "path_python_missing",
        "build_python_missing",
        "python_selection_ignored",
        "runtime_metadata_unavailable",
        "runtime_metadata_unsupported",
        "runtime_version_mismatch",
        "feature_missing",
        "module_import_failed",
        "runtime_inspection_failed",
        "runtime_initialization_unsupported",
        "probe_start_failed",
        "probe_exit_failed",
        "probe_protocol_failed",
        "probe_timeout",
        "probe_output_limit",
        "probe_io_failed",
        "probe_cleanup_failed",
    ]
    .into_iter()
    .enumerate()
    .map(|(index, code)| Diagnostic {
        severity: ["warning", "error"][index % 2],
        code,
        message: "diagnostic".into(),
        guidance: "guidance",
    })
    .collect()
}

fn document(status: &'static str, windows_names: bool) -> Value {
    let names = if windows_names {
        ["python3.exe", "python.exe"]
    } else {
        ["python3", "python"]
    };
    serde_json::to_value(DoctorDocument {
        kind: "pyo3_bindgen.doctor",
        status: if status == "completed" { "ok" } else { "error" },
        build: build(),
        linked_runtime: LinkedRuntime {
            version: Some("3.12.0".into()),
            build: Some("build".into()),
            compiler: Some("GCC".into()),
            platform: Some("linux".into()),
            initialized: Some(true),
        },
        environment: ["PYO3_PYTHON", "PYTHONHOME", "PYTHONPATH", "VIRTUAL_ENV"]
            .into_iter()
            .map(|name| (name, Some(encoded())))
            .collect(),
        path_python: names
            .into_iter()
            .enumerate()
            .map(|(index, name)| PathCandidate {
                name,
                path: (index == 0).then(encoded),
            })
            .collect(),
        inspection: inspection(status),
        diagnostics: diagnostics(),
    })
    .unwrap()
}

#[test]
fn doctor_wire_parity() {
    let documents = [
        document("completed", false),
        document("failed", true),
        document("not_requested", false),
    ];
    schema_support::check(
        include_str!("../../../../../schemas/doctor.json"),
        &documents,
        "/$defs/build",
        &[],
    );
}
