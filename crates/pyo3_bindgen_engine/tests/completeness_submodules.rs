#![allow(clippy::unwrap_used)]
use pyo3::types::PyAnyMethods;
use pyo3_bindgen_engine::{Codegen, Config, DiagnosticSeverity};
use std::cell::Cell;
use std::io::ErrorKind;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::{env, fs, process};

static TEMP_PACKAGE_COUNTER: AtomicU64 = AtomicU64::new(0);

#[path = "../test_support/python_fixture.rs"]
mod python_fixture;

struct TempPackage {
    name: String,
    root: PathBuf,
    path_registered: Cell<bool>,
}

impl TempPackage {
    fn import_marker() -> Self {
        Self::with_files(
            "import_marker",
            &[
                ("__init__.py", ""),
                (
                    "test.py",
                    "with open(__file__[:-3] + '.marker', 'w', encoding='utf-8') as marker:\n    marker.write('imported')\n\nvalue = 42\n",
                ),
            ],
        )
    }

    fn import_marker_path(&self) -> PathBuf {
        self.root.join(&self.name).join("test.marker")
    }

    fn incomplete() -> Self {
        Self::with_files(
            "incomplete",
            &[
                ("__init__.py", ""),
                (
                    "good.py",
                    "def ready(value: int) -> int:\n    return value\n",
                ),
                (
                    "broken.py",
                    "raise RuntimeError('intentional discovery failure')\n",
                ),
                ("test.py", "def excluded():\n    return True\n"),
            ],
        )
    }

    fn broken_path_iteration() -> Self {
        Self::with_files(
            "broken_path_iteration",
            &[(
                "__init__.py",
                "class _BrokenPath:\n    def __iter__(self):\n        raise RuntimeError('intentional __path__ iteration failure')\n\n__path__ = _BrokenPath()\n\ndef direct(value: int) -> int:\n    return value\n",
            )],
        )
    }

    fn shadowed() -> Self {
        Self::with_files(
            "shadowed",
            &[
                (
                    "__init__.py",
                    "from .shadowed import Widget as shadowed\nfrom .failed_source import Widget as failed\n",
                ),
                (
                    "shadowed.py",
                    "class Widget:\n    pass\n\nclass Other:\n    pass\n",
                ),
                (
                    "failed.py",
                    "raise RuntimeError('intentional shadowed recovery failure')\n",
                ),
                ("failed_source.py", "class Widget:\n    pass\n"),
            ],
        )
    }

    fn with_files(label: &str, files: &[(&str, &str)]) -> Self {
        let fixture = loop {
            let id = TEMP_PACKAGE_COUNTER.fetch_add(1, Ordering::Relaxed);
            let name = format!("pyo3_bindgen_discovery_fixture_{label}_{id}");
            let root = env::temp_dir().join(format!("{name}_{}", process::id()));
            match fs::create_dir(&root) {
                Ok(()) => {
                    break Self {
                        name,
                        root,
                        path_registered: Cell::new(false),
                    };
                }
                Err(error) if error.kind() == ErrorKind::AlreadyExists => {}
                Err(error) => panic!("cannot allocate exclusive Python fixture: {error}"),
            }
        };
        let package = fixture.root.join(&fixture.name);
        fs::create_dir(&package).expect("create temporary Python package directory");
        for (file_name, contents) in files {
            fs::write(package.join(file_name), contents)
                .expect("write temporary Python package fixture");
        }

        fixture
    }

    fn add_to_sys_path(&self) {
        pyo3::Python::initialize();
        pyo3::Python::attach(|py| -> pyo3::PyResult<()> {
            let sys = py.import("sys")?;
            sys.getattr("path")?
                .call_method1("insert", (0, self.root.to_string_lossy().into_owned()))?;
            Ok(())
        })
        .expect("register temporary package search path");
        self.path_registered.set(true);
    }
}

impl Drop for TempPackage {
    fn drop(&mut self) {
        if self.path_registered.get() {
            let result = pyo3::Python::attach(|py| -> pyo3::PyResult<()> {
                let sys = py.import("sys")?;
                sys.getattr("path")?
                    .call_method1("remove", (self.root.to_string_lossy().into_owned(),))?;
                let modules = sys.getattr("modules")?;
                let prefix = format!("{}.", self.name);
                let module_keys = modules
                    .call_method0("copy")?
                    .call_method0("keys")?
                    .try_iter()?;
                for key in module_keys {
                    let key = key?;
                    if let Ok(name) = key.extract::<String>() {
                        if name == self.name || name.starts_with(&prefix) {
                            modules.del_item(key)?;
                        }
                    }
                }
                Ok(())
            });
            if let Err(error) = result {
                eprintln!(
                    "Python fixture import cleanup failed for {}: {error}",
                    self.name
                );
            }
        }
        if let Err(error) = fs::remove_dir_all(&self.root) {
            if error.kind() != ErrorKind::NotFound {
                eprintln!("Python fixture directory cleanup failed: {error}");
            }
        }
    }
}

#[test]
fn strict_discovery_precedes_precision_and_best_effort_keeps_completeness() {
    use pyo3_bindgen_engine::analysis::{
        AnalysisOutputOptions, PrecisionFailureKind, PrecisionPolicy,
    };
    let _fixture = python_fixture::isolate();
    let package = TempPackage::incomplete();
    package.add_to_sys_path();
    let policy = PrecisionPolicy::new(0)
        .with_symbols(["no_such_symbol"])
        .expect("construct precision policy for the intentionally missing symbol");
    let strict_generator = Codegen::new(Config {
        strict_completeness: true,
        ..Config::default()
    })
    .module_name(&package.name)
    .expect("construct strict-completeness generator for the fixture package");
    let strict = strict_generator
        .clone()
        .generate_artifact_with_precision(policy.clone())
        .unwrap_err();
    assert_eq!(
        strict.kind(),
        PrecisionFailureKind::Generation,
        "strict completeness must fail during generation before precision"
    );
    assert!(
        strict
            .generation_error()
            .expect("strict generation failure must retain its generation error")
            .to_string()
            .contains("strict completeness failed"),
        "strict generation error must take precedence over precision failure"
    );
    assert!(
        strict.analysis().is_none(),
        "strict generation failure must not publish analysis"
    );
    let strict_output = strict_generator
        .generate_artifact_with_analysis_output(
            AnalysisOutputOptions::default()
                .with_precision(policy.clone())
                .with_max_bytes(0),
        )
        .unwrap_err();
    assert!(
        strict_output
            .generation_error()
            .expect("strict analysis-output failure must retain its generation error")
            .to_string()
            .contains("strict completeness failed"),
        "analysis-output generation must preserve the strict completeness error"
    );
    assert!(
        strict_output.precision_failure().is_none(),
        "strict failure must precede precision failure"
    );
    assert!(
        strict_output.byte_limit_exceeded().is_none(),
        "strict failure must precede the byte limit"
    );
    for report in [strict.report(), strict_output.report()] {
        assert!(!report.complete, "strict failure report must be incomplete");
        assert_eq!(
            (report.outputs).len(),
            0,
            "strict failure must not publish outputs"
        );
        assert!(
            report
                .operation_id
                .as_deref()
                .expect("strict failure report must include its operation identity")
                .starts_with("op:"),
            "strict failure report must retain its operation identity"
        );
        for code in [
            "strict_completeness_failed",
            "discovery_submodule_summary",
            "discovery_submodule_failed",
            "discovery_submodule_emitted",
        ] {
            assert!(
                report
                    .diagnostics
                    .iter()
                    .any(|diagnostic| diagnostic.code == code),
                "strict failure must retain {code}"
            );
        }
    }
    let best_effort = Codegen::default()
        .module_name(&package.name)
        .expect("construct best-effort generator for the fixture package")
        .generate_artifact_with_precision(policy)
        .unwrap_err();
    assert_eq!(
        best_effort.kind(),
        PrecisionFailureKind::EmptySelection,
        "best-effort discovery must proceed to precision selection"
    );
    assert!(
        !best_effort.report().complete,
        "best-effort report must retain incomplete discovery"
    );
    assert!(
        best_effort.analysis().is_some(),
        "best-effort precision failure must retain analysis"
    );
}

#[test]
fn root_enumeration_failure_keeps_direct_members_and_respects_discovery_policy() {
    let _fixture = python_fixture::isolate();
    let package = TempPackage::broken_path_iteration();
    package.add_to_sys_path();
    let root_path = package.name.clone();

    let generated = Codegen::default()
        .module_name(&package.name)
        .expect("construct best-effort generator after package path failure")
        .generate_with_report()
        .expect("best-effort generation should retain direct package members");
    let generated_tokens = generated.tokens.to_string();
    assert!(
        generated_tokens.contains("fn direct"),
        "direct root members must survive path enumeration failure:\n{generated_tokens}"
    );
    assert!(
        !generated.report.complete,
        "path enumeration failure must mark discovery incomplete"
    );
    let failure = generated
        .report
        .diagnostics
        .iter()
        .find(|diagnostic| diagnostic.code == "discovery_submodule_failed")
        .expect("enumeration failure must be reported as incomplete discovery");
    assert_eq!(failure.path.as_deref(), Some(root_path.as_str()));
    assert!(
        failure
            .message
            .contains("intentional __path__ iteration failure"),
        "path enumeration diagnostic must retain the Python exception: {failure:?}"
    );

    let strict_failure = Codegen::new(Config::builder().strict_completeness(true).build())
        .module_name(&package.name)
        .expect("construct strict generator after package path failure")
        .generate_artifact_with_report()
        .expect_err("strict completeness must reject a failed package enumeration");
    assert!(
        strict_failure
            .to_string()
            .contains("strict completeness failed"),
        "strict discovery must surface the enumeration failure"
    );

    let no_traverse = Codegen::new(Config::builder().traverse_submodules(false).build())
        .module_name(&package.name)
        .expect("construct non-traversing generator after package path failure")
        .generate_with_report()
        .expect("disabled traversal must not enumerate the package path");
    let no_traverse_tokens = no_traverse.tokens.to_string();
    assert!(
        no_traverse_tokens.contains("fn direct"),
        "disabling traversal must retain direct root members:\n{no_traverse_tokens}"
    );
    assert!(
        no_traverse.report.complete,
        "disabled traversal must not mark discovery incomplete"
    );
    assert!(
        !no_traverse.report.diagnostics.iter().any(|diagnostic| {
            diagnostic.code == "discovery_submodule_failed"
                && diagnostic.path.as_deref() == Some(root_path.as_str())
        }),
        "disabled traversal must not report a root path enumeration failure"
    );
}

#[test]
fn discovered_good_and_broken_submodules_are_not_silent() {
    let _fixture = python_fixture::isolate();
    let package = TempPackage::incomplete();
    package.add_to_sys_path();

    let generated = Codegen::default()
        .module_name(&package.name)
        .expect("construct generator for good and broken child modules")
        .generate_with_report()
        .expect("generate report for good and broken child modules");

    let good_path = format!("{}.good", package.name);
    let broken_path = format!("{}.broken", package.name);
    let skipped_path = format!("{}.test", package.name);

    assert!(
        generated
            .report
            .modules
            .iter()
            .any(|module| module.name == good_path),
        "the importable discovered child must still be emitted"
    );
    assert!(
        !generated
            .report
            .modules
            .iter()
            .any(|module| module.name == broken_path),
        "a failed child must not appear as an emitted module"
    );

    let attempted_paths = generated
        .report
        .diagnostics
        .iter()
        .filter(|diagnostic| {
            diagnostic.code == "discovery_submodule_attempted"
                && diagnostic.severity == DiagnosticSeverity::Info
        })
        .map(|diagnostic| {
            diagnostic
                .path
                .as_deref()
                .expect("attempted submodule diagnostic must identify its path")
                .to_owned()
        })
        .collect::<Vec<_>>();
    assert_eq!(
        attempted_paths,
        vec![broken_path.clone(), good_path.clone(), skipped_path.clone()],
        "every sorted discovered origin needs an observable attempt"
    );

    let outcomes = generated
        .report
        .diagnostics
        .iter()
        .filter(|diagnostic| {
            matches!(
                diagnostic.code.as_str(),
                "discovery_submodule_emitted"
                    | "discovery_submodule_skipped"
                    | "discovery_submodule_failed"
                    | "discovery_submodule_truncated"
            )
        })
        .map(|diagnostic| {
            (
                diagnostic
                    .path
                    .as_deref()
                    .expect("submodule outcome diagnostic must identify its path")
                    .to_owned(),
                diagnostic.code.as_str(),
                diagnostic.severity,
            )
        })
        .collect::<Vec<_>>();
    assert_eq!(
        outcomes,
        vec![
            (
                broken_path.clone(),
                "discovery_submodule_failed",
                DiagnosticSeverity::Warning,
            ),
            (
                good_path,
                "discovery_submodule_emitted",
                DiagnosticSeverity::Info,
            ),
            (
                skipped_path,
                "discovery_submodule_skipped",
                DiagnosticSeverity::Warning,
            ),
        ],
        "each attempted origin needs exactly one final outcome: {outcomes:?}"
    );

    let broken_diagnostic = generated
        .report
        .diagnostics
        .iter()
        .find(|diagnostic| {
            diagnostic.code == "discovery_submodule_failed"
                && diagnostic.path.as_deref() == Some(broken_path.as_str())
        })
        .expect("broken submodule must have a failure diagnostic");
    assert!(
        broken_diagnostic
            .message
            .contains("intentional discovery failure"),
        "the failure must retain the import exception details: {broken_diagnostic:?}"
    );

    let summary = generated
        .report
        .diagnostics
        .iter()
        .find(|diagnostic| diagnostic.code == "discovery_submodule_summary")
        .expect("submodule discovery must publish deterministic totals");
    assert_eq!(
        summary.message,
        "attempted=3;emitted=1;skipped=2;failed=1;truncated=0"
    );
}

#[test]
fn excluded_discovered_submodule_code_is_not_imported() {
    let _fixture = python_fixture::isolate();
    let package = TempPackage::import_marker();
    let marker = package.import_marker_path();
    package.add_to_sys_path();
    assert!(
        !marker.exists(),
        "the fixture must not execute during setup"
    );

    let codegen = Codegen::default()
        .module_name(&package.name)
        .expect("the package should remain importable");
    assert!(
        !marker.exists(),
        "generator-initiated discovery must filter an excluded child before importing it"
    );

    let generated = codegen
        .generate_with_report()
        .expect("excluding the child should not fail generation");
    assert!(
        !marker.exists(),
        "later generation phases must not import the excluded child"
    );

    let child_path = format!("{}.test", package.name);
    let skipped = generated
        .report
        .diagnostics
        .iter()
        .find(|diagnostic| {
            diagnostic.code == "discovery_submodule_skipped"
                && diagnostic.path.as_deref() == Some(child_path.as_str())
        })
        .expect("the excluded child must have a path-qualified skip diagnostic");
    assert_eq!(skipped.severity, DiagnosticSeverity::Warning);
    assert!(
        !generated
            .report
            .modules
            .iter()
            .any(|module| module.name == child_path),
        "the excluded child must not appear in the generated module report"
    );
}

#[test]
fn explicitly_included_discovered_submodule_code_is_imported() {
    let _fixture = python_fixture::isolate();
    let package = TempPackage::import_marker();
    let marker = package.import_marker_path();
    package.add_to_sys_path();

    let codegen = Codegen::new(
        Config::builder()
            .blocklist_names(Vec::<String>::new())
            .build(),
    )
    .module_name(&package.name)
    .expect("the package should remain importable");
    assert!(
        marker.exists(),
        "explicitly removing the blocklist must allow generator-initiated import"
    );

    let generated = codegen
        .generate_with_report()
        .expect("the explicitly included child should generate");
    let child_path = format!("{}.test", package.name);
    assert!(
        generated
            .report
            .modules
            .iter()
            .any(|module| module.name == child_path),
        "explicitly included child must appear in the generated module report"
    );
    assert!(
        generated.report.diagnostics.iter().any(|diagnostic| {
            diagnostic.code == "discovery_submodule_emitted"
                && diagnostic.path.as_deref() == Some(child_path.as_str())
        }),
        "explicitly included child must have an emitted discovery outcome"
    );
    assert!(
        !generated.report.diagnostics.iter().any(|diagnostic| {
            diagnostic.code == "discovery_submodule_skipped"
                && diagnostic.path.as_deref() == Some(child_path.as_str())
        }),
        "explicitly included child must not have a skipped discovery outcome"
    );
}

#[test]
fn shadowed_submodule_recovery_reports_truncation_or_failure() {
    let _fixture = python_fixture::isolate();
    let package = TempPackage::shadowed();
    package.add_to_sys_path();

    let generated = Codegen::default()
        .module_name(&package.name)
        .expect("construct generator for shadowed submodule recovery")
        .generate_with_report()
        .expect("generate report for shadowed submodule recovery");

    let partial_path = format!("{}.shadowed", package.name);
    let failed_path = format!("{}.failed", package.name);
    let diagnostics = &generated.report.diagnostics;

    for path in [&partial_path, &failed_path] {
        assert_eq!(
            diagnostics
                .iter()
                .filter(|diagnostic| {
                    diagnostic.code == "discovery_submodule_attempted"
                        && diagnostic.path.as_deref() == Some(path.as_str())
                })
                .count(),
            1,
            "shadowed origin must have one attempt: {path}"
        );
    }
    assert!(
        diagnostics.iter().any(|diagnostic| {
            diagnostic.code == "submodule_shadowed_by_import"
                && diagnostic.path.as_deref() == Some(partial_path.as_str())
        }),
        "shadowed partial origin must report its import shadow"
    );
    assert!(
        diagnostics.iter().any(|diagnostic| {
            diagnostic.code == "submodule_shadowed_by_import"
                && diagnostic.path.as_deref() == Some(failed_path.as_str())
        }),
        "shadowed failed origin must report its import shadow"
    );

    let partial_outcomes = diagnostics
        .iter()
        .filter(|diagnostic| {
            diagnostic.path.as_deref() == Some(partial_path.as_str())
                && diagnostic.code.starts_with("discovery_submodule_")
                && diagnostic.code != "discovery_submodule_attempted"
        })
        .collect::<Vec<_>>();
    assert_eq!(
        partial_outcomes.len(),
        1,
        "partial shadowed origin {partial_path} must have one outcome: {partial_outcomes:?}"
    );
    assert_eq!(
        partial_outcomes[0].code, "discovery_submodule_truncated",
        "partial shadowed origin {partial_path} must report truncation: {partial_outcomes:?}"
    );
    assert_eq!(
        partial_outcomes[0].severity,
        DiagnosticSeverity::Warning,
        "partial shadowed origin {partial_path} truncation must be a warning"
    );

    let failed_outcomes = diagnostics
        .iter()
        .filter(|diagnostic| {
            diagnostic.path.as_deref() == Some(failed_path.as_str())
                && diagnostic.code.starts_with("discovery_submodule_")
                && diagnostic.code != "discovery_submodule_attempted"
        })
        .collect::<Vec<_>>();
    assert_eq!(
        failed_outcomes.len(),
        1,
        "failed shadowed origin {failed_path} must have one outcome: {failed_outcomes:?}"
    );
    assert_eq!(
        failed_outcomes[0].code, "discovery_submodule_failed",
        "failed shadowed origin {failed_path} must report failure: {failed_outcomes:?}"
    );
    assert_eq!(
        failed_outcomes[0].severity,
        DiagnosticSeverity::Warning,
        "failed shadowed origin {failed_path} failure must be a warning"
    );
    assert!(
        failed_outcomes[0]
            .message
            .contains("intentional shadowed recovery failure"),
        "failed shadowed origin must retain the import exception: {failed_outcomes:?}"
    );
}

#[test]
fn live_dynamic_module_member_is_discovered_without_a_child_file() {
    let _fixture = python_fixture::isolate();
    let package = TempPackage::with_files(
        "dynamic_module_member",
        &[(
            "__init__.py",
            r#"import sys as _sys
import types as _types

class _ChildModule(_types.ModuleType):
    pass

child = _ChildModule(__name__ + ".child")
exec("def read() -> int:\n    return 7\n", child.__dict__)
_sys.modules[child.__name__] = child
"#,
        )],
    );
    package.add_to_sys_path();
    let generated = Codegen::new(Config {
        generate_provenance: false,
        ..Config::default()
    })
    .module_name(&package.name)
    .expect("register the package with a dynamic module member")
    .generate_artifact_with_report()
    .expect("generate the dynamic child module");
    let rust = generated.artifact.contents();
    assert!(
        rust.contains("pub mod child"),
        "dynamic child missing:\n{rust}"
    );
    assert!(
        rust.contains("pub fn read"),
        "child callable missing:\n{rust}"
    );
    let child_path = format!("{}.child", package.name);
    assert!(
        generated.report.diagnostics.iter().any(|diagnostic| {
            diagnostic.code == "discovery_submodule_emitted"
                && diagnostic.path.as_deref() == Some(child_path.as_str())
        }),
        "dynamic child must be reported as emitted: {:?}",
        generated.report.diagnostics
    );
}
