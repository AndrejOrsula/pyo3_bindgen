use pyo3::types::{PyAnyMethods, PyDict, PyDictMethods, PyModuleMethods};
use pyo3_bindgen_engine::{Codegen, Config, DiagnosticSeverity};
use std::{
    fs,
    path::PathBuf,
    sync::atomic::{AtomicU64, Ordering},
};

static OUTPUT_COUNTER: AtomicU64 = AtomicU64::new(0);
static PACKAGE_COUNTER: AtomicU64 = AtomicU64::new(0);

struct TempDependencyPackage {
    name: String,
    root: PathBuf,
}

impl TempDependencyPackage {
    fn new() -> Self {
        let id = PACKAGE_COUNTER.fetch_add(1, Ordering::Relaxed);
        let name = format!("pyo3_bindgen_duplicate_dependency_{id}");
        let root = std::env::temp_dir().join(format!("{name}_{}", std::process::id()));
        let package = root.join(&name);
        fs::create_dir_all(&package).unwrap();
        fs::write(package.join("__init__.py"), "").unwrap();
        fs::write(package.join("child.py"), "VALUE = 1\n").unwrap();

        pyo3::Python::initialize();
        pyo3::Python::attach(|py| -> pyo3::PyResult<()> {
            py.import("sys")?
                .getattr("path")?
                .call_method1("insert", (0, root.to_string_lossy().into_owned()))?;
            Ok(())
        })
        .unwrap();

        Self { name, root }
    }
}

impl Drop for TempDependencyPackage {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

struct HostileDependencyPackage {
    name: String,
    root: PathBuf,
}

impl HostileDependencyPackage {
    fn new() -> Self {
        let id = PACKAGE_COUNTER.fetch_add(1, Ordering::Relaxed);
        let name = format!("pyo3_bindgen_hostile_dependency_{id}");
        let root = std::env::temp_dir().join(format!("{name}_{}", std::process::id()));
        let package = root.join(&name);
        fs::create_dir_all(&package).unwrap();
        fs::write(
            package.join("__init__.py"),
            "import inspect as _inspect\n\n_inspect.signature = object()\n_inspect.pyo3_bindgen_hostile_global = object()\n",
        )
        .unwrap();

        pyo3::Python::initialize();
        pyo3::Python::attach(|py| -> pyo3::PyResult<()> {
            py.import("sys")?
                .getattr("path")?
                .call_method1("insert", (0, root.to_string_lossy().into_owned()))?;
            Ok(())
        })
        .unwrap();

        Self { name, root }
    }
}

impl Drop for HostileDependencyPackage {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

const TARGET_SOURCE: &str = r#"
class MissingRoot:
    __module__ = "pyo3_bindgen_missing_dependency_root"

class Truncated:
    __module__ = "json.decoder.not_a_module"

class FinalItem:
    __module__ = "json.decoder"
"#;

fn dependency_config(strict_completeness: bool) -> Config {
    Config::builder()
        .generate_dependencies(true)
        .strict_completeness(strict_completeness)
        .build()
}

fn generated(strict_completeness: bool) -> Result<Codegen, pyo3_bindgen_engine::PyBindgenError> {
    Codegen::new(dependency_config(strict_completeness))
        .module_from_str(TARGET_SOURCE, "pyo3_bindgen_dependency_target")
}

fn fresh_output_path() -> PathBuf {
    let id = OUTPUT_COUNTER.fetch_add(1, Ordering::Relaxed);
    std::env::temp_dir().join(format!(
        "pyo3_bindgen_dependency_strict_{}_{}.rs",
        std::process::id(),
        id
    ))
}

fn assert_same_dict_identities(
    actual: &pyo3::Bound<'_, PyDict>,
    baseline: &pyo3::Bound<'_, PyDict>,
) {
    assert_eq!(
        actual.len(),
        baseline.len(),
        "module dictionary key set changed"
    );
    for (key, expected) in baseline.iter() {
        let actual = actual
            .get_item(&key)
            .unwrap()
            .expect("baseline module dictionary key disappeared");
        assert!(
            actual.is(&expected),
            "module dictionary value identity changed for {key}"
        );
    }
}

#[test]
fn best_effort_dependency_discovery_reports_each_origin_and_summary() {
    let generated = generated(false)
        .unwrap()
        .generate_with_report()
        .expect("best-effort dependency discovery should succeed");

    let attempted = generated
        .report
        .diagnostics
        .iter()
        .filter(|diagnostic| {
            diagnostic.code == "discovery_dependency_attempted"
                && diagnostic.severity == DiagnosticSeverity::Info
        })
        .map(|diagnostic| diagnostic.path.as_deref().unwrap().to_owned())
        .collect::<Vec<_>>();
    assert_eq!(
        attempted,
        vec![
            "json.decoder.FinalItem",
            "json.decoder.not_a_module.Truncated",
            "pyo3_bindgen_missing_dependency_root.MissingRoot",
        ],
        "requested dependency origins must be sorted and unique"
    );

    let outcomes = generated
        .report
        .diagnostics
        .iter()
        .filter(|diagnostic| {
            matches!(
                diagnostic.code.as_str(),
                "discovery_dependency_emitted"
                    | "discovery_dependency_skipped"
                    | "discovery_dependency_failed"
                    | "discovery_dependency_truncated"
            )
        })
        .map(|diagnostic| {
            (
                diagnostic.path.as_deref().unwrap().to_owned(),
                diagnostic.code.as_str(),
                diagnostic.severity,
            )
        })
        .collect::<Vec<_>>();
    assert_eq!(
        outcomes,
        vec![
            (
                "json.decoder.FinalItem".to_owned(),
                "discovery_dependency_emitted",
                DiagnosticSeverity::Info,
            ),
            (
                "json.decoder.not_a_module.Truncated".to_owned(),
                "discovery_dependency_truncated",
                DiagnosticSeverity::Warning,
            ),
            (
                "pyo3_bindgen_missing_dependency_root.MissingRoot".to_owned(),
                "discovery_dependency_failed",
                DiagnosticSeverity::Warning,
            ),
        ],
        "each dependency origin needs one final outcome"
    );

    let dependency_summary = generated
        .report
        .diagnostics
        .iter()
        .find(|diagnostic| diagnostic.code == "discovery_dependency_summary")
        .expect("dependency summary must be present");
    assert_eq!(
        dependency_summary.message,
        "attempted=3;emitted=1;skipped=2;failed=1;truncated=1"
    );
}

#[test]
fn strict_completeness_fails_before_writing_output() {
    let output = fresh_output_path();
    let _ = fs::remove_file(&output);

    let error = generated(true)
        .unwrap()
        .build(&output)
        .expect_err("strict completeness must reject incomplete dependency discovery");

    match error {
        pyo3_bindgen_engine::PyBindgenError::CodegenError(detail) => assert!(
            detail.starts_with("strict completeness failed:"),
            "unexpected strict completeness error: {detail}"
        ),
        error => panic!("unexpected strict completeness error: {error}"),
    }
    assert!(
        !output.exists(),
        "strict completeness must fail before the public build writes output"
    );
}

#[test]
fn duplicate_origins_parse_their_containing_module_once() {
    let package = TempDependencyPackage::new();
    let source = format!(
        "class One:\n    pass\nOne.__module__ = {name:?}\n\nclass Two:\n    pass\nTwo.__module__ = {name:?}\n",
        name = package.name,
    );
    let generated = Codegen::new(dependency_config(false))
        .module_from_str(&source, "pyo3_bindgen_duplicate_dependency_target")
        .unwrap()
        .generate_with_report()
        .unwrap();

    let child = format!("{}.child", package.name);
    for code in [
        "discovery_submodule_attempted",
        "discovery_submodule_emitted",
    ] {
        assert_eq!(
            generated
                .report
                .diagnostics
                .iter()
                .filter(|diagnostic| {
                    diagnostic.code == code && diagnostic.path.as_deref() == Some(child.as_str())
                })
                .count(),
            1,
            "duplicate dependency origins must not duplicate {code} for {child}"
        );
    }
    assert_eq!(
        generated
            .report
            .diagnostics
            .iter()
            .filter(|diagnostic| diagnostic.code == "discovery_dependency_emitted")
            .count(),
        2,
        "each original dependency origin still needs its own final outcome"
    );
}

#[test]
fn dependency_discovery_restores_hostile_stdlib_mutations() {
    let package = HostileDependencyPackage::new();
    pyo3::Python::attach(Codegen::prime_live_runtime).unwrap();
    let (baseline_signature, baseline_inspect_dict) = pyo3::Python::attach(|py| {
        let inspect = py.import("inspect")?;
        Ok::<_, pyo3::PyErr>((
            inspect.getattr("signature")?.unbind(),
            inspect.dict().copy()?.unbind(),
        ))
    })
    .unwrap();

    let source = format!(
        "class Imported:\n    __module__ = {name:?}\n",
        name = package.name,
    );
    let generated = Codegen::new(dependency_config(false))
        .module_from_str(&source, "pyo3_bindgen_hostile_dependency_target")
        .unwrap()
        .generate_with_report()
        .expect("hostile dependency discovery should still generate");
    assert!(generated.report.diagnostics.iter().any(|diagnostic| {
        diagnostic.code == "discovery_dependency_emitted"
            && diagnostic.path.as_deref() == Some(format!("{}.Imported", package.name).as_str())
    }));

    pyo3::Python::attach(|py| {
        let inspect = py.import("inspect")?;
        let baseline_signature = baseline_signature.bind(py);
        let baseline_inspect_dict = baseline_inspect_dict.bind(py);
        assert!(
            inspect.getattr("signature")?.is(baseline_signature),
            "inspect.signature identity was not restored"
        );
        assert_same_dict_identities(&inspect.dict(), baseline_inspect_dict);
        Ok::<_, pyo3::PyErr>(())
    })
    .unwrap();
}
