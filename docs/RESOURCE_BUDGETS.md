# Generation resource budgets

`GenerationBudget` bounds one terminal `Codegen::generate`, `generate_with_report`, or `build`
operation. Select it with `Codegen::with_budget`; it is intentionally separate from `Config` and
has no CLI flag.

Transport acquisition precedes this contract. The CLI's JSON bytes are separately bounded before
decode by the existing external-input cap; programmatic callers provide an already-materialized
`SchemaIr`. The generation budget then measures the complete materialized graph before recursive
validation/lowering. It is not a second transport-byte limit.

| Resource | Default | Measurement |
|---|---:|---|
| Definitions | 100,000 | Modules, classes, enums, enum variants/aliases, functions, properties, and type variables in the complete graph. Imports and preludes are references, not definitions. |
| Recursion depth | 32 | Maximum explicit module nesting or dotted-path expansion, class-inheritance chain, and parsed type-relation depth in the raw or normalized graph. Existing parser hard guards remain last-resort ceilings above this default. |
| Normalized model nodes | 1,000,000 | Domain entities and type-relation nodes in the complete raw or normalized graph; field labels and string bytes are not nodes. |
| Canonical output | 512 MiB | Exact `prettyplease`-formatted Rust bytes. In adaptive live generation this is candidate-local: an oversized candidate may lose to one that fits. |
| Wall time | 300 s | Cooperative elapsed time checked at validation, lowering, registration, normalization, and emission seams. |
| Peak RSS delta | 2 GiB | Increase in process high-water RSS from operation start, using `getrusage` on supported Unix targets and `K32GetProcessMemoryInfo` on Windows. |

Structural limits are measured by iterative graph walks, without serializing or recursively cloning
the graph. They are checked against raw external IR before recursive validation and before dotted
module names are recursively canonicalized, then again against the normalized candidate set. Raw
metering combines each dotted or explicitly nested module depth with its direct member/type depth;
neither dimension can hide an over-limit combined shape until normalization.
Wall/RSS failures are operation-global and cannot be swallowed by adaptive fallback. Every failure
is typed: `ResourceLimitExceeded` carries `ResourceKind`,
`ResourcePhase`, observed value, and limit. A requested finite RSS limit on an unsupported target
returns `ResourceMeasurementUnavailable` instead of silently disabling enforcement.

`ResourceLimitExceeded` and `ResourceMeasurementUnavailable` are additive public
`PyBindgenError` variants. Downstream exhaustive matches must add arms for both typed failures when
updating.

External-IR registration only accumulates raw schemas. Source-mode and bounded transport errors
remain immediate; graph-semantic validation and lowering errors now occur at terminal generation.
This permits any number of incremental registrations without repeated whole-graph work.

Run the reproducible timing suite with `cargo bench -p pyo3_bindgen_engine --bench scale`. The
NumPy row and its frozen byte oracle require `numpy==2.2.4`, matching the compile-sweep pin; the
matrix fails with an explicit version error otherwise. Run the isolated child-process RSS matrix
with:

```text
cargo test -p pyo3_bindgen_engine --test scale_workloads \
  isolated_scale_resource_matrix -- --ignored --nocapture --test-threads=1
```

The matrix covers wide schemas, deep inheritance, dense imports, 1,000 incremental registrations,
adaptive live candidates, and NumPy-scale live generation. Budget failures through `build` are
tested to publish no output. `GeneratedArtifact::work` and each matrix row record exact whole-graph
validation/lowering passes, normalization passes, preserved module-tree clones, and canonical
renders without adding runtime measurements to deterministic report JSON. The parent matrix parses
each child record and pins these deterministic output/work oracles:

| Case | Output bytes | Stable hash | Validation/lowering | Normalization | Module-tree clones | Canonical renders |
|---|---:|---|---:|---:|---:|---:|
| `wide` | 419,214 | `fnv1a64:6e885e896bc3a5dc` | 1 | 1 | 0 | 1 |
| `deep` | 247,648 | `fnv1a64:7e9967fbf5cb3d59` | 1 | 1 | 0 | 1 |
| `dense` | 3,674 | `fnv1a64:78a8e6e5de4fc149` | 1 | 1 | 0 | 1 |
| `incremental` | 321,216 | `fnv1a64:ffa1f40131fa2927` | 1 | 1 | 0 | 1 |
| `adaptive` | 69,716 | `fnv1a64:2075a802804f04bd` | 0 | 1 | 1 | 2 |
| `numpy` | 13,114,958 | `fnv1a64:1287bfa540376e3c` | 0 | 1 | 1 | 2 |

Elapsed time and peak-RSS delta remain printed and parsed as useful environment evidence, but are
intentionally not exact assertions because scheduler and allocator behavior are not deterministic.
