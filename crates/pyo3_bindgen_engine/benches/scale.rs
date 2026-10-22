#![allow(clippy::unwrap_used)]
use criterion::{BatchSize, Criterion, criterion_group, criterion_main};
use pyo3_bindgen_engine::Codegen;
use std::hint::black_box;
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
                .modules_from_ir(black_box(wide_schema(1_000)))
                .unwrap()
                .generate()
                .unwrap()
        });
    });
    group.bench_function("deep_24_classes", |bench| {
        bench.iter(|| {
            Codegen::default()
                .modules_from_ir(black_box(deep_inheritance_schema(24)))
                .unwrap()
                .generate()
                .unwrap()
        });
    });
    group.bench_function("dense_6x5_imports", |bench| {
        bench.iter(|| {
            Codegen::default()
                .modules_from_ir(black_box(dense_import_schema(6)))
                .unwrap()
                .generate()
                .unwrap()
        });
    });
    group.bench_function("incremental_1000_calls", |bench| {
        bench.iter(|| incremental_codegen(black_box(1_000)).generate().unwrap());
    });
    // Both rows prepare the same larger schema outside the measured iteration. The batched row
    // measures one registration plus validation, normalization, and emission. The incremental row
    // measures each module registration plus the same terminal work.
    let combined_schema = combined_scale::combined_external_schema(COMBINED_BENCH_SCALE);
    group.bench_function("combined_external_batched", |bench| {
        bench.iter_batched(
            || combined_schema.clone(),
            |schema| {
                black_box(
                    Codegen::default()
                        .modules_from_ir(schema)
                        .unwrap()
                        .generate()
                        .unwrap(),
                )
            },
            BatchSize::SmallInput,
        );
    });
    group.bench_function("combined_external_incremental", |bench| {
        bench.iter_batched(
            || combined_schema.clone(),
            |schema| {
                let codegen = schema
                    .modules
                    .into_iter()
                    .fold(Codegen::default(), |codegen, module| {
                        codegen.module_from_ir(module).unwrap()
                    });
                black_box(codegen.generate().unwrap())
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
                .module_from_str(black_box(&adaptive), "scale_adaptive")
                .unwrap()
                .generate()
                .unwrap()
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
                    .module_name(black_box("numpy"))
                    .unwrap()
                    .generate()
                    .unwrap()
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
