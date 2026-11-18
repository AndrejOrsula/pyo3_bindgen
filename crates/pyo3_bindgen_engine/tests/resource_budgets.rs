use pyo3_bindgen_engine::{
    ClassIr, Codegen, FunctionIr, FunctionKindIr, GenerationBudget, ModuleIr, PyBindgenError,
    ResourceKind, ResourceLimitExceeded, ResourcePhase, SchemaIr,
};
use std::path::PathBuf;
use std::process::Command;
use std::thread::Builder;
use std::time::Duration;
use std::{env, fs, process, thread};

#[path = "../test_support/bounded_consumer.rs"]
mod bounded_consumer;

fn schema() -> SchemaIr {
    SchemaIr {
        modules: vec![ModuleIr {
            name: "budgeted".to_owned(),
            docstring: None,
            is_package: false,
            classes: vec![],
            enums: vec![],
            functions: vec![],
            properties: vec![],
            submodules: vec![],
            prelude: vec![],
            imports: vec![],
            type_vars: vec![],
        }],
    }
}

fn limit_error(budget: GenerationBudget) -> ResourceLimitExceeded {
    let error = Codegen::default()
        .with_budget(budget)
        .modules_from_ir(schema())
        .expect("registration remains structural")
        .generate()
        .expect_err("budget must fail");
    let PyBindgenError::ResourceLimitExceeded(error) = error else {
        panic!("expected typed resource limit, got {error}");
    };
    error
}

fn temp_output(name: &str) -> PathBuf {
    env::temp_dir().join(format!(
        "pyo3_bindgen_resource_{name}_{}_{}.rs",
        process::id(),
        thread::current().name().unwrap_or("unnamed")
    ))
}

#[test]
fn structural_limits_fail_before_emission_with_typed_evidence() {
    for (budget, kind) in [
        (
            GenerationBudget {
                max_definitions: 0,
                ..GenerationBudget::default()
            },
            ResourceKind::Definitions,
        ),
        (
            GenerationBudget {
                max_recursion_depth: 1,
                ..GenerationBudget::default()
            },
            ResourceKind::RecursionDepth,
        ),
        (
            GenerationBudget {
                max_model_nodes: 1,
                ..GenerationBudget::default()
            },
            ResourceKind::ModelNodes,
        ),
    ] {
        let error = limit_error(budget);
        assert_eq!(error.kind, kind, "wrong resource kind for {kind:?} budget");
        assert_eq!(
            error.phase,
            ResourcePhase::Validation,
            "wrong failure phase for {kind:?} budget"
        );
        assert!(
            error.observed > error.limit,
            "{kind:?} budget must report observed usage above its limit: {error:?}"
        );
    }
}

#[test]
fn wide_annotation_nodes_fail_before_lowering() {
    for annotation in [
        "tuple[int, int, int, int, int, int, int, int, int, int, int, int]",
        "Callable[[int, int, int, int, int, int, int, int, int, int, int, int], int]",
        "Array[int; 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1]",
        "int | str | float | bytes | bool | complex | object | None",
    ] {
        let mut input = schema();
        input.modules[0].functions.push(FunctionIr {
            name: "budgeted.wide".into(),
            kind: FunctionKindIr::Function,
            params: vec![],
            return_type: annotation.into(),
            docstring: None,
        });
        let error = Codegen::default()
            .with_budget(GenerationBudget {
                max_model_nodes: 10,
                ..GenerationBudget::default()
            })
            .modules_from_ir(input)
            .expect("wide annotation schema must register")
            .generate()
            .expect_err("wide type must exceed the raw node budget");
        let PyBindgenError::ResourceLimitExceeded(error) = error else {
            panic!("expected resource failure for {annotation}: {error}");
        };
        assert_eq!(error.kind, ResourceKind::ModelNodes);
        assert_eq!(error.phase, ResourcePhase::Validation, "{annotation}");
    }
}

#[test]
fn deep_raw_schema_rejection_is_stack_safe() {
    const CHILD: &str = "PYO3_BINDGEN_DEEP_RAW_SCHEMA_CHILD";
    if env::var_os(CHILD).is_some() {
        // A small explicit stack makes this a bounded regression, not a large-memory test.
        Builder::new()
            .stack_size(512 * 1024)
            .spawn(|| {
                for mode in 0..4 {
                    let mut root = schema()
                        .modules
                        .pop()
                        .expect("resource test schema must contain its root module");
                    for _ in 0..5_000 {
                        let mut parent = schema()
                            .modules
                            .pop()
                            .expect("resource test schema must contain its root module");
                        parent.submodules.push(root);
                        root = parent;
                    }
                    if mode == 3 {
                        let context = pyo3_bindgen_engine::ExternalIrSourceContext::bounded(
                            format!("sha256:{}", "0".repeat(64)),
                            0,
                            0,
                            "deep-registration-rejection",
                        )
                        .expect("bounded source context fixture must be valid");
                        let error = Codegen::default()
                            .modules_from_ir_with_source_context(schema(), context)
                            .expect("bounded schema snapshot must register")
                            .module_from_ir(root)
                            .expect_err("bounded snapshots cannot be extended");
                        assert!(error.to_string().contains("one complete schema snapshot"));
                        continue;
                    }
                    let budget = GenerationBudget {
                        max_recursion_depth: if mode == 1 { usize::MAX } else { 32 },
                        ..GenerationBudget::default()
                    };
                    let codegen = Codegen::default()
                        .with_budget(budget)
                        .module_from_ir(root)
                        .expect("deep module must register within the test budget");
                    if mode == 2 {
                        drop(codegen);
                        continue;
                    }
                    let error = codegen.generate().expect_err("deep raw input must fail");
                    if mode == 1 {
                        assert!(
                            error.to_string().contains("supported depth (256)"),
                            "{error}"
                        );
                    } else {
                        assert!(matches!(error, PyBindgenError::ResourceLimitExceeded(_)));
                    }
                }
            })
            .expect("stack-bounded child thread must spawn")
            .join()
            .expect("stack-bounded child thread must complete");
        return;
    }
    let mut scratch = bounded_consumer::OwnedTempDir::allocate("deep_raw_schema")
        .expect("deep schema child directory must be allocated");
    let mut command = Command::new(
        env::current_exe().expect("deep schema test executable path must be available"),
    );
    command
        .args([
            "--exact",
            "deep_raw_schema_rejection_is_stack_safe",
            "--nocapture",
        ])
        .env(CHILD, "1");
    let output = scratch
        .run(&mut command, Duration::from_secs(15))
        .expect("deep schema child process must complete");
    assert!(
        output.status.success(),
        "deep raw child failed: {}\n{}",
        output.stdout,
        output.stderr
    );
    assert!(
        output.stdout.contains("1 passed; 0 failed"),
        "{}",
        output.stdout
    );
}

#[test]
fn output_limit_is_typed_and_build_publishes_nothing() {
    let output = temp_output("no_publish");
    let _ = fs::remove_file(&output);
    let error = Codegen::default()
        .with_budget(GenerationBudget {
            max_output_bytes: 1,
            ..GenerationBudget::default()
        })
        .modules_from_ir(schema())
        .expect("output-limit schema must register")
        .build(&output)
        .expect_err("canonical output must exceed one byte");

    let PyBindgenError::ResourceLimitExceeded(error) = error else {
        panic!("expected typed resource limit");
    };
    assert_eq!(error.kind, ResourceKind::OutputBytes);
    assert_eq!(error.phase, ResourcePhase::Emission);
    assert!(!output.exists(), "failed generation must publish no output");
}

#[test]
fn zero_wall_budget_fails_cooperatively() {
    let error = limit_error(GenerationBudget {
        max_wall_time: Duration::ZERO,
        ..GenerationBudget::default()
    });
    assert_eq!(error.kind, ResourceKind::WallTime);
    assert!(error.observed > 0);
    assert_eq!(error.limit, 0);
}

#[test]
fn deep_inheritance_is_measured_iteratively_before_validation() {
    let mut input = schema();
    input.modules[0].classes = (0..1_000)
        .map(|index| ClassIr {
            name: format!("budgeted.Class{index}"),
            base_classes: (index > 0)
                .then(|| format!("budgeted.Class{}", index - 1))
                .into_iter()
                .collect(),
            docstring: None,
            methods: vec![],
            properties: vec![],
        })
        .collect();

    let error = Codegen::default()
        .modules_from_ir(input)
        .expect("deep hierarchy fixture must register")
        .generate()
        .expect_err("the default depth budget must reject a deep flat hierarchy");
    let PyBindgenError::ResourceLimitExceeded(error) = error else {
        panic!("expected typed depth evidence");
    };
    assert_eq!(error.kind, ResourceKind::RecursionDepth);
    assert_eq!(error.phase, ResourcePhase::Validation);
    assert_eq!(error.observed, 1_000);
    assert_eq!(error.limit, 32);
}

#[test]
fn deeply_nested_annotation_is_bounded_before_recursive_parsing() {
    let mut input = schema();
    input.modules[0].functions.push(FunctionIr {
        name: "budgeted.deep_type".to_owned(),
        kind: FunctionKindIr::Function,
        params: vec![],
        return_type: format!("{}int{}", "list[".repeat(1_000), "]".repeat(1_000)),
        docstring: None,
    });

    let error = Codegen::default()
        .modules_from_ir(input)
        .expect("nested annotation fixture must register")
        .generate()
        .expect_err("the structural budget must run before recursive type parsing");
    let PyBindgenError::ResourceLimitExceeded(error) = error else {
        panic!("expected typed depth evidence");
    };
    assert_eq!(error.kind, ResourceKind::RecursionDepth);
    assert_eq!(error.phase, ResourcePhase::Validation);
    // The module root and the function level add two to the 1,000 nested `list[` levels.
    assert_eq!(error.observed, 1_002);
    assert_eq!(error.limit, 32);
}

fn nested_annotation_schema(levels: usize) -> SchemaIr {
    let mut input = schema();
    input.modules[0].functions.push(FunctionIr {
        name: "budgeted.deep_type".to_owned(),
        kind: FunctionKindIr::Function,
        params: vec![],
        return_type: format!("{}int{}", "list[".repeat(levels), "]".repeat(levels)),
        docstring: None,
    });
    input
}

#[test]
fn nested_annotation_depth_limit_is_inclusive() {
    // 30 nested levels plus the module root and the function level observe exactly 32.
    Codegen::default()
        .modules_from_ir(nested_annotation_schema(30))
        .expect("at-limit annotation fixture must register")
        .generate()
        .expect("an annotation exactly at the depth limit must generate");

    let error = Codegen::default()
        .modules_from_ir(nested_annotation_schema(31))
        .expect("over-limit annotation fixture must register")
        .generate()
        .expect_err("one level over the depth limit must fail");
    let PyBindgenError::ResourceLimitExceeded(error) = error else {
        panic!("expected typed depth evidence");
    };
    assert_eq!(error.kind, ResourceKind::RecursionDepth);
    assert_eq!(error.phase, ResourcePhase::Validation);
    assert_eq!(error.observed, 33);
    assert_eq!(error.limit, 32);
}

#[test]
fn deeply_dotted_module_name_is_bounded_before_recursive_canonicalization() {
    let mut input = schema();
    input.modules[0].name = (0..64)
        .map(|index| format!("segment_{index}"))
        .collect::<Vec<_>>()
        .join(".");

    let error = Codegen::default()
        .with_budget(GenerationBudget {
            max_recursion_depth: 8,
            ..GenerationBudget::default()
        })
        .modules_from_ir(input)
        .expect("dotted module fixture must register")
        .generate()
        .expect_err("the dotted path budget must run before recursive canonicalization");
    let PyBindgenError::ResourceLimitExceeded(error) = error else {
        panic!("expected typed depth evidence");
    };
    assert_eq!(error.kind, ResourceKind::RecursionDepth);
    assert_eq!(error.phase, ResourcePhase::Validation);
    // Sixty-four dotted segments plus the member level beneath them.
    assert_eq!(error.observed, 65);
    assert_eq!(error.limit, 8);
}

fn dotted_module_schema(segments: usize) -> SchemaIr {
    let mut input = schema();
    input.modules[0].name = (0..segments)
        .map(|index| format!("segment_{index}"))
        .collect::<Vec<_>>()
        .join(".");
    input
}

#[test]
fn dotted_module_depth_limit_is_inclusive() {
    let budget = GenerationBudget {
        max_recursion_depth: 8,
        ..GenerationBudget::default()
    };
    // Seven segments plus the member level observe exactly the limit of 8.
    Codegen::default()
        .with_budget(budget)
        .modules_from_ir(dotted_module_schema(7))
        .expect("at-limit dotted fixture must register")
        .generate()
        .expect("a dotted module exactly at the depth limit must generate");

    let error = Codegen::default()
        .with_budget(budget)
        .modules_from_ir(dotted_module_schema(8))
        .expect("over-limit dotted fixture must register")
        .generate()
        .expect_err("one segment over the depth limit must fail");
    let PyBindgenError::ResourceLimitExceeded(error) = error else {
        panic!("expected typed depth evidence");
    };
    assert_eq!(error.kind, ResourceKind::RecursionDepth);
    assert_eq!(error.phase, ResourcePhase::Validation);
    assert_eq!(error.observed, 9);
    assert_eq!(error.limit, 8);
}

#[test]
fn dotted_module_name_obeys_the_hard_validation_depth_ceiling() {
    let mut input = schema();
    input.modules[0].name = (0..257)
        .map(|index| format!("segment_{index}"))
        .collect::<Vec<_>>()
        .join(".");

    let error = Codegen::default()
        .with_budget(GenerationBudget {
            max_recursion_depth: 1_024,
            ..GenerationBudget::default()
        })
        .modules_from_ir(input)
        .expect("hard-depth fixture must register")
        .generate()
        .expect_err("dotted paths must obey the hard depth ceiling");
    let PyBindgenError::ResourceLimitExceeded(error) = error else {
        panic!("expected typed hard depth limit, got {error}");
    };
    assert_eq!(error.kind, ResourceKind::RecursionDepth);
    assert_eq!(error.phase, ResourcePhase::Validation);
    assert_eq!(error.observed, 257);
    assert_eq!(error.limit, 256);
}

#[test]
fn combined_dotted_module_and_annotation_depth_is_bounded_before_lowering() {
    let mut input = schema();
    let module_name = (0..6)
        .map(|index| format!("segment_{index}"))
        .collect::<Vec<_>>()
        .join(".");
    input.modules[0].name.clone_from(&module_name);
    input.modules[0].functions.push(FunctionIr {
        name: format!("{module_name}.deep_type"),
        kind: FunctionKindIr::Function,
        params: vec![],
        return_type: "list[list[int]]".to_owned(),
        docstring: None,
    });

    let error = Codegen::default()
        .with_budget(GenerationBudget {
            max_recursion_depth: 8,
            ..GenerationBudget::default()
        })
        .modules_from_ir(input)
        .expect("combined depth fixture must register")
        .generate()
        .expect_err("combined dotted and annotation depth must fail before lowering");
    let PyBindgenError::ResourceLimitExceeded(error) = error else {
        panic!("expected typed depth evidence");
    };
    assert_eq!(error.kind, ResourceKind::RecursionDepth);
    assert_eq!(error.phase, ResourcePhase::Validation);
    assert_eq!(error.observed, 9);
    assert_eq!(error.limit, 8);
}

#[test]
fn adaptive_output_budget_may_discard_only_the_oversized_candidate() {
    use std::fmt::Write as _;

    let methods = (0..20).fold(String::new(), |mut methods, index| {
        writeln!(methods, "    def method_{index}(self, value: int, text: str) -> int:\n        \"\"\"A deliberately substantial inherited method.\"\"\"\n        return value")
            .expect("adaptive method fixture must append to its string");
        methods
    });
    let source = format!(
        "class Base:\n{methods}\n\
         class Derived(Base):\n\
         \x20   pass\n"
    );

    let error = Codegen::default()
        .with_budget(GenerationBudget {
            max_output_bytes: 1,
            ..GenerationBudget::default()
        })
        .module_from_str(&source, "adaptive_budget")
        .expect("adaptive output fixture must parse")
        .generate()
        .expect_err("two oversized adaptive candidates must fail");
    let PyBindgenError::ResourceLimitExceeded(error) = error else {
        panic!("expected typed output limit when both candidates exceed it");
    };
    assert_eq!(error.kind, ResourceKind::OutputBytes);
    assert_eq!(error.phase, ResourcePhase::Emission);

    let selected = Codegen::default()
        .module_from_str(&source, "adaptive_budget")
        .expect("adaptive output fixture must parse")
        .generate_artifact_with_report()
        .expect("unbounded adaptive output generation must succeed");
    let selected_bytes = selected.artifact.len();

    let generated = Codegen::default()
        .with_budget(GenerationBudget {
            max_output_bytes: selected_bytes,
            ..GenerationBudget::default()
        })
        .module_from_str(&source, "adaptive_budget")
        .expect("adaptive output fixture must parse")
        .generate_artifact_with_report()
        .expect("the exact selected candidate fits even when its fallback does not");
    assert_eq!(generated.artifact.len(), selected_bytes);
}

#[cfg(any(
    target_os = "android",
    target_os = "dragonfly",
    target_os = "freebsd",
    target_os = "linux",
    target_os = "macos",
    target_os = "netbsd",
    target_os = "openbsd",
    windows,
))]
#[test]
fn finite_peak_rss_budget_fails_end_to_end_with_typed_error() {
    const CHILD_ENV: &str = "PYO3_BINDGEN_RSS_BUDGET_CHILD";
    const CHILD_ROLE: &str = "pyo3-bindgen-rss-budget-child-v1";
    const TEST_NAME: &str = "finite_peak_rss_budget_fails_end_to_end_with_typed_error";
    const CHILD_SUCCESS_MARKER: &str = "PYO3_BINDGEN_RSS_BUDGET_CHILD_SUCCESS";

    if env::var(CHILD_ENV).as_deref() == Ok(CHILD_ROLE) {
        let mut input = schema();
        input.modules[0].functions = (0..5_000)
            .map(|index| FunctionIr {
                name: format!("budgeted.function_{index}"),
                kind: FunctionKindIr::Function,
                params: vec![],
                return_type: "int".to_owned(),
                docstring: Some("RSS budget workload".repeat(8)),
            })
            .collect();
        let error = Codegen::default()
            .with_budget(GenerationBudget {
                max_peak_rss_delta_bytes: Some(0),
                ..GenerationBudget::default()
            })
            .modules_from_ir(input)
            .expect("RSS workload fixture must register")
            .generate()
            .expect_err("a fresh child must grow peak RSS while generating a wide graph");
        let PyBindgenError::ResourceLimitExceeded(error) = error else {
            panic!("expected typed RSS limit, got {error}");
        };
        assert_eq!(error.kind, ResourceKind::PeakRssDeltaBytes);
        assert!(error.observed > 0);
        assert_eq!(error.limit, 0);
        println!("{CHILD_SUCCESS_MARKER}");
        return;
    }

    let output =
        Command::new(env::current_exe().expect("RSS test executable path must be available"))
            .args(["--exact", TEST_NAME, "--nocapture"])
            .env(CHILD_ENV, CHILD_ROLE)
            .output()
            .expect("RSS budget child process must complete");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let success_markers = stdout
        .split_whitespace()
        .filter(|token| *token == CHILD_SUCCESS_MARKER)
        .count();
    assert!(
        output.status.success() && success_markers == 1,
        "RSS-budget child failed\nstdout:\n{}\nstderr:\n{}",
        stdout,
        String::from_utf8_lossy(&output.stderr),
    );
}
