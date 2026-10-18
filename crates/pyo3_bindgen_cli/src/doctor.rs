//! Process environment diagnosis, separate from generation and publication.

mod probe;

use crate::ExitClass;
use clap::{Parser, ValueEnum, error::ErrorKind};
use pyo3_bindgen::environment::{BuildInfo, build_info};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    ffi::{OsStr, OsString},
    fmt,
    io::Write,
    path::{Path, PathBuf},
};

#[derive(Debug, Parser)]
#[command(
    name = "pyo3_bindgen doctor",
    version,
    about = "Inspect build and linked Python facts; optionally start trusted Python for inspection"
)]
struct DoctorArgs {
    /// Write a JSON diagnostic document.
    #[arg(long)]
    json: bool,
    /// Require an effective generator feature; repeat for multiple requirements
    #[arg(long = "require-feature", value_enum)]
    required_features: Vec<RequiredFeature>,
    /// Start trusted Python in a separate probe and inspect its resolved runtime paths
    #[arg(long)]
    initialize: bool,
    /// Import a trusted module in the probe; implies initialization (repeat up to 32 times)
    #[arg(long = "module-name", value_parser = module_name)]
    modules: Vec<String>,
    /// Optional probe deadline in seconds (1–300)
    #[arg(long, default_value_t = 30, value_parser = clap::value_parser!(u64).range(1..=300))]
    timeout_seconds: u64,
    // Private same-executable transport, intentionally absent from public help.
    #[arg(long = "__probe-v1", hide = true)]
    probe: bool,
}

fn module_name(value: &str) -> Result<String, String> {
    if value.is_empty() || value.len() > 4096 {
        return Err("a module name must contain 1–4096 UTF-8 bytes".to_owned());
    }
    Ok(value.to_owned())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
enum RequiredFeature {
    Numpy,
    NumComplex,
}

impl RequiredFeature {
    const fn name(self) -> &'static str {
        match self {
            Self::Numpy => "numpy",
            Self::NumComplex => "num-complex",
        }
    }
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct EncodedString {
    value: String,
    lossy: bool,
}

impl From<&OsStr> for EncodedString {
    fn from(value: &OsStr) -> Self {
        Self {
            value: value.to_string_lossy().into_owned(),
            lossy: value.to_str().is_none(),
        }
    }
}

impl From<&[u8]> for EncodedString {
    fn from(value: &[u8]) -> Self {
        Self {
            value: String::from_utf8_lossy(value).into_owned(),
            lossy: std::str::from_utf8(value).is_err(),
        }
    }
}

impl fmt::Display for EncodedString {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "{:?}{}",
            self.value,
            if self.lossy { " (lossy)" } else { "" }
        )
    }
}

#[derive(Debug, Serialize)]
struct Diagnostic {
    severity: &'static str,
    code: &'static str,
    message: String,
    guidance: &'static str,
}

#[derive(Debug, Serialize)]
struct LinkedRuntime {
    version: Option<String>,
    build: Option<String>,
    compiler: Option<String>,
    platform: Option<String>,
    initialized: Option<bool>,
}

fn linked_runtime() -> LinkedRuntime {
    if let Some(metadata) = pyo3_bindgen::environment::linked_python_metadata() {
        LinkedRuntime {
            version: metadata.version,
            build: metadata.build,
            compiler: metadata.compiler,
            platform: metadata.platform,
            initialized: Some(metadata.initialized),
        }
    } else {
        LinkedRuntime {
            version: None,
            build: None,
            compiler: None,
            platform: None,
            initialized: None,
        }
    }
}

#[derive(Debug, Serialize)]
struct BuildDocument {
    generator_version: &'static str,
    pyo3_version: Option<&'static str>,
    rustc_version: Option<&'static str>,
    host: &'static str,
    target: &'static str,
    effective_features: Vec<&'static str>,
    python: PythonBuildDocument,
}

#[derive(Debug, Serialize)]
struct PythonBuildDocument {
    implementation: &'static str,
    version: String,
    executable: Option<&'static str>,
    target_implementation: &'static str,
    target_version: String,
    target_abi: &'static str,
    abi_kind: &'static str,
    limited_api: bool,
    free_threaded: bool,
    shared: bool,
    library: Option<&'static str>,
    library_directory: Option<&'static str>,
    pointer_width: Option<u32>,
    initialization_supported: bool,
}

impl From<&BuildInfo> for BuildDocument {
    fn from(info: &BuildInfo) -> Self {
        let python = info.python();
        Self {
            generator_version: info.generator_version(),
            pyo3_version: info.pyo3_version(),
            rustc_version: info.rustc_version(),
            host: info.host(),
            target: info.target(),
            effective_features: info.effective_features(),
            python: PythonBuildDocument {
                implementation: python.implementation(),
                version: version_text(python.version()),
                executable: python.executable(),
                target_implementation: python.target_implementation(),
                target_version: version_text(python.target_version()),
                target_abi: python.target_abi(),
                abi_kind: python.abi_kind(),
                limited_api: python.limited_api(),
                free_threaded: python.free_threaded(),
                shared: python.shared(),
                library: python.library(),
                library_directory: python.library_directory(),
                pointer_width: python.pointer_width(),
                initialization_supported: python.initialization_supported(),
            },
        }
    }
}

fn version_text(version: (u8, u8)) -> String {
    format!("{}.{}", version.0, version.1)
}

#[derive(Debug, Serialize)]
struct PathCandidate {
    name: &'static str,
    path: Option<EncodedString>,
}

fn path_candidate(name: &'static str) -> PathCandidate {
    let path = std::env::var_os("PATH").and_then(|value| {
        std::env::split_paths(&value).find_map(|directory| {
            let path = directory.join(name);
            let metadata = path.metadata().ok()?;
            if !metadata.is_file() {
                return None;
            }
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                if metadata.permissions().mode() & 0o111 == 0 {
                    return None;
                }
            }
            let absolute = if path.is_absolute() {
                path
            } else {
                std::env::current_dir().ok()?.join(path)
            };
            Some(EncodedString::from(absolute.as_os_str()))
        })
    });
    PathCandidate { name, path }
}

#[derive(Debug, Serialize)]
struct Inspection {
    status: &'static str,
    runtime: Option<probe::Runtime>,
    modules: Vec<probe::Module>,
    stdout: Option<EncodedString>,
    stderr: Option<EncodedString>,
    exit_code: Option<i32>,
}

impl Inspection {
    fn not_requested() -> Self {
        Self {
            status: "not_requested",
            runtime: None,
            modules: Vec::new(),
            stdout: None,
            stderr: None,
            exit_code: None,
        }
    }
}

#[derive(Debug, Serialize)]
struct DoctorDocument {
    kind: &'static str,
    status: &'static str,
    build: BuildDocument,
    linked_runtime: LinkedRuntime,
    environment: BTreeMap<&'static str, Option<EncodedString>>,
    path_python: Vec<PathCandidate>,
    inspection: Inspection,
    diagnostics: Vec<Diagnostic>,
}

fn inspect(args: &DoctorArgs) -> DoctorDocument {
    let info = build_info();
    let linked = linked_runtime();
    let environment = ["PYO3_PYTHON", "PYTHONHOME", "PYTHONPATH", "VIRTUAL_ENV"]
        .into_iter()
        .map(|name| {
            (
                name,
                std::env::var_os(name).map(|value| EncodedString::from(value.as_os_str())),
            )
        })
        .collect();
    #[cfg(windows)]
    let names = ["python3.exe", "python.exe"];
    #[cfg(not(windows))]
    let names = ["python3", "python"];
    let mut document = DoctorDocument {
        kind: "pyo3_bindgen.doctor",
        status: "ok",
        build: (&info).into(),
        linked_runtime: linked,
        environment,
        path_python: names.into_iter().map(path_candidate).collect(),
        inspection: Inspection::not_requested(),
        diagnostics: Vec::new(),
    };
    if document
        .path_python
        .iter()
        .all(|candidate| candidate.path.is_none())
    {
        document.diagnostics.push(Diagnostic { severity: "warning", code: "path_python_missing",
            message: "No Python executable candidate was found in the configured PATH.".to_owned(),
            guidance: "PATH discovery is separate from the linked Python library; configure PATH only for tools that need an executable." });
    }
    if let Some(executable) = info.python().executable() {
        if !Path::new(executable).is_file() {
            document.diagnostics.push(Diagnostic { severity: "warning", code: "build_python_missing",
                message: format!("The historical build interpreter path is unavailable: {executable:?}."),
                guidance: "A relocated binary need not retain its build interpreter path; inspect the linked runtime separately." });
        }
    }
    if let Some(requested) = std::env::var_os("PYO3_PYTHON") {
        let same = info.python().executable().is_some_and(|built| {
            let requested = PathBuf::from(&requested);
            requested == Path::new(built)
                || requested
                    .canonicalize()
                    .ok()
                    .zip(Path::new(built).canonicalize().ok())
                    .is_some_and(|(left, right)| left == right)
        });
        if !same {
            document.diagnostics.push(Diagnostic { severity: "warning", code: "python_selection_ignored",
                message: "Runtime PYO3_PYTHON differs from the recorded build interpreter selection.".to_owned(),
                guidance: "PYO3_PYTHON selects Python when rebuilding; it cannot retarget this already-linked executable." });
        }
    }
    if document.linked_runtime.initialized.is_none() {
        document.diagnostics.push(Diagnostic {
            severity: "error", code: "runtime_metadata_unsupported",
            message: "Pre-initialization linked-runtime inspection is unavailable for this interpreter build.".to_owned(),
            guidance: "Use a CPython-linked build for runtime diagnosis; build facts and the external-IR generation boundary remain independent.",
        });
    } else if let Some(error) = version_diagnostic(
        document.linked_runtime.version.as_deref(),
        info.python().target_version(),
        info.python().limited_api(),
        info.python().target_abi(),
    ) {
        document.diagnostics.push(error);
    }
    for feature in &args.required_features {
        if !document.build.effective_features.contains(&feature.name()) {
            document.diagnostics.push(Diagnostic { severity: "error", code: "feature_missing",
                message: format!("Required generator feature {:?} is not enabled.", feature.name()),
                guidance: "Rebuild the generator with the requested Cargo feature and declare the matching dependencies in generated consumers." });
        }
    }
    if args.initialize || !args.modules.is_empty() {
        document.inspection = probe::inspect(args, &mut document.diagnostics);
    }
    if document
        .diagnostics
        .iter()
        .any(|item| item.severity == "error")
    {
        document.status = "error";
    }
    document
}

fn version_diagnostic(
    runtime: Option<&str>,
    expected: (u8, u8),
    limited_api: bool,
    abi: &str,
) -> Option<Diagnostic> {
    let version = runtime.and_then(|text| {
        let mut components = text.split('.');
        Some((
            components.next()?.parse::<u8>().ok()?,
            components.next()?.parse::<u8>().ok()?,
        ))
    });
    let Some(version) = version else {
        return Some(Diagnostic {
            severity: "error",
            code: "runtime_metadata_unavailable",
            message: "The linked Python library did not provide a recognizable version.".to_owned(),
            guidance: "Check the Python library loader configuration and rebuild against a supported shared interpreter.",
        });
    };
    let compatible = if limited_api {
        version.0 == expected.0 && version >= expected
    } else {
        version == expected
    };
    (!compatible).then(|| Diagnostic { severity: "error", code: "runtime_version_mismatch",
        message: format!("Linked Python {} does not satisfy the compiled {abi} ABI.", version_text(version)),
        guidance: "Use the library selected for this build, or rebuild against the intended interpreter; changing PYO3_PYTHON at runtime is insufficient." })
}

fn human(document: &DoctorDocument) -> String {
    use std::fmt::Write as _;
    let mut text = format!(
        "pyo3_bindgen doctor\nGenerator: {} (PyO3 {})\nBuild compiler: {}\nBuild target: {} (host {})\nBuild Python: {} {}\nLinked Python: {}\nEffective features: {}\n",
        document.build.generator_version,
        document.build.pyo3_version.unwrap_or("unknown"),
        document.build.rustc_version.unwrap_or("unknown"),
        document.build.target,
        document.build.host,
        document.build.python.implementation,
        document.build.python.version,
        document
            .linked_runtime
            .version
            .as_deref()
            .unwrap_or("unknown"),
        document.build.effective_features.join(", ")
    );
    writeln!(
        &mut text,
        "Build interpreter path: {:?}",
        document.build.python.executable
    )
    .expect("writing to a String cannot fail");
    writeln!(
        &mut text,
        "Target Python ABI: {}",
        document.build.python.target_abi
    )
    .expect("writing to a String cannot fail");
    writeln!(
        &mut text,
        "Linked Python already initialized: {}",
        document
            .linked_runtime
            .initialized
            .map_or("unknown", |initialized| if initialized {
                "true"
            } else {
                "false"
            })
    )
    .expect("writing to a String cannot fail");
    for (name, value) in &document.environment {
        writeln!(
            &mut text,
            "Environment {name}: {}",
            render_encoded(value.as_ref())
        )
        .expect("writing to a String cannot fail");
    }
    for candidate in &document.path_python {
        writeln!(
            &mut text,
            "PATH {}: {} (not executed)",
            candidate.name,
            render_encoded(candidate.path.as_ref())
        )
        .expect("writing to a String cannot fail");
    }
    writeln!(
        &mut text,
        "Python inspection: {}",
        document.inspection.status
    )
    .expect("writing to a String cannot fail");
    if let Some(runtime) = &document.inspection.runtime {
        writeln!(
            &mut text,
            "Initialized Python: {} {}",
            runtime.implementation, runtime.version
        )
        .expect("writing to a String cannot fail");
        for (name, value) in [
            ("executable", &runtime.executable),
            ("prefix", &runtime.prefix),
            ("base_prefix", &runtime.base_prefix),
        ] {
            writeln!(&mut text, "Runtime {name}: {}", render_encoded(Some(value)))
                .expect("writing to a String cannot fail");
        }
        for path in &runtime.sys_path {
            writeln!(
                &mut text,
                "Runtime sys.path: {}",
                render_encoded(Some(path))
            )
            .expect("writing to a String cannot fail");
        }
    }
    for module in &document.inspection.modules {
        writeln!(&mut text, "Module {:?}: {}", module.name, module.status)
            .expect("writing to a String cannot fail");
    }
    for (name, capture) in [
        ("stdout", &document.inspection.stdout),
        ("stderr", &document.inspection.stderr),
    ] {
        if let Some(capture) = capture.as_ref().filter(|capture| !capture.value.is_empty()) {
            writeln!(&mut text, "Probe {name}: {}", render_encoded(Some(capture)))
                .expect("writing to a String cannot fail");
        }
    }
    writeln!(&mut text, "Status: {}", document.status).expect("writing to a String cannot fail");
    text
}

fn render_encoded(value: Option<&EncodedString>) -> String {
    value.map_or_else(|| "unavailable".to_owned(), ToString::to_string)
}

/// Process-only doctor dispatch; generation argument types remain unchanged.
#[doc(hidden)]
pub fn run_doctor<I, T>(args: I) -> ExitClass
where
    I: IntoIterator<Item = T>,
    T: Into<OsString> + Clone,
{
    let args = match DoctorArgs::try_parse_from(args) {
        Ok(args) => args,
        Err(error) => {
            let display = matches!(
                error.kind(),
                ErrorKind::DisplayHelp | ErrorKind::DisplayVersion
            );
            if !display {
                eprintln!("ERROR[invalid_arguments]: doctor arguments were rejected");
            }
            let _ = error.print();
            return if display {
                ExitClass::Success
            } else {
                ExitClass::Usage
            };
        }
    };
    if args.modules.len() > 32 {
        eprintln!("ERROR[invalid_arguments]: doctor accepts at most 32 module names");
        return ExitClass::Usage;
    }
    if args.probe {
        return probe::run_child(&args.modules);
    }
    let span = tracing::info_span!(
        "pyo3_bindgen.cli.doctor",
        initialization_requested = args.initialize || !args.modules.is_empty(),
        requested_modules = args.modules.len()
    );
    let _entered = span.enter();
    let document = inspect(&args);
    let errors = document
        .diagnostics
        .iter()
        .filter(|item| item.severity == "error")
        .count();
    let warnings = document.diagnostics.len() - errors;
    let mut output = if args.json {
        // This document contains only supported scalar/sequence/struct values.
        match serde_json::to_string_pretty(&document) {
            Ok(value) => value,
            Err(error) => {
                eprintln!("ERROR[doctor_serialization_failed]: {error}");
                completed(ExitClass::Failure, warnings, errors + 1);
                return ExitClass::Failure;
            }
        }
    } else {
        human(&document)
    };
    if !output.ends_with('\n') {
        output.push('\n');
    }
    for diagnostic in &document.diagnostics {
        eprintln!(
            "{}[{}]: {} {}",
            diagnostic.severity.to_ascii_uppercase(),
            diagnostic.code,
            diagnostic.message,
            diagnostic.guidance
        );
    }
    let mut stdout = std::io::stdout().lock();
    if let Err(error) = stdout
        .write_all(output.as_bytes())
        .and_then(|()| stdout.flush())
    {
        eprintln!("ERROR[doctor_output_failed]: {error}");
        completed(ExitClass::PartialPublication, warnings, errors + 1);
        return ExitClass::PartialPublication;
    }
    let class = if errors == 0 {
        ExitClass::Success
    } else {
        ExitClass::Failure
    };
    completed(class, warnings, errors);
    class
}

fn completed(class: ExitClass, warnings: usize, errors: usize) {
    tracing::info!(
        exit_class = class.code(),
        warnings,
        errors,
        "doctor completed"
    );
}

#[cfg(test)]
mod tests {
    use super::version_diagnostic;

    #[test]
    fn version_diagnosis_distinguishes_exact_abi_minimum_and_unknown_metadata() {
        for version in [None, Some("unknown"), Some("3.x.1")] {
            assert_eq!(
                version_diagnostic(version, (3, 10), false, "exact")
                    .unwrap()
                    .code,
                "runtime_metadata_unavailable"
            );
        }
        assert!(
            version_diagnostic(Some("3.10.12 (build details)"), (3, 10), false, "exact").is_none()
        );
        assert!(
            version_diagnostic(Some("3.14.0 free-threading build"), (3, 14), false, "exact")
                .is_none()
        );
        assert_eq!(
            version_diagnostic(Some("3.11.0"), (3, 10), false, "exact")
                .unwrap()
                .code,
            "runtime_version_mismatch"
        );
        for version in ["3.10.0", "3.14.0"] {
            assert!(version_diagnostic(Some(version), (3, 10), true, "abi3").is_none());
        }
        for version in ["3.9.0", "4.0.0"] {
            assert_eq!(
                version_diagnostic(Some(version), (3, 10), true, "abi3")
                    .unwrap()
                    .code,
                "runtime_version_mismatch"
            );
        }
    }
}
