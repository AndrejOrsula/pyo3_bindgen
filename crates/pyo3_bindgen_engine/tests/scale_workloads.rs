//! Reproducible scale/resource matrix.
//!
//! Run with:
//! `cargo test -p pyo3_bindgen_engine --test scale_workloads -- --ignored --nocapture`

use pyo3_bindgen_engine::{
    stable_hash, ClassIr, Codegen, FunctionIr, FunctionKindIr, ImportIr, ModuleIr, SchemaIr,
};
use std::time::Instant;

const CHILD_ENV: &str = "PYO3_BINDGEN_SCALE_CHILD_CASE";

fn empty_module(name: impl Into<String>) -> ModuleIr {
    ModuleIr {
        name: name.into(),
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
    }
}

fn wide_schema(width: usize) -> SchemaIr {
    let mut module = empty_module("scale_wide");
    module.functions = (0..width)
        .map(|index| FunctionIr {
            name: format!("scale_wide.function_{index}"),
            kind: FunctionKindIr::Function,
            params: vec![],
            return_type: "int".to_owned(),
            docstring: None,
        })
        .collect();
    SchemaIr {
        modules: vec![module],
    }
}

fn deep_schema(depth: usize) -> SchemaIr {
    let mut module = empty_module("scale_deep");
    module.classes = (0..depth)
        .map(|index| ClassIr {
            name: format!("scale_deep.Class{index}"),
            base_classes: (index > 0)
                .then(|| format!("scale_deep.Class{}", index - 1))
                .into_iter()
                .collect(),
            docstring: None,
            methods: vec![],
            properties: vec![],
        })
        .collect();
    SchemaIr {
        modules: vec![module],
    }
}

fn dense_schema(width: usize) -> SchemaIr {
    SchemaIr {
        modules: (0..width)
            .map(|index| {
                let mut module = empty_module(format!("scale_imports.module_{index}"));
                module.imports = (0..width)
                    .filter(|target| *target != index)
                    .map(|target| ImportIr {
                        origin: format!("scale_imports.module_{target}"),
                        target: format!("scale_imports.module_{index}.alias_{target}"),
                    })
                    .collect();
                module
            })
            .collect(),
    }
}

fn adaptive_source(methods: usize) -> String {
    let methods = (0..methods)
        .map(|index| {
            format!(
                "    def method_{index}(self, value: int, text: str) -> int:\n\
                 \x20       \"\"\"Substantial inherited method for adaptive sizing.\"\"\"\n\
                 \x20       return value\n"
            )
        })
        .collect::<String>();
    format!("class Base:\n{methods}\nclass Derived(Base):\n    pass\n")
}

fn incremental(count: usize) -> Codegen {
    (0..count).fold(Codegen::default(), |codegen, index| {
        codegen
            .modules_from_ir(SchemaIr {
                modules: vec![empty_module(format!("scale_calls.module_{index}"))],
            })
            .unwrap()
    })
}

fn case_codegen(case: &str) -> Codegen {
    match case {
        "wide" => Codegen::default()
            .modules_from_ir(wide_schema(1_000))
            .unwrap(),
        "deep" => Codegen::default().modules_from_ir(deep_schema(24)).unwrap(),
        "dense" => Codegen::default().modules_from_ir(dense_schema(6)).unwrap(),
        "incremental" => incremental(1_000),
        "adaptive" => Codegen::default()
            .module_from_str(&adaptive_source(40), "scale_adaptive")
            .unwrap(),
        "numpy" => Codegen::default().module_name("numpy").unwrap(),
        _ => panic!("unknown scale case: {case}"),
    }
}

#[cfg(unix)]
fn peak_rss_bytes() -> u64 {
    let mut usage = std::mem::MaybeUninit::<libc::rusage>::uninit();
    assert_eq!(
        unsafe { libc::getrusage(libc::RUSAGE_SELF, usage.as_mut_ptr()) },
        0
    );
    let raw = unsafe { usage.assume_init() }.ru_maxrss as u64;
    if cfg!(target_os = "macos") {
        raw
    } else {
        raw * 1024
    }
}

#[cfg(windows)]
fn peak_rss_bytes() -> u64 {
    use windows_sys::Win32::System::{
        ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS},
        Threading::GetCurrentProcess,
    };
    let mut counters = PROCESS_MEMORY_COUNTERS {
        cb: std::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32,
        ..PROCESS_MEMORY_COUNTERS::default()
    };
    assert_ne!(
        unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &mut counters, counters.cb) },
        0
    );
    counters.PeakWorkingSetSize as u64
}

#[cfg(not(any(unix, windows)))]
fn peak_rss_bytes() -> u64 {
    0
}

#[test]
fn isolated_scale_child() {
    let Ok(case) = std::env::var(CHILD_ENV) else {
        return;
    };
    let baseline_rss = peak_rss_bytes();
    let started = Instant::now();
    let generated = case_codegen(&case).generate_artifact_with_report().unwrap();
    let elapsed = started.elapsed();
    let peak_rss_delta = peak_rss_bytes().saturating_sub(baseline_rss);
    let source = generated.artifact.bytes();
    println!(
        "scale case={case} elapsed_ms={} peak_rss_delta_bytes={peak_rss_delta} output_bytes={} hash={} validation_lowering_passes={} normalization_passes={} module_tree_clones={} canonical_renders={}",
        elapsed.as_millis(),
        source.len(),
        stable_hash(source),
        generated.work.validation_lowering_passes,
        generated.work.normalization_passes,
        generated.work.module_tree_clones,
        generated.work.canonical_renders,
    );
}

#[test]
#[ignore = "isolated scale/RSS matrix; run explicitly for resource measurements"]
fn isolated_scale_resource_matrix() {
    const CHILD_TEST: &str = "isolated_scale_child";
    for case in ["wide", "deep", "dense", "incremental", "adaptive", "numpy"] {
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", CHILD_TEST, "--nocapture"])
            .env(CHILD_ENV, case)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "scale case {case} failed\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr),
        );
        print!("{}", String::from_utf8_lossy(&output.stdout));
    }
}
