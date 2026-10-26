use super::*;
use crate::Result;
use crate::syntax::capture::{self, Loss, LossReason, Position};

const FUNCTIONS: &str = include_str!("../../tests/fixtures/capture/functions.py");
const FUNCTIONS_IR: &str = include_str!("../../tests/fixtures/capture/functions.json");
const HIERARCHY: &str = include_str!("../../tests/fixtures/capture/hierarchy.py");
const SHADOW: &str = include_str!("../../tests/fixtures/capture/shadow.py");
const GRAPH_DEFINITIONS: &str = include_str!("../../tests/fixtures/capture/graph_definitions.py");
const GRAPH_EXPORTS: &str = include_str!("../../tests/fixtures/capture/graph_exports.py");

use crate::bounded_consumer;

fn config() -> Config {
    Config::builder()
        .generate_dependencies(false)
        .traverse_submodules(false)
        .generate_provenance(false)
        .build()
}

fn capture_codegen(cfg: Config) -> Codegen {
    let mut codegen = Codegen::new(cfg);
    codegen.annotation_facts.enable_capture();
    codegen
}

#[test]
fn capture_preparation_checks_structural_and_wall_limits() {
    for budget in [
        GenerationBudget {
            max_definitions: 0,
            ..GenerationBudget::default()
        },
        GenerationBudget {
            max_model_nodes: 0,
            ..GenerationBudget::default()
        },
        GenerationBudget {
            max_recursion_depth: 0,
            ..GenerationBudget::default()
        },
        GenerationBudget {
            max_wall_time: std::time::Duration::ZERO,
            ..GenerationBudget::default()
        },
    ] {
        let failure = capture_codegen(config())
            .with_budget(budget)
            .module_from_str(
                "def answer(value: int) -> int: return value",
                "capture_bounded",
            )
            .unwrap()
            .prepare_capture()
            .unwrap_err();
        assert!(
            matches!(failure, PyBindgenError::ResourceLimitExceeded(_)),
            "{failure}"
        );
    }
}

#[test]
fn capture_projection_bounds_losses_and_guarded_module_depth() {
    let cfg = config();
    let ir: crate::ModuleIr = serde_json::from_str(
        r#"{
        "name":"capture_loss_budget", "is_package":false,
        "type_vars":["capture_loss_budget.T", "capture_loss_budget.U"]
    }"#,
    )
    .unwrap();
    let module = Module::from_ir(&cfg, &ir).unwrap();
    let budget = BudgetTracker::new(GenerationBudget {
        max_model_nodes: 5,
        ..GenerationBudget::default()
    });
    let failure = capture::project_metered(
        &[module],
        &crate::annotation::AnnotationFacts::default(),
        &cfg,
        &[],
        &budget,
        false,
        false,
        &std::collections::BTreeMap::new(),
        &std::collections::BTreeMap::new(),
        false,
        false,
        false,
    )
    .unwrap_err();
    assert!(
        matches!(failure, PyBindgenError::ResourceLimitExceeded(error)
        if error.kind == crate::ResourceKind::ModelNodes && error.observed == 6)
    );

    let ir: crate::ModuleIr =
        serde_json::from_str(r#"{"name":"capture_depth", "is_package":false}"#).unwrap();
    let mut module = Module::from_ir(&cfg, &ir).unwrap();
    for _ in 0..257 {
        let mut parent = Module::from_ir(&cfg, &ir).unwrap();
        parent.submodules.push(module);
        module = parent;
    }
    let budget = BudgetTracker::new(GenerationBudget {
        max_recursion_depth: usize::MAX,
        ..GenerationBudget::default()
    });
    let failure = capture::project_metered(
        &[module],
        &crate::annotation::AnnotationFacts::default(),
        &cfg,
        &[],
        &budget,
        false,
        false,
        &std::collections::BTreeMap::new(),
        &std::collections::BTreeMap::new(),
        false,
        false,
        false,
    )
    .unwrap_err();
    assert!(
        failure
            .to_string()
            .contains("capture submodule nesting exceeds the supported depth (256)")
    );
}

#[test]
fn capture_hierarchy_iterator_failure_cannot_claim_complete_discovery() {
    let codegen = capture_codegen(config())
        .module_from_str(
            indoc::indoc! {"
        class _Broken(tuple):
            def __iter__(self):
                yield from tuple.__iter__(self)
                raise RuntimeError('private hierarchy failure text')
        class Meta(type):
            def __getattribute__(cls, name):
                value = super().__getattribute__(name)
                if name in ('__mro__', '__bases__'):
                    return _Broken(value)
                return value
        class Item(metaclass=Meta):
            __annotations__ = {}
        del Meta
    "},
            "capture_broken_hierarchy",
        )
        .unwrap();
    let projected = codegen.prepare_capture().unwrap();
    assert!(!projected.discovery.complete);
    assert!(
        projected
            .discovery
            .observations
            .iter()
            .any(|event| event.code == "capture_class_hierarchy_unavailable"
                && event.path.as_deref() == Some("capture_broken_hierarchy.Item")),
        "{:?}",
        projected.discovery
    );
}

#[test]
fn capture_public_metadata_is_selected_bounded_and_preserves_mutations() {
    Python::initialize();
    let _stdlib_restore = Python::attach(|py| {
        let permit = crate::io_utils::acquire_python_runtime(py).unwrap();
        crate::runtime_sentinels::prime(py).unwrap();
        let inspect = py.import("inspect").unwrap();
        let restore =
            crate::runtime_sentinels::TestAttributeRestore::new(py, &inspect, "signature").unwrap();
        (restore, permit)
    });
    let cfg = config();
    crate::live_operation::with_session(
        crate::live_operation::LivePolicy::from_config(&cfg),
        |_| {
            Python::attach(|py| {
                let metadata = py.import("importlib.metadata")?;
                let original = metadata.getattr("version")?;
                let inspect = py.import("inspect")?;
                let fixture = PyModule::from_code(
                    py,
                    pyo3::ffi::c_str!(
                        r#"
import inspect
reads = []
def version(name):
    reads.append(name)
    if name == 'capture-good': return '1.2.3+local'
    if name == 'capture-long': return '9' * 4097
    if name == 'capture-nonstring': return 42
    if name == 'capture-private':
        inspect.signature = object()
        raise RuntimeError('private package exception /secret/path')
    return '/private/package/path'
"#
                    ),
                    pyo3::ffi::c_str!("capture_distribution_metadata.py"),
                    pyo3::ffi::c_str!("capture_distribution_metadata"),
                )?;
                metadata.setattr("version", fixture.getattr("version")?)?;
                let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    let options = crate::capture::CaptureOptions::default()
                        .with_distributions([
                            "Capture_Good",
                            "capture-long",
                            "capture-nonstring",
                            "capture-private",
                            "capture-bad",
                            "capture-good",
                        ])
                        .unwrap();
                    let output = Codegen::new(cfg.clone())
                        .with_capture(options)
                        .unwrap()
                        .module_from_str("", "capture_metadata_source")
                        .unwrap()
                        .capture()
                        .unwrap();
                    assert_eq!(
                        fixture
                            .getattr("reads")
                            .unwrap()
                            .extract::<Vec<String>>()
                            .unwrap(),
                        [
                            "capture-bad",
                            "capture-good",
                            "capture-long",
                            "capture-nonstring",
                            "capture-private"
                        ]
                    );
                    for package in output.manifest().packages() {
                        assert_eq!(
                            package.version(),
                            (package.distribution() == "capture-good").then_some("1.2.3+local")
                        );
                    }
                    let text = std::str::from_utf8(output.artifact().bytes()).unwrap();
                    assert!(!text.contains("private package exception"));
                    assert!(!text.contains("/private/"));
                    assert!(!text.contains("/secret/"));
                    assert!(!inspect.getattr("signature").unwrap().is_callable());
                    assert_eq!(output.manifest().runtime().version(), {
                        let version = py.version_info();
                        (version.major, version.minor, version.patch)
                    });
                }));
                metadata.setattr("version", original)?;
                if let Err(panic) = result {
                    std::panic::resume_unwind(panic);
                }
                Ok(())
            })
        },
    )
    .unwrap();
}

#[test]
fn capture_acquisition_records_omitted_nested_members() {
    let cfg = config();
    let codegen = capture_codegen(cfg.clone())
        .module_from_str(
            indoc::indoc! {"
                class Outer:
                    def __init__(self): pass
                    class Inner:
                        def __init__(self): pass
            "},
            "capture_nested_omission",
        )
        .unwrap();
    assert!(
        codegen.modules[0]
            .diagnostics
            .iter()
            .any(|diagnostic| { diagnostic.code.as_str() == "class_subclass_skipped" })
    );
    let projected = capture::project(&codegen.modules, &codegen.annotation_facts, &cfg).unwrap();
    assert!(
        projected
            .losses
            .iter()
            .any(|loss| { loss.symbol == "capture_nested_omission.Outer.Inner" }),
        "{:?}",
        projected.losses
    );
}

#[test]
fn capture_preparation_finishes_only_the_selected_dependency_pass() {
    Python::initialize();
    let _stdlib_restore = Python::attach(|py| {
        let permit = crate::io_utils::acquire_python_runtime(py).unwrap();
        crate::runtime_sentinels::prime(py).unwrap();
        let inspect = py.import("inspect").unwrap();
        let restore =
            crate::runtime_sentinels::TestAttributeRestore::new(py, &inspect, "signature").unwrap();
        (restore, permit)
    });
    for (dependencies, missing, fail_dependency) in [
        (false, false, false),
        (true, false, false),
        (true, true, false),
        (true, false, true),
    ] {
        let cfg = Config {
            generate_dependencies: dependencies,
            ..config()
        };
        crate::live_operation::with_session(
            crate::live_operation::LivePolicy::from_config(&cfg),
            |_| {
                Python::attach(|py| {
                    let fixture = PyModule::from_code(
                        py,
                        &std::ffi::CString::new(include_str!(
                            "../../tests/fixtures/capture/preparation.py"
                        ))
                        .unwrap(),
                        pyo3::ffi::c_str!("capture_preparation.py"),
                        pyo3::ffi::c_str!("capture_preparation"),
                    )?;
                    let context = fixture
                        .getattr("modules")?
                        .call1((missing, fail_dependency))?;
                    let values = context.call_method0("__enter__")?;
                    let module = values
                        .get_item(0)?
                        .cast_into::<PyModule>()
                        .map_err(PyErr::from)?;
                    let dependency = values.get_item(1)?;
                    let signature = values.get_item(2)?;
                    let inspect = py.import("inspect")?;
                    let result =
                        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                            let codegen = capture_codegen(cfg.clone()).module(&module).unwrap();
                            assert_eq!(
                                module
                                    .getattr("_reads")
                                    .unwrap()
                                    .extract::<usize>()
                                    .unwrap(),
                                1
                            );
                            assert_eq!(
                                dependency
                                    .getattr("_reads")
                                    .unwrap()
                                    .extract::<usize>()
                                    .unwrap(),
                                0
                            );
                            let projected = codegen.prepare_capture().unwrap();
                            assert_eq!(
                                module
                                    .getattr("_reads")
                                    .unwrap()
                                    .extract::<usize>()
                                    .unwrap(),
                                1
                            );
                            assert_eq!(
                                dependency
                                    .getattr("_reads")
                                    .unwrap()
                                    .extract::<usize>()
                                    .unwrap(),
                                usize::from(dependencies)
                            );
                            let event = |code: &str, path: &str| {
                                projected.discovery.observations.iter().any(|observation| {
                                    observation.code == code
                                        && observation.path.as_deref() == Some(path)
                                })
                            };
                            if dependencies {
                                assert!(event(
                                    "discovery_dependency_attempted",
                                    "capture_preparation_dep.Item"
                                ));
                                assert!(event(
                                    if fail_dependency {
                                        "discovery_dependency_failed"
                                    } else {
                                        "discovery_dependency_emitted"
                                    },
                                    "capture_preparation_dep.Item",
                                ));
                            } else {
                                assert_eq!((projected.discovery.observations).len(), 0);
                                assert!(projected.discovery.complete);
                            }
                            if missing {
                                assert!(event(
                                    "discovery_dependency_failed",
                                    "capture_preparation_absent.Missing"
                                ));
                            }
                            if missing || fail_dependency {
                                assert!(!projected.discovery.complete);
                            }
                            assert_eq!(
                                projected.schema.modules.len(),
                                if dependencies && !fail_dependency {
                                    2
                                } else {
                                    1
                                }
                            );
                            assert_eq!(
                                projected.schema.modules[0].imports.len(),
                                usize::from(dependencies && !fail_dependency)
                            );
                            if !dependencies || fail_dependency {
                                assert!(
                                    projected.losses.iter().any(|loss| loss.symbol
                                        == "capture_preparation_root.Alias"
                                        && loss.reason == LossReason::MissingImport)
                                );
                            }
                            if fail_dependency {
                                // A dependency that failed after inspecting its class must
                                // not publish any of that class's observation facts.
                                assert!(!projected.losses.iter().any(|loss| {
                                    loss.symbol.starts_with("capture_preparation_dep.")
                                }));
                            }
                            let portable = format!("{projected:?}");
                            assert!(!portable.contains("private-diagnostic-value"));
                            assert!(!portable.contains("/private/checkout"));
                            let _serialized = serde_json::to_vec(&projected.schema).unwrap();
                            Codegen::new(config())
                                .modules_from_ir(projected.schema)
                                .unwrap()
                                .generate_artifact_with_report()
                                .unwrap();
                            assert_eq!(
                                module
                                    .getattr("_reads")
                                    .unwrap()
                                    .extract::<usize>()
                                    .unwrap(),
                                1
                            );
                            assert_eq!(
                                dependency
                                    .getattr("_reads")
                                    .unwrap()
                                    .extract::<usize>()
                                    .unwrap(),
                                usize::from(dependencies)
                            );
                            // Raw readback under the outer permit: no helper can restore
                            // sentinels and hide the target's mutation before this assertion.
                            assert_eq!(
                                inspect.getattr("signature").unwrap().is(&signature),
                                !fail_dependency,
                            );
                        }));
                    context.call_method1("__exit__", (py.None(), py.None(), py.None()))?;
                    if let Err(panic) = result {
                        std::panic::resume_unwind(panic);
                    }
                    Ok(())
                })
            },
        )
        .unwrap();
    }
}

#[test]
fn capture_preparation_rejects_nonlive_input_and_missing_opt_in() {
    for codegen in [
        Codegen::default(),
        capture_codegen(config())
            .modules_from_ir(SchemaIr {
                modules: Vec::new(),
            })
            .unwrap(),
    ] {
        assert!(
            codegen
                .prepare_capture()
                .unwrap_err()
                .to_string()
                .contains("requires live source input")
        );
    }
    let ordinary = Codegen::new(config())
        .module_from_str("def value() -> int: return 3\n", "capture_not_enabled")
        .unwrap();
    assert!(
        ordinary
            .prepare_capture()
            .unwrap_err()
            .to_string()
            .contains("before registration")
    );
}

#[test]
fn live_option_timing_compares_against_registration_snapshot() {
    let options = GenerationOptions::new()
        .with_nested_classes(true)
        .with_explicit_none(true)
        .with_literal_unions(true);
    let source = "from typing import Literal, Optional\nclass Outer:\n    class Inner:\n        pass\ndef pick(value: Optional[Literal['a', 'b']] = None) -> None:\n    pass\n";
    let control = Codegen::new(config())
        .with_generation_options(options.clone())
        .module_from_str(source, "generation_nested_options")
        .unwrap();
    let control_bytes = control
        .generate_artifact_with_report()
        .unwrap()
        .artifact
        .contents()
        .to_owned();
    let reapplied_bytes = Codegen::new(config())
        .with_generation_options(options.clone())
        .module_from_str(source, "generation_nested_options")
        .unwrap()
        .with_generation_options(options)
        .generate_artifact_with_report()
        .unwrap()
        .artifact
        .contents()
        .to_owned();
    assert_eq!(reapplied_bytes, control_bytes);

    let mut codegen = capture_codegen(config())
        .module_from_str("def value(): return 1\n", "capture_late_options")
        .unwrap();
    codegen = codegen.with_generation_options(GenerationOptions::new().with_nested_classes(true));
    assert!(
        codegen
            .validate_generation_option_timing()
            .expect_err("new nested-class observations require reacquisition")
            .to_string()
            .contains("nested classes must be enabled before source registration")
    );
}

#[test]
fn capture_rejects_semantic_selection_before_capture_acquisition() {
    let codegen = Codegen::new(config())
        .with_capture(crate::capture::CaptureOptions::default())
        .unwrap()
        .with_selection(crate::selection::SelectionOptions::new(["value"]))
        .unwrap()
        .module_from_str("def value(): return 1\n", "capture_selected")
        .unwrap();
    let failure = codegen
        .capture()
        .expect_err("capture cannot encode configured semantic selection");
    assert_eq!(failure.kind(), crate::capture::CaptureFailureKind::Engine);
    assert_eq!(failure.code(), "capture_failed");
    assert!(matches!(
        failure.error(),
        Some(PyBindgenError::CodegenError(message))
            if message == "capture does not support configured semantic selection"
    ));
}

#[test]
fn capture_discovery_diagnostics_are_stable_counted_and_private() {
    use crate::report::DomainDiagnostic;
    let cfg = config();
    let mut codegen = capture_codegen(cfg.clone())
        .module_from_str("def value() -> int: return 3\n", "capture_diagnostics")
        .unwrap();
    let omitted = DomainDiagnostic::warning(
        "class_subclass_skipped",
        "capture_diagnostics.Absent",
        "private-message-one",
    );
    let mut same = omitted.clone();
    same.message = "private-message-two".into();
    codegen.modules[0].diagnostics.extend([
        omitted,
        same,
        DomainDiagnostic::info(
            "private-unknown-code",
            "capture_diagnostics",
            "private-message-three",
        ),
        DomainDiagnostic::warning(
            "discovery_submodule_failed",
            "capture_diagnostics.child",
            "private-message-four",
        ),
    ]);
    let first = capture::project(&codegen.modules, &codegen.annotation_facts, &cfg).unwrap();
    assert!(!first.discovery.complete);
    let omission = first
        .discovery
        .observations
        .iter()
        .find(|event| event.code == "class_subclass_skipped")
        .unwrap();
    assert_eq!(omission.occurrences, 2);
    assert!(
        first
            .discovery
            .observations
            .iter()
            .any(|event| event.code == "unknown_acquisition_diagnostic")
    );
    assert!(first.losses.contains(&Loss {
        symbol: "capture_diagnostics.Absent".into(),
        position: Position::Diagnostic("class_subclass_skipped".into()),
        reason: LossReason::AcquisitionDiagnostic,
    }));
    assert!(
        !first
            .losses
            .iter()
            .any(|loss| loss.symbol == "capture_diagnostics.child")
    );
    assert!(!format!("{first:?}").contains("private-"));
    codegen.modules[0].diagnostics.reverse();
    let repeated = capture::project(&codegen.modules, &codegen.annotation_facts, &cfg).unwrap();
    assert_eq!(first.schema, repeated.schema);
    assert_eq!(first.losses, repeated.losses);
    assert_eq!(first.discovery, repeated.discovery);
}

#[test]
fn capture_discovery_retains_unreadable_class_declarations() {
    let cfg = config();
    let codegen = capture_codegen(cfg.clone())
        .module_from_str(
            "class Unreadable:\n    __annotations__ = 42\n    def __init__(self): pass\n",
            "capture_declarations",
        )
        .unwrap();
    let projected = capture::project(&codegen.modules, &codegen.annotation_facts, &cfg).unwrap();
    assert!(!projected.discovery.complete);
    assert!(projected.discovery.observations.iter().any(|event| {
        event.code.starts_with("capture_class_")
            && event.path.as_deref() == Some("capture_declarations.Unreadable")
            && event.owner.as_deref() == Some("capture_declarations.Unreadable")
    }));
    assert_eq!(projected.schema.modules[0].classes.len(), 1);
}

#[test]
fn capture_graph_removes_missing_imports_and_prelude_exports() {
    // Keep cross-package __all__ entries during acquisition. This private
    // projection intentionally runs before automatic dependency discovery.
    let cfg = Config {
        generate_dependencies: true,
        ..config()
    };
    let codegen = Codegen::new(cfg.clone())
        .with_analysis()
        .unwrap()
        .module_from_str(GRAPH_DEFINITIONS, "capture_graph_definitions")
        .unwrap()
        .module_from_str(GRAPH_EXPORTS, "capture_graph_exports")
        .unwrap();
    let projected = capture::project(&codegen.modules, &codegen.annotation_facts, &cfg).unwrap();
    let definitions = &projected.schema.modules[0];
    let exports = &projected.schema.modules[1];
    assert_eq!((definitions.enums).len(), 0);
    assert_eq!(definitions.prelude, ["Item"]);
    assert_eq!(exports.prelude, ["Renamed", "echo"]);
    assert_eq!(
        exports.imports,
        [crate::schema::ImportIr {
            origin: "capture_graph_definitions.Item".into(),
            target: "capture_graph_exports.Renamed".into(),
        }]
    );
    for (symbol, position, reason) in [
        (
            "capture_graph_definitions.Flags",
            Position::Definition,
            LossReason::FlagEnum,
        ),
        (
            "capture_graph_exports.Bits",
            Position::Import("capture_graph_definitions.Flags".into()),
            LossReason::MissingImport,
        ),
        (
            "capture_graph_exports.External",
            Position::Import("datetime.date".into()),
            LossReason::MissingImport,
        ),
    ] {
        assert!(projected.losses.contains(&Loss {
            symbol: symbol.into(),
            position,
            reason,
        }));
    }
    for symbol in [
        "capture_graph_definitions.Flags",
        "capture_graph_exports.Bits",
        "capture_graph_exports.External",
    ] {
        assert!(projected.losses.contains(&Loss {
            symbol: symbol.into(),
            position: Position::Prelude,
            reason: LossReason::MissingPrelude,
        }));
    }
    let repeat = capture::project(&codegen.modules, &codegen.annotation_facts, &cfg).unwrap();
    assert_eq!(projected.schema, repeat.schema);
    assert_eq!(projected.losses, repeat.losses);
    let replay = Codegen::new(cfg)
        .with_generation_options(GenerationOptions::new().with_call_builders(true))
        .modules_from_ir(projected.schema)
        .unwrap()
        .generate_artifact_with_report()
        .unwrap();
    let mut consumer = bounded_consumer::OwnedTempDir::allocate("capture_graph").unwrap();
    let src = consumer.path().join("src");
    std::fs::create_dir(&src).unwrap();
    for (name, contents) in [
        ("replay.rs", replay.artifact.contents()),
        ("definitions.py", GRAPH_DEFINITIONS),
        ("exports.py", GRAPH_EXPORTS),
        (
            "main.rs",
            include_str!("../../tests/fixtures/capture/graph_consumer.rs"),
        ),
    ] {
        std::fs::write(src.join(name), contents).unwrap();
    }
    run_capture_consumer(&mut consumer, "capture-graph-consumer-ok");
}

#[test]
fn capture_graph_validates_retained_definitions_when_emission_is_disabled() {
    let cfg = Config {
        generate_classes: false,
        generate_functions: false,
        generate_properties: false,
        generate_imports: false,
        generate_type_vars: false,
        generate_preludes: false,
        ..config()
    };
    let codegen = Codegen::new(cfg.clone())
        .with_analysis()
        .unwrap()
        .module_from_str(
            "class Item:\n    def __init__(self): pass\n",
            "PyObjectBase",
        )
        .unwrap();
    assert_ne!((codegen.modules[0].classes).len(), 0);
    let error = capture::project(&codegen.modules, &codegen.annotation_facts, &cfg).unwrap_err();
    assert!(error.to_string().contains("PyObjectBase"), "{error}");
}

#[test]
fn capture_graph_keeps_alias_chains_and_synthetic_parents() {
    // Independently authored retained graph exercises alias resolution without
    // Python flattening imported objects back to their original __module__.
    let schema: SchemaIr = serde_json::from_value(serde_json::json!({
        "modules": [
            {"name": "capture_parent.inner", "is_package": false, "classes": [{"name": "capture_parent.inner.Item"}]},
            {
                "name": "capture_links",
                "is_package": false,
                "imports": [
                    {"origin": "capture_parent", "target": "capture_links.Package"},
                    {"origin": "capture_links.Package.inner.Item", "target": "capture_links.Alias"},
                    {"origin": "capture_links.Alias", "target": "capture_links.Again"},
                    {"origin": "absent.Item", "target": "capture_links.Missing"},
                    {"origin": "capture_links.Missing", "target": "capture_links.StillMissing"},
                    {"origin": "capture_links.Identity", "target": "capture_links.Identity"},
                    {"origin": "typing.Any", "target": "capture_links.Dynamic"}
                ],
                "prelude": ["Package", "Alias", "Again", "Missing", "StillMissing", "Identity", "Dynamic"],
                "functions": [{"name": "capture_links.echo", "kind": "Function", "params": [{"name": "value", "kind": "PositionalOrKeyword", "annotation": "Dynamic"}], "return_type": "Dynamic"}]
            }
        ]
    }))
    .unwrap();
    // Let the live-model projector receive missing prelude entries; the ordinary
    // IR reader correctly rejects them when its prelude output is enabled.
    let cfg = Config {
        generate_preludes: false,
        ..Config::default()
    };
    let mut facts = crate::annotation::AnnotationFacts::default();
    let shared = crate::syntax::IrSchemaAnnotations::new(&schema.modules);
    let modules = schema
        .modules
        .iter()
        .map(|module| Module::from_ir_in_schema(&cfg, module, &shared, &mut facts))
        .collect::<Result<Vec<_>>>()
        .unwrap();
    let captured = capture::project(&modules, &facts, &cfg).unwrap();
    let links = &captured.schema.modules[1];
    assert_eq!(links.imports.len(), 3);
    assert_eq!(links.prelude, ["Package", "Alias", "Again"]);
    assert_eq!(links.functions[0].params[0].annotation, "typing.Any");
    assert_eq!(links.functions[0].return_type, "typing.Any");
    for name in ["Missing", "StillMissing", "Identity", "Dynamic"] {
        let path = format!("capture_links.{name}");
        assert!(
            captured
                .losses
                .iter()
                .any(|loss| { loss.symbol == path && loss.reason == LossReason::MissingImport })
        );
        assert!(captured.losses.contains(&Loss {
            symbol: path,
            position: Position::Prelude,
            reason: LossReason::MissingPrelude,
        }));
    }
    // These disabled emission categories must not remove retained capture data.
    let disabled = Config {
        traverse_submodules: false,
        generate_classes: false,
        generate_enums: false,
        generate_imports: false,
        generate_functions: false,
        generate_properties: false,
        generate_type_vars: false,
        ..cfg
    };
    let other = capture::project(&modules, &facts, &disabled).unwrap();
    assert_eq!(captured.schema, other.schema);
    assert_eq!(captured.losses, other.losses);
    Codegen::new(Config::default())
        .modules_from_ir(captured.schema)
        .unwrap()
        .generate_artifact_with_report()
        .unwrap();
}

#[test]
fn capture_graph_refuses_cyclic_and_ambiguous_aliases() {
    use crate::syntax::{Import, Path};
    for (imports, expected) in [
        (
            vec![
                ("capture_bad.B", "capture_bad.A"),
                ("capture_bad.A", "capture_bad.B"),
            ],
            "import cycle",
        ),
        (
            vec![
                ("capture_bad.Item", "capture_bad.A"),
                ("capture_bad.Other", "capture_bad.A"),
                ("capture_bad.A", "capture_bad.B"),
            ],
            "ambiguous",
        ),
    ] {
        let schema: SchemaIr = serde_json::from_value(serde_json::json!({
            "modules": [{"name": "capture_bad", "is_package": false, "classes": [
                {"name": "capture_bad.Item"}, {"name": "capture_bad.Other"}
            ]}]
        }))
        .unwrap();
        let cfg = Config::default();
        let mut module = Module::from_ir(&cfg, &schema.modules[0]).unwrap();
        module.imports = imports
            .into_iter()
            .map(|(origin, target)| Import::new(Path::from_py(origin), Path::from_py(target)))
            .collect();
        let error = capture::project(
            &[module],
            &crate::annotation::AnnotationFacts::default(),
            &cfg,
        )
        .unwrap_err();
        assert!(error.to_string().contains(expected), "{error}");
    }
}

#[test]
fn capture_graph_refuses_malformed_missing_edges_before_repair() {
    use crate::syntax::{Ident, Import, Path};
    for (origin, target, prelude, expected) in [
        (
            "absent.Item",
            "capture_bad.other.Leak",
            vec![],
            "must be owned by module",
        ),
        ("", "capture_bad.Empty", vec![], "import origin"),
        (
            "absent.Item",
            "capture_bad.Item",
            vec!["bad.path"],
            "prelude name",
        ),
        (
            "absent.Item",
            "capture_bad.Item",
            vec!["Item", "Item"],
            "duplicate external IR prelude",
        ),
    ] {
        let schema: SchemaIr = serde_json::from_value(serde_json::json!({
            "modules": [{"name": "capture_bad", "is_package": false}]
        }))
        .unwrap();
        let cfg = Config::default();
        let mut module = Module::from_ir(&cfg, &schema.modules[0]).unwrap();
        module
            .imports
            .push(Import::new(Path::from_py(origin), Path::from_py(target)));
        module.prelude = prelude.into_iter().map(Ident::from_py).collect();
        let error = capture::project(
            &[module],
            &crate::annotation::AnnotationFacts::default(),
            &cfg,
        )
        .unwrap_err();
        assert!(error.to_string().contains(expected), "{error}");
    }
}

#[test]
fn capture_metadata_observes_overloads_accessors_and_nested_aliases() {
    use crate::annotation::{CaptureKey, CaptureMember, OverloadObservation, QualifiedOwnership};
    let cfg = config();
    let codegen = capture_codegen(cfg.clone())
        .module_from_str(
            indoc::indoc! {"
            import typing as _typing
            @_typing.overload
            def choose(value: int) -> int: ...
            @_typing.overload
            def choose(value: str) -> str: ...
            def choose(value): return value
            class Holder:
                def __init__(self): pass
                def _get_value(self) -> int: return 1
                @_typing.overload
                def _set_value(self, value: int): ...
                @_typing.overload
                def _set_value(self, value: str): ...
                def _set_value(self, value): pass
                value = property(_get_value, _set_value)
            class _Outer:
                class Inner:
                    def __init__(self): pass
            Nested = _Outer.Inner
            def _factory():
                def inside(value: int) -> int: return value
                return inside
            nested = _factory()
            def plain(value: int) -> int: return value
        "},
            "capture_metadata",
        )
        .unwrap();
    let facts = codegen.annotation_facts.capture().unwrap();
    let observation = |name: &str, member| {
        &facts.observations[&CaptureKey {
            path: format!("capture_metadata.{name}"),
            member,
        }]
    };
    for (name, member) in [
        ("choose", CaptureMember::Callable),
        ("Holder.value", CaptureMember::Setter),
    ] {
        assert_eq!(
            observation(name, member).overloads,
            Some(if cfg!(Py_3_11) {
                OverloadObservation::Present
            } else {
                OverloadObservation::Unavailable
            })
        );
    }
    for (name, member) in [
        ("plain", CaptureMember::Callable),
        ("Holder.value", CaptureMember::Getter),
    ] {
        assert_eq!(
            observation(name, member).overloads,
            Some(if cfg!(Py_3_11) {
                OverloadObservation::Empty
            } else {
                OverloadObservation::Unavailable
            })
        );
        assert_eq!(
            observation(name, member).ownership,
            QualifiedOwnership::FitsBinding
        );
    }
    assert_eq!(
        observation("Nested", CaptureMember::Definition).ownership,
        QualifiedOwnership::Nested
    );
    assert_eq!(
        observation("nested", CaptureMember::Callable).ownership,
        QualifiedOwnership::Nested
    );
    let projected = capture::project(&codegen.modules, &codegen.annotation_facts, &cfg).unwrap();
    for symbol in ["capture_metadata.Nested", "capture_metadata.nested"] {
        assert!(projected.losses.contains(&Loss {
            symbol: symbol.into(),
            position: Position::Definition,
            reason: LossReason::NestedOwnership
        }));
    }
    assert!(projected.losses.contains(&Loss {
        symbol: "capture_metadata.Holder.value".into(),
        position: Position::Setter,
        reason: if cfg!(Py_3_11) {
            LossReason::Overloads
        } else {
            LossReason::OverloadsUnavailable
        }
    }));
}

#[test]
fn capture_metadata_does_not_change_ordinary_bytes_or_operation_identity() {
    let cfg = Config {
        generate_properties: false,
        ..config()
    };
    let ordinary = Codegen::new(cfg.clone())
        .with_analysis()
        .unwrap()
        .module_from_str(FUNCTIONS, "capture_identity")
        .unwrap();
    let captured = capture_codegen(cfg)
        .module_from_str(FUNCTIONS, "capture_identity")
        .unwrap();
    assert!(ordinary.annotation_facts.capture().is_none());
    assert!(
        !captured
            .annotation_facts
            .capture()
            .unwrap()
            .observations
            .is_empty()
    );
    assert_eq!(
        serde_json::to_vec(&ordinary.annotation_facts).unwrap(),
        serde_json::to_vec(&captured.annotation_facts).unwrap()
    );
    let ordinary = ordinary.generate_artifact_with_analysis().unwrap();
    let captured = captured.generate_artifact_with_analysis().unwrap();
    assert_eq!(ordinary.generated().artifact, captured.generated().artifact);
    assert_eq!(ordinary.analysis(), captured.analysis());
    assert_eq!(
        ordinary.generated().report.operation_id,
        captured.generated().report.operation_id
    );
}

#[test]
fn capture_metadata_follows_recovered_exports_and_discards_failed_children() {
    use crate::annotation::{CaptureKey, CaptureMember, QualifiedOwnership};
    let cfg = Config {
        traverse_submodules: true,
        ..config()
    };
    crate::live_operation::with_session(
        crate::live_operation::LivePolicy::from_config(&cfg),
        |_| {
            Python::attach(|py| {
                let fixture = PyModule::from_code(
                    py,
                    &std::ffi::CString::new(include_str!(
                        "../../tests/fixtures/capture/acquisition.py"
                    ))
                    .unwrap(),
                    pyo3::ffi::c_str!("capture_acquisition_setup.py"),
                    pyo3::ffi::c_str!("capture_acquisition_setup"),
                )?;
                let context = fixture.getattr("package")?.call0()?;
                let module = context
                    .call_method0("__enter__")?
                    .cast_into::<PyModule>()
                    .map_err(PyErr::from)?;
                let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    let codegen = capture_codegen(cfg.clone()).module(&module).unwrap();
                    let facts = codegen.annotation_facts.capture().unwrap();
                    for (path, member) in [
                        ("wrapped", CaptureMember::Definition),
                        ("wrapped.echo", CaptureMember::Callable),
                        ("wrapped.value", CaptureMember::Getter),
                        ("wrapped.value", CaptureMember::Setter),
                        ("function", CaptureMember::Callable),
                        ("enumeration", CaptureMember::Definition),
                    ] {
                        let key = CaptureKey {
                            path: format!("capture_recovery.{path}"),
                            member,
                        };
                        assert_eq!(
                            facts.observations[&key].ownership,
                            QualifiedOwnership::FitsBinding
                        );
                    }
                    assert!(
                        facts
                            .observations
                            .keys()
                            .all(|key| !key.path.contains(".broken.")
                                && !key.path.contains(".Unrecovered")
                                && !key.path.contains(".unrecovered")
                                && !key.path.contains(".Holder"))
                    );
                    assert!(
                        codegen.modules[0]
                            .diagnostics
                            .iter()
                            .any(|diagnostic| diagnostic.code.as_str()
                                == "discovery_submodule_failed")
                    );
                    let projected =
                        capture::project(&codegen.modules, &codegen.annotation_facts, &cfg)
                            .unwrap();
                    assert!(!projected.discovery.complete);
                    for (code, path) in [
                        ("discovery_submodule_failed", "capture_recovery.broken"),
                        ("discovery_submodule_truncated", "capture_recovery.wrapped"),
                    ] {
                        assert!(projected.discovery.observations.iter().any(|event| {
                            event.code == code && event.path.as_deref() == Some(path)
                        }));
                    }
                    let recovered = projected.schema.modules[0]
                        .classes
                        .iter()
                        .find(|class| class.name == "capture_recovery.wrapped")
                        .unwrap();
                    assert!(
                        recovered
                            .methods
                            .iter()
                            .any(|method| method.name == "capture_recovery.wrapped.echo")
                    );
                    assert!(
                        recovered
                            .properties
                            .iter()
                            .any(|property| property.name == "capture_recovery.wrapped.value")
                    );
                    // The recovered callable's unqualified Token belongs to
                    // its original module, whose other definitions were omitted.
                    // A different Token in the destination must not capture it.
                    let function = projected.schema.modules[0]
                        .functions
                        .iter()
                        .find(|function| function.name == "capture_recovery.function")
                        .unwrap();
                    assert_eq!(function.params[0].annotation, "typing.Any");
                    assert_eq!(function.return_type, "typing.Any");
                    assert!(projected.losses.contains(&Loss {
                        symbol: "capture_recovery.function".into(),
                        position: Position::Return,
                        reason: LossReason::AnnotationNotRepresentable
                    }));
                    let replay = Codegen::new(cfg.clone())
                        .with_generation_options(GenerationOptions::new().with_call_builders(true))
                        .modules_from_ir(projected.schema)
                        .unwrap()
                        .generate_artifact_with_report()
                        .unwrap();
                    let mut consumer =
                        bounded_consumer::OwnedTempDir::allocate("capture_recovery").unwrap();
                    std::fs::create_dir(consumer.path().join("src")).unwrap();
                    for (name, source) in [
                        ("replay.rs", replay.artifact.contents()),
                        (
                            "acquisition.py",
                            include_str!("../../tests/fixtures/capture/acquisition.py"),
                        ),
                        (
                            "main.rs",
                            include_str!("../../tests/fixtures/capture/recovery_consumer.rs"),
                        ),
                    ] {
                        std::fs::write(consumer.path().join("src").join(name), source).unwrap();
                    }
                    run_capture_consumer(&mut consumer, "capture-recovery-consumer-ok");
                }));
                context.call_method1("__exit__", (py.None(), py.None(), py.None()))?;
                if let Err(panic) = result {
                    std::panic::resume_unwind(panic);
                }
                Ok(())
            })
        },
    )
    .unwrap();
}

#[test]
fn capture_functions_match_independently_authored_ir_and_live_bytes() {
    let cfg = Config {
        generate_properties: false,
        ..config()
    };
    let codegen = Codegen::new(cfg.clone())
        .module_from_str(FUNCTIONS, "capture_functions")
        .unwrap();
    let captured = capture::project(&codegen.modules, &codegen.annotation_facts, &cfg).unwrap();
    assert_eq!(captured.losses, []);
    assert_eq!(
        captured.schema,
        serde_json::from_str::<SchemaIr>(FUNCTIONS_IR).unwrap()
    );
    let repeated = capture::project(&codegen.modules, &codegen.annotation_facts, &cfg).unwrap();
    assert_eq!(
        serde_json::to_vec(&captured.schema).unwrap(),
        serde_json::to_vec(&repeated.schema).unwrap()
    );
    for builders in [false, true] {
        let options = GenerationOptions::new().with_call_builders(builders);
        // The source-text entry point embeds source. Compare imported live mode,
        // which shares replay's requirement that the runtime module be available.
        let live = Codegen::new(cfg.clone())
            .with_generation_options(options.clone())
            .module_name("capture_functions")
            .unwrap()
            .generate_artifact_with_report()
            .unwrap()
            .artifact;
        let replay = Codegen::new(cfg.clone())
            .with_generation_options(options)
            .modules_from_ir(captured.schema.clone())
            .unwrap()
            .generate_artifact_with_report()
            .unwrap()
            .artifact;
        assert_eq!(live.contents(), replay.contents());
    }
}

#[test]
fn capture_hierarchy_keeps_owners_receivers_properties_enums_and_reexports() {
    for dedup in [false, true] {
        let cfg = Config {
            deduplicate_inherited_members: dedup,
            ..config()
        };
        let codegen = Codegen::new(cfg.clone())
            .with_analysis()
            .unwrap()
            .module_from_str(HIERARCHY, "capture_hierarchy")
            .unwrap();
        let captured = capture::project(&codegen.modules, &codegen.annotation_facts, &cfg).unwrap();
        assert_eq!(captured.losses, []);
        let module = &captured.schema.modules[0];
        let base = module
            .classes
            .iter()
            .find(|class| class.name == "capture_hierarchy.Base")
            .unwrap();
        let child = module
            .classes
            .iter()
            .find(|class| class.name == "capture_hierarchy.Child")
            .unwrap();
        assert_eq!((base.base_classes).len(), 0);
        assert_eq!(child.base_classes, ["capture_hierarchy.Base"]);
        assert!(
            !child
                .methods
                .iter()
                .any(|method| method.name.rsplit('.').next() == Some("echo"))
        );
        assert_eq!((child.properties).len(), 0);
        for class in [base, child] {
            let constructor = class
                .methods
                .iter()
                .find(|method| method.name.ends_with(".__init__"))
                .unwrap();
            assert_eq!(constructor.params[0].name, "self");
            assert!(constructor.params[1].has_default);
            let class_method = class
                .methods
                .iter()
                .find(|method| method.name.ends_with(".cls_arg"))
                .unwrap();
            assert_eq!(class_method.params.len(), 1);
            assert_eq!(class_method.params[0].name, "cls");
            let static_method = class
                .methods
                .iter()
                .find(|method| method.name.ends_with(".self_arg"))
                .unwrap();
            assert_eq!(static_method.params.len(), 1);
            assert_eq!(static_method.params[0].name, "self");
        }
        let property = base
            .properties
            .iter()
            .find(|item| item.name.rsplit('.').next() == Some("value"))
            .unwrap();
        assert_eq!(property.py_type, "builtins.int");
        assert_eq!(property.setter_type.as_deref(), Some("builtins.int"));
        assert!(!property.readonly);
        assert_eq!(
            property.setter_docstring.as_deref(),
            Some("Replace the current value.")
        );
        assert!(
            base.properties
                .iter()
                .find(|item| item.name.ends_with(".constant"))
                .unwrap()
                .readonly
        );
        let text = base
            .properties
            .iter()
            .find(|item| item.name.rsplit('.').next() == Some("text"))
            .unwrap();
        assert_eq!(text.py_type, "builtins.int");
        assert_eq!(text.setter_type.as_deref(), Some("builtins.str"));
        assert_eq!(module.enums.len(), 1);
        assert_eq!(module.enums[0].variants.len(), 2);
        assert_eq!(module.enums[0].aliases[0].py_name, "CRIMSON");
        assert_eq!(module.enums[0].aliases[0].target_py_name, "RED");
        // Acquisition represents a same-module class alias as a second wrapper.
        // Its canonical owner is Base, but it has no Rust inheritance edge to Base.
        let alias = module
            .classes
            .iter()
            .find(|class| class.name == "capture_hierarchy.Alias")
            .unwrap();
        assert_eq!((alias.base_classes).len(), 0);
        assert!(
            alias
                .methods
                .iter()
                .any(|method| method.name.rsplit('.').next() == Some("echo"))
        );
        assert_eq!(alias.properties.len(), base.properties.len());
        let replay = Codegen::new(cfg)
            .modules_from_ir(captured.schema)
            .unwrap()
            .generate_artifact_with_report()
            .unwrap()
            .artifact;
        assert!(
            replay
                .contents()
                .contains("pub trait ChildMethods: BaseMethods")
        );
    }
}

#[test]
fn capture_representation_losses_remain_explicit_and_replayable() {
    let cfg = config();
    let source = indoc::indoc! {r#"
        import enum as _enum
        import typing as _typing
        class Flags(_enum.IntFlag):
            READ = 1
            WRITE = 2
        class MissingBase(Exception):
            def __init__(self): pass
        class Accessors:
            def __init__(self): pass
            def _set(self, value: int): pass
            write_only = property(fset=_set)
            value: bool
            @property
            def value(self) -> int: return 1
            @value.setter
            async def value(self, value: int): pass
        async def coroutine(value: int) -> int: return value
        def protocol(value: "Sequence[int]") -> "Missing": return value
        def malformed(value: "dict[int]"): return value
        def unavailable(value: int) -> int: return value
        unavailable.__signature__ = 42
        def repaired(self): return self
        T = _typing.TypeVar("T")
    "#};
    let codegen = Codegen::new(cfg.clone())
        .with_analysis()
        .unwrap()
        .module_from_str(source, "capture_losses")
        .unwrap();
    let captured = capture::project(&codegen.modules, &codegen.annotation_facts, &cfg).unwrap();
    for (symbol, position, reason) in [
        (
            "capture_losses.Flags",
            Position::Definition,
            LossReason::FlagEnum,
        ),
        (
            "capture_losses.MissingBase",
            Position::Base("Exception".into()),
            LossReason::MissingBase,
        ),
        (
            "capture_losses.Accessors.write_only",
            Position::Getter,
            LossReason::GetterUnavailable,
        ),
        (
            "capture_losses.coroutine",
            Position::Return,
            LossReason::AsyncSemantics,
        ),
        (
            "capture_losses.Accessors.value",
            Position::Setter,
            LossReason::AsyncSemantics,
        ),
        (
            "capture_losses.unavailable",
            Position::Definition,
            LossReason::SignatureUnavailable,
        ),
        (
            "capture_losses.repaired",
            Position::Parameter(0),
            LossReason::ParameterRewritten,
        ),
        (
            "capture_losses.protocol",
            Position::Parameter(0),
            LossReason::AnnotationNotRepresentable,
        ),
        (
            "capture_losses.protocol",
            Position::Return,
            LossReason::AnnotationNotRepresentable,
        ),
        (
            "capture_losses.malformed",
            Position::Parameter(0),
            LossReason::AnnotationUnavailable,
        ),
        (
            "capture_losses.T",
            Position::Definition,
            LossReason::TypeVariableSemantics,
        ),
    ] {
        assert!(
            captured.losses.iter().any(|loss| loss.symbol == symbol
                && loss.position == position
                && loss.reason == reason),
            "missing {symbol} {position:?} {reason:?}: {:?}",
            captured.losses
        );
    }
    assert_eq!((captured.schema.modules[0].enums).len(), 0);
    assert_eq!(
        captured.schema.modules[0]
            .functions
            .iter()
            .find(|item| item.name.ends_with(".coroutine"))
            .unwrap()
            .return_type,
        "typing.Any"
    );
    Codegen::new(cfg)
        .modules_from_ir(captured.schema)
        .unwrap()
        .generate_artifact_with_report()
        .unwrap();
}

#[test]
fn capture_replay_runs_in_both_consumer_editions() {
    use std::fs;
    let mut consumer = bounded_consumer::OwnedTempDir::allocate("capture_replay").unwrap();
    fs::create_dir(consumer.path().join("src")).unwrap();
    let options = GenerationOptions::new().with_call_builders(true);
    for (tag, source) in [
        ("functions", FUNCTIONS),
        ("hierarchy", HIERARCHY),
        ("shadow", SHADOW),
    ] {
        let module = format!("capture_runtime_{tag}");
        let cfg = config();
        let codegen = Codegen::new(cfg.clone())
            .with_capture(crate::capture::CaptureOptions::default().with_allow_partial(true))
            .unwrap()
            .module_from_str(source, &module)
            .unwrap();
        let projected =
            capture::project(&codegen.modules, &codegen.annotation_facts, &cfg).unwrap();
        let captured = codegen.capture().unwrap();
        assert_eq!(captured.schema(), &projected.schema);
        assert_eq!(captured.manifest().assessment().losses(), projected.losses);
        assert_eq!(
            captured.manifest().assessment().discovery(),
            &projected.discovery
        );
        let mut envelope: serde_json::Value =
            serde_json::from_slice(captured.artifact().bytes()).unwrap();
        let schema: SchemaIr = serde_json::from_value(envelope["schema"].take()).unwrap();
        let replay = Codegen::new(cfg.clone())
            .with_generation_options(options.clone())
            .modules_from_ir(schema)
            .unwrap()
            .generate_artifact_with_report()
            .unwrap();
        let live = Codegen::new(cfg)
            .with_generation_options(options.clone())
            .module_name(&module)
            .unwrap()
            .generate_artifact_with_report()
            .unwrap();
        for (mode, output) in [("replay", replay), ("live", live)] {
            fs::write(
                consumer.path().join(format!("src/{mode}_{tag}.rs")),
                output.artifact.contents(),
            )
            .unwrap();
        }
        fs::write(consumer.path().join(format!("src/{tag}.py")), source).unwrap();
    }
    fs::write(
        consumer.path().join("src/main.rs"),
        include_str!("../../tests/fixtures/capture/consumer.rs"),
    )
    .unwrap();
    run_capture_consumer(&mut consumer, "capture-replay-consumer-ok");
}

fn run_capture_consumer(consumer: &mut bounded_consumer::OwnedTempDir, marker: &str) {
    use std::fs;
    use std::process::Command;
    for edition in ["2021", "2024"] {
        fs::write(
            consumer.path().join("Cargo.toml"),
            format!(
                r#"[package]
name = "pyo3_bindgen_capture_consumer"
version = "0.0.0"
edition = "{edition}"
rust-version = "1.85"
publish = false
[workspace]
[dependencies]
pyo3 = {{ version = "={}", default-features = false, features = ["auto-initialize"] }}
"#,
                env!("PYO3_BINDGEN_PYO3_VERSION")
            ),
        )
        .unwrap();
        let mut command =
            Command::new(std::env::var("CARGO").unwrap_or_else(|_| "cargo".to_owned()));
        command
            .args(["run", "--offline", "--quiet"])
            .current_dir(consumer.path())
            .env("CARGO_TARGET_DIR", consumer.path().join("target"));
        let output = consumer
            .run(&mut command, bounded_consumer::cargo_command_timeout())
            .unwrap_or_else(|error| panic!("capture consumer did not complete: {error}"));
        assert!(
            output.status.success(),
            "edition-{edition} capture consumer failed: {}\n{}",
            output.stdout,
            output.stderr
        );
        assert!(
            output.stdout.contains(marker),
            "capture consumer omitted marker {marker:?}: {}",
            output.stdout
        );
    }
}

#[test]
fn capture_cross_module_imports_and_nominal_annotations_remain_linked() {
    let cfg = config();
    let codegen = Codegen::new(cfg.clone()).with_analysis().unwrap()
        .module_from_str("class Item:\n    def __init__(self): pass\ndef echo(value: Item) -> Item: return value\n", "capture_imports_origin").unwrap()
        .module_from_str("from capture_imports_origin import Item as Alias, echo as repeat\n__all__ = ['Alias', 'repeat', 'local']\ndef local(value: Alias) -> Alias: return value\n", "capture_imports_target").unwrap();
    let captured = capture::project(&codegen.modules, &codegen.annotation_facts, &cfg).unwrap();
    // Python 3.14 retains the alias spelling as a STRING annotation; the module globals
    // resolve it to the origin class, so neither interpreter loses the annotation.
    assert_eq!(captured.losses, []);
    let expected_annotation = "capture_imports_origin.Item";
    let module = captured
        .schema
        .modules
        .iter()
        .find(|item| item.name == "capture_imports_target")
        .unwrap();
    assert!(
        module
            .imports
            .iter()
            .any(|item| item.origin == "capture_imports_origin.Item"
                && item.target == "capture_imports_target.Alias")
    );
    assert!(
        module
            .imports
            .iter()
            .any(|item| item.origin == "capture_imports_origin.echo"
                && item.target == "capture_imports_target.repeat")
    );
    let function = module
        .functions
        .iter()
        .find(|item| item.name.rsplit('.').next() == Some("local"))
        .unwrap();
    assert_eq!(function.params[0].annotation, expected_annotation);
    assert_eq!(function.return_type, expected_annotation);
    let replay = Codegen::new(cfg)
        .modules_from_ir(captured.schema)
        .unwrap()
        .generate_artifact_with_report()
        .unwrap();
    assert!(
        replay
            .artifact
            .contents()
            .contains("pub use super::capture_imports_origin::Item as Alias;")
    );
    assert!(
        replay
            .artifact
            .contents()
            .contains("pub use super::capture_imports_origin::echo as repeat;")
    );
}

#[test]
fn capture_omits_docs_when_disabled() {
    let cfg = Config {
        generate_docs: false,
        ..config()
    };
    let codegen = Codegen::new(cfg.clone())
        .with_analysis()
        .unwrap()
        .module_from_str(HIERARCHY, "capture_without_docs")
        .unwrap();
    let captured = capture::project(&codegen.modules, &codegen.annotation_facts, &cfg).unwrap();
    assert_eq!(captured.losses, []);
    let value = serde_json::to_value(captured.schema).unwrap();
    let mut pending = vec![&value];
    while let Some(value) = pending.pop() {
        match value {
            serde_json::Value::Object(object) => {
                for (key, value) in object {
                    if key.ends_with("docstring") {
                        assert!(value.is_null(), "{key}: {value}");
                    }
                    pending.push(value);
                }
            }
            serde_json::Value::Array(items) => pending.extend(items),
            _ => {}
        }
    }
}

#[test]
fn capture_native_handle_types_cannot_be_shadowed_by_local_classes() {
    use crate::syntax::{Function, IrAnnotationTypes, IrSchemaAnnotations, Module};
    let cfg = config();
    let codegen = Codegen::new(cfg.clone())
        .with_analysis()
        .unwrap()
        .module_from_str(
            indoc::indoc! {"
            import types as _types
            class function:
                def __init__(self): pass
            class module:
                def __init__(self): pass
            def handles(callback: _types.FunctionType, namespace: _types.ModuleType):
                return callback
        "},
            "capture_handles",
        )
        .unwrap();
    let captured = capture::project(&codegen.modules, &codegen.annotation_facts, &cfg).unwrap();
    if cfg!(Py_3_14) {
        assert_eq!(
            captured.losses,
            [
                Loss {
                    symbol: "capture_handles.handles".into(),
                    position: Position::Parameter(0),
                    reason: LossReason::AnnotationNotRepresentable
                },
                Loss {
                    symbol: "capture_handles.handles".into(),
                    position: Position::Parameter(1),
                    reason: LossReason::AnnotationNotRepresentable
                },
            ]
        );
    } else {
        assert_eq!(captured.losses, []);
    }
    let module = &captured.schema.modules[0];
    let scope = IrAnnotationTypes::new(Module::ir_annotation_types(
        module,
        &IrSchemaAnnotations::new(&captured.schema.modules),
    ));
    let function = module
        .functions
        .iter()
        .find(|item| item.name.ends_with(".handles"))
        .unwrap();
    let callback = Function::parse_ir_annotation(&function.params[0].annotation, &scope).unwrap();
    let namespace = Function::parse_ir_annotation(&function.params[1].annotation, &scope).unwrap();
    if cfg!(Py_3_14) {
        assert_eq!(callback, crate::planning::Type::PyAny);
        assert_eq!(namespace, crate::planning::Type::PyAny);
    } else {
        assert!(matches!(callback, crate::planning::Type::PyFunction { .. }));
        assert_eq!(namespace, crate::planning::Type::PyModule);
    }
}

#[test]
fn capture_keeps_an_inherited_member_missing_from_the_captured_owner() {
    let cfg = Config {
        deduplicate_inherited_members: false,
        ..config()
    };
    let codegen = Codegen::new(cfg.clone()).with_analysis().unwrap().module_from_str(indoc::indoc! {"
        class _Visible(type):
            def __dir__(cls):
                names = super().__dir__()
                return [name for name in names if name not in ('visible', 'visible_value')] if cls.__name__ == 'Base' else names
        class Base(metaclass=_Visible):
            def __init__(self): pass
            def visible(self) -> int: return 12
            @property
            def visible_value(self) -> int: return 13
        class Child(Base):
            pass
    "}, "capture_hidden_owner").unwrap();
    let captured = capture::project(&codegen.modules, &codegen.annotation_facts, &cfg).unwrap();
    assert_eq!(captured.losses, []);
    let module = &captured.schema.modules[0];
    let base = module
        .classes
        .iter()
        .find(|class| class.name == "capture_hidden_owner.Base")
        .unwrap();
    let child = module
        .classes
        .iter()
        .find(|class| class.name == "capture_hidden_owner.Child")
        .unwrap();
    assert!(
        !base
            .methods
            .iter()
            .any(|method| method.name == "capture_hidden_owner.Base.visible")
    );
    assert!(
        child
            .methods
            .iter()
            .any(|method| method.name == "capture_hidden_owner.Child.visible")
    );
    assert!(
        !base
            .properties
            .iter()
            .any(|property| property.name == "capture_hidden_owner.Base.visible_value")
    );
    assert!(
        child
            .properties
            .iter()
            .any(|property| property.name == "capture_hidden_owner.Child.visible_value")
    );
    let replay = Codegen::new(cfg)
        .modules_from_ir(captured.schema)
        .unwrap()
        .generate_artifact_with_report()
        .unwrap();
    assert!(replay.artifact.contents().contains("pub fn visible("));
    assert!(replay.artifact.contents().contains("pub fn visible_value("));
}

#[cfg(test)]
impl Codegen {
    /// Test-only capture preparation without public policy, metering or wire output.
    fn prepare_capture(mut self) -> Result<capture::Projection> {
        if self.source_mode != SourceMode::Live {
            return Err(PyBindgenError::CodegenError(
                "capture requires live source input".to_owned(),
            ));
        }
        if self.annotation_facts.capture().is_none() {
            return Err(PyBindgenError::CodegenError(
                "capture observations must be enabled before registration".to_owned(),
            ));
        }
        let budget = BudgetTracker::new(self.budget);
        capture::check_input(
            &self.modules,
            &self.annotation_facts,
            &self.dependency_diagnostics,
            &budget,
        )?;
        if self.cfg.generate_dependencies {
            let policy = crate::live_operation::LivePolicy::from_config(&self.cfg);
            let mut observations = Vec::new();
            let mut remaining_members =
                crate::enum_metadata::MAX_MEMBERS.saturating_sub(self.enum_value_members_acquired);
            let acquired = crate::live_operation::with_session(policy, |session| {
                session.discover_dependencies_with_enum_values(
                    &self.cfg,
                    &self.modules,
                    &mut self.annotation_facts,
                    &self.generation_options,
                    &mut observations,
                    &mut remaining_members,
                )
            })?;
            self.enum_value_members_acquired =
                crate::enum_metadata::MAX_MEMBERS.saturating_sub(remaining_members);
            self.retain_live_enum_observations(observations)?;
            self.modules.extend(acquired.modules);
            self.dependency_diagnostics.extend(acquired.diagnostics);
        }
        let nested_owners = self
            .nested_classes_active()
            .then(|| {
                crate::nested_metadata::derive_live_owner_map(&self.modules).map_err(|error| {
                    PyBindgenError::CodegenError(format!(
                        "live nested class ownership is invalid: {error}"
                    ))
                })
            })
            .transpose()?;
        capture::project_metered_with_nested(
            &self.modules,
            &self.annotation_facts,
            &self.cfg,
            &self.dependency_diagnostics,
            &budget,
            capture::ProjectionSettings {
                typed_numpy: cfg!(feature = "numpy") && self.generation_options.typed_numpy(),
                include_overloads: self.generation_options.overloads(),
                enum_value_entries: &self.enum_value_entries,
                enum_value_observations: &self.enum_value_observations,
                flag_enum_values: self.generation_options.flag_enum_values(),
                open_enum_values: self.generation_options.open_enum_values(),
                enum_alias_identity: self.generation_options.enum_alias_identity(),
                nested_owners: nested_owners.as_ref(),
            },
        )
    }
}
