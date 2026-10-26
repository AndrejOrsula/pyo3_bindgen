use criterion::{BatchSize, Criterion, criterion_group, criterion_main};
use pyo3_bindgen_engine::Codegen;
use std::time::Duration;

#[path = "../test_support/combined_scale.rs"]
mod combined_scale;
#[path = "../test_support/scale_fixtures.rs"]
mod scale_fixtures;

use scale_fixtures::{
    adaptive_source, deep_inheritance_schema, dense_import_schema, incremental_codegen, wide_schema,
};

const COMBINED_BENCH_SCALE: usize = 12;

/// Whether the interpreter this bench binary embeds can import `module`.
fn importable(module: &str) -> bool {
    pyo3::Python::initialize();
    pyo3::Python::attach(|py| py.import(module).is_ok())
}

fn scale_benchmarks(criterion: &mut Criterion) {
    let mut group = criterion.benchmark_group("scale_external_ir");
    group
        .sample_size(10)
        .warm_up_time(Duration::from_millis(250));
    group.bench_function("wide_1000_definitions", |bench| {
        bench.iter(|| {
            Codegen::default()
                .modules_from_ir(std::hint::black_box(wide_schema(1_000)))
                .expect("registering the 1,000-definition scale fixture must succeed")
                .generate()
                .expect("generating the 1,000-definition scale fixture must succeed")
        });
    });
    group.bench_function("deep_24_classes", |bench| {
        bench.iter(|| {
            Codegen::default()
                .modules_from_ir(std::hint::black_box(deep_inheritance_schema(24)))
                .expect("registering the 24-class scale fixture must succeed")
                .generate()
                .expect("generating the 24-class scale fixture must succeed")
        });
    });
    group.bench_function("dense_6x5_imports", |bench| {
        bench.iter(|| {
            Codegen::default()
                .modules_from_ir(std::hint::black_box(dense_import_schema(6)))
                .expect("registering the dense-import scale fixture must succeed")
                .generate()
                .expect("generating the dense-import scale fixture must succeed")
        });
    });
    group.bench_function("incremental_1000_calls", |bench| {
        bench.iter(|| {
            incremental_codegen(std::hint::black_box(1_000))
                .generate()
                .expect("generating the incrementally registered scale fixture must succeed")
        });
    });
    // Both rows prepare the same larger schema outside the measured iteration. The batched row
    // measures one registration plus validation, normalization, and emission. The incremental row
    // measures each module registration plus the same terminal work.
    let combined_schema = combined_scale::combined_external_schema(COMBINED_BENCH_SCALE);
    group.bench_function("combined_external_batched", |bench| {
        bench.iter_batched(
            || combined_schema.clone(),
            |schema| {
                std::hint::black_box(
                    Codegen::default()
                        .modules_from_ir(schema)
                        .expect("registering the combined external-IR fixture must succeed")
                        .generate()
                        .expect("generating the combined external-IR fixture must succeed"),
                )
            },
            BatchSize::SmallInput,
        );
    });
    group.bench_function("combined_external_incremental", |bench| {
        bench.iter_batched(
            || combined_schema.clone(),
            |schema| {
                let codegen =
                    schema
                        .modules
                        .into_iter()
                        .fold(Codegen::default(), |codegen, module| {
                            codegen
                                .module_from_ir(module)
                                .expect("registering each combined external-IR module must succeed")
                        });
                std::hint::black_box(codegen.generate().expect(
                    "generating the incrementally registered combined fixture must succeed",
                ))
            },
            BatchSize::SmallInput,
        );
    });
    group.finish();

    let mut live = criterion.benchmark_group("scale_live");
    live.sample_size(10)
        .warm_up_time(Duration::from_millis(250));
    let adaptive = adaptive_source(40);
    live.bench_function("adaptive_40_inherited_methods", |bench| {
        bench.iter(|| {
            Codegen::default()
                .module_from_str(std::hint::black_box(&adaptive), "scale_adaptive")
                .expect("parsing the adaptive live-generation fixture must succeed")
                .generate()
                .expect("generating the adaptive live-generation fixture must succeed")
        });
    });
    // `cargo test --all-targets` runs benches in test mode, so this heavy target must follow the
    // same contract as the compile sweep: skip when the package is absent, and fail closed only
    // when the caller declares it required. Most CI lanes install no third-party Python packages,
    // and an unconditional `numpy` bench turned every one of them red.
    if importable("numpy") {
        live.bench_function("numpy_live", |bench| {
            bench.iter(|| {
                Codegen::default()
                    .module_name(std::hint::black_box("numpy"))
                    .expect("registering the numpy live workload must succeed")
                    .generate()
                    .expect("generating the numpy live workload must succeed")
            });
        });
    } else {
        assert!(
            std::env::var_os("PYO3_BINDGEN_REQUIRE_HEAVY").is_none(),
            "PYO3_BINDGEN_REQUIRE_HEAVY is set but the numpy live workload cannot import numpy"
        );
        eprintln!("skipping scale_live/numpy_live: numpy is not importable");
    }
    live.finish();
}

criterion_group!(benches, scale_benchmarks);
criterion_main!(benches);
