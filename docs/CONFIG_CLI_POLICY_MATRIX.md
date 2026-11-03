<!-- policy-matrix: format=markdown-table; row-identity=Index; one-control-per-row=true -->

# Configuration, CLI, Macro, and Consumer Policy Matrix

This is the indexed policy source for the public `Config` fields, the CLI, the
procedural macro, names that generated code requires from its consumer, and
workspace-internal controls that are published but unsupported for consumers.
Each row has one control and one exact behavior statement. `Source-mode applicability` is `live`, `external-ir`, `both`, or `n/a`; `none` is an
explicit empty conflict or dependency entry.

## Indexed policy rows

| Index | Kind | Control | Aliases | Behavior | Owner | Default | Source-mode applicability | Conflicts | Generated consumer dependency |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| CFG-001 | config-field | `Config::traverse_submodules` | none | Recursively include nested submodules; false limits processing to the root level. | `pyo3_bindgen_engine::Config` | `true` | both | none | none |
| CFG-002 | config-field | `Config::generate_preludes` | none | Emit aliases from Python `__all__` or `SchemaIr::prelude`. | `pyo3_bindgen_engine::Config` | `true` | both | none | none |
| CFG-003 | config-field | `Config::generate_imports` | none | Emit resolvable import aliases needed by bindings. | `pyo3_bindgen_engine::Config` | `true` | both | none | none |
| CFG-004 | config-field | `Config::generate_classes` | none | Emit ordinary class bindings. | `pyo3_bindgen_engine::Config` | `true` | both | none | none |
| CFG-005 | config-field | `Config::generate_enums` | none | Emit enum bindings. | `pyo3_bindgen_engine::Config` | `true` | both | none; fallback policies have no effect when disabled | none |
| CFG-006 | config-field | `Config::enum_raw_fallback_paths` | none | Emit an owning wrapper for each exact listed enum path instead of a Rust mirror. | `pyo3_bindgen_engine::Config` | empty vector | live | none | none |
| CFG-007 | config-field | `Config::enum_ir_class_fallback` | none | Wrap enums that cannot be Rust mirrors. | `pyo3_bindgen_engine::Config` | `false` | external-ir | none; independent of `Config::lenient_external_ir` | none |
| CFG-008 | config-field | `Config::enum_ir_string_backed` | none | Convert mirror enums through member strings instead of importing Python enum classes. | `pyo3_bindgen_engine::Config` | `false` | external-ir | none; ORed with `EnumIr::string_backed` | none |
| CFG-009 | config-field | `Config::generate_type_vars` | none | Emit type-variable declarations. | `pyo3_bindgen_engine::Config` | `true` | both | none | none |
| CFG-010 | config-field | `Config::generate_functions` | none | Emit module functions and class methods. | `pyo3_bindgen_engine::Config` | `true` | both | none | none |
| CFG-011 | config-field | `Config::generate_properties` | none | Emit module and class properties. | `pyo3_bindgen_engine::Config` | `true` | both | none | none |
| CFG-012 | config-field | `Config::generate_docs` | none | Copy Python or IR docstrings into Rust docs; see the [lowering contract](EXTERNAL_IR_LOWERING_CONTRACT.md#generated-attributes-and-lifetimes) for fencing. Capture uses `--no-docstrings`; replay controls Rust docs separately. | `pyo3_bindgen_engine::Config` | `true` | both | none | none |
| CFG-013 | config-field | `Config::generate_provenance` | none | Embed generated module provenance. | `pyo3_bindgen_engine::Config` | `true` | both | none | none |
| CFG-014 | config-field | `Config::blocklist_names` | none | Skip live attributes with an exact listed name. | `pyo3_bindgen_engine::Config` | `[`builtins`, `testing`, `tests`, `test`]` | live | none | none |
| CFG-015 | config-field | `Config::include_private` | none | Include private names and defining-module segments, except top-level `typing` or `__future__` attributes; package modules such as `numpy.typing` remain eligible. | `pyo3_bindgen_engine::Config` | `false` | live | none | none |
| CFG-016 | config-field | `Config::deduplicate_inherited_members` | none | Live mode uses method-trait inheritance when true, or the legacy flat interface without ancestor-trait guarantees when false. | `pyo3_bindgen_engine::Config` | `true` | both | none; external IR ignores the field and always deduplicates | none |
| CFG-017 | config-field | `Config::generate_inherent_forwarders` | none | Emit inherent `pub fn` forwarders for callable members. Flat live classes are unaffected. | `pyo3_bindgen_engine::Config` | `true` | both | none; effective only for a deduplicated object model | none |
| CFG-018 | config-field | `Config::lenient_external_ir` | none | Accept flag/open enums lacking `plain_mirror` as plain mirrors with those semantics dropped. | `pyo3_bindgen_engine::Config` | `false` | external-ir | none; independent of `Config::enum_ir_class_fallback` | none |
| CFG-019 | config-field | `Config::generate_dependencies` | none | Best-effort import discovery; record and skip unavailable dependencies. | `pyo3_bindgen_engine::Config` | `false` | live | none | none |
| CFG-020 | config-field | `Config::strict_completeness` | none | Fail if submodule or dependency discovery is incomplete. | `pyo3_bindgen_engine::Config` | `false` | live | none | none |
| CFG-021 | config-field | `Config::suppress_python_stdout` | none | Suppress Python stdout during generation-owned execution. | `pyo3_bindgen_engine::Config` | `true` | live | none; ignored by external IR | none |
| CFG-022 | config-field | `Config::suppress_python_stderr` | none | Suppress Python stderr during generation-owned execution. | `pyo3_bindgen_engine::Config` | `true` | live | none; ignored by external IR | none |
| CLI-001 | cli-flag | `--module-name` | `-m` | Read one or more Python modules. | `pyo3_bindgen_cli::args::Args` | required unless `--ir` | live | `--ir`, `--lenient-ir`, `--enum-class-fallback`, `--enum-string-backed` | none |
| CLI-002 | cli-flag | `--ir` | none | Read and validate JSON `SchemaIr`; generate without executing Python. | `pyo3_bindgen_cli::args::Args` | absent | external-ir | `--module-name`, `--include-private`, `--blocklist-name`, `--no-deduplicate-inherited-members`, `--strict-completeness` | none |
| CLI-003 | cli-flag | `--output` | `-o` | Publish bindings to this file. Reject literal `-` for this and every file-path argument: `--ir`, `--output-dir`, `--report`, `--analysis`, `--semantic-manifest`, capture `--output`, stub `--source-root` and `--output`, and `compare` operands. No stdin or stdout alias. | `pyo3_bindgen_cli::args::Args` | absent; stdout | both | `--output-dir` | none |
| CLI-004 | cli-flag | `--output-dir` | none | Write `bindings.rs` under this directory. | `pyo3_bindgen_cli::args::Args` | absent | both | `--output` | none |
| CLI-005 | cli-flag | `--report` | none | Write the JSON report with diagnostics and delivery state. | `pyo3_bindgen_cli::args::Args` | absent | both | none | none |
| CLI-006 | cli-flag | `--check` | none | Compare generated bytes with existing output; fail on drift. | `pyo3_bindgen_cli::args::Args` | `false` | both | semantic requirement after parsing: `--output` or `--output-dir` | none |
| CLI-007 | cli-flag | `--deny-warnings` | none | Reject publication if generation emits any warning. | `pyo3_bindgen_cli::args::Args` | `false` | both | none; can combine with `--warning-budget` | none |
| CLI-008 | cli-flag | `--warning-budget` | none | Reject publication when warnings exceed this nonnegative budget. | `pyo3_bindgen_cli::args::Args` | absent | both | none; can combine with `--deny-warnings` | none |
| CLI-009 | cli-flag | `--include-private` | none | Include private names. | `pyo3_bindgen_cli::args::Args` | `false` | live | `--ir` | none |
| CLI-010 | cli-flag | `--no-traverse-submodules` | none | Disable recursive submodule traversal. | `pyo3_bindgen_cli::args::Args` | `false` | both | none | none |
| CLI-011 | cli-flag | `--blocklist-name` | none | Replace the exact-name blocklist. | `pyo3_bindgen_cli::args::Args` | absent; Config default list retained | live | `--ir` | none |
| CLI-012 | cli-flag | `--no-deduplicate-inherited-members` | none | Disable inherited-member deduplication. | `pyo3_bindgen_cli::args::Args` | `false` | live | `--ir` | none |
| CLI-013 | cli-flag | `--no-inherent-forwarders` | none | Omit inherent forwarders from the deduplicated object model. | `pyo3_bindgen_cli::args::Args` | `false` | both | none; flat live classes are unaffected | none |
| CLI-014 | cli-flag | `--lenient-ir` | none | Accept lossy plain mirrors for flag/open enums. | `pyo3_bindgen_cli::args::Args` | `false` | external-ir | `--module-name` | none |
| CLI-015 | cli-flag | `--enum-class-fallback` | none | Wrap unrepresentable enums as owning Python objects. | `pyo3_bindgen_cli::args::Args` | `false` | external-ir | `--module-name` | none |
| CLI-016 | cli-flag | `--enum-string-backed` | none | Convert mirror enums through member strings. | `pyo3_bindgen_cli::args::Args` | `false` | external-ir | `--module-name` | none |
| CLI-017 | cli-flag | `--max-ir-bytes` | none | With `--ir`, reject oversized raw bytes before parsing; for live input, accept but ignore the value. | `pyo3_bindgen_cli::args::CliArgs` | `67108864` | external-ir | none | none |
| CLI-018 | cli-flag | `--strict-completeness` | none | Reject incomplete submodule/dependency discovery before publication. | `pyo3_bindgen_cli::args::CliArgs` | `false` | live | `--ir` | none |
| CLI-019 | cli-flag | `--help` | `-h` | Print usage and exit 0 without generation. With only `name-plan --help`, describe the JSON protocol without reading stdin; other subcommand help also avoids stdin. If stdout fails, exit 3 with `ERROR[output_publication_uncertain]`; a prefix may be visible. | `pyo3_bindgen_cli::main` | n/a; display action | both | none | none |
| CLI-020 | cli-flag | `--version` | `-V` | Print package version and exit 0; stdout failure exits 3 with `ERROR[output_publication_uncertain]`, possibly after a visible prefix. | `pyo3_bindgen_cli::main` | n/a; display action | both | none | none |
| CLI-021 | cli-flag | `--write-if-changed` | none | Under publication locks, retain identical output after synchronization; otherwise replace atomically. Reports deliver independently. | `pyo3_bindgen_cli::args::CliArgs` | `false` | both | `--check`; file output required | none |
| CLI-022 | cli-flag | `--analysis` | none | Write the size-limited analysis document here. Stdout remains Rust only. | `pyo3_bindgen_cli::args::CliArgs` | absent | both | none; check mode also requires a Rust output target | none |
| CLI-023 | cli-flag | `--max-analysis-bytes` | none | Inclusive serialized-byte cap, including final newline, checked before primary publication. | `pyo3_bindgen_cli::args::CliArgs` | `67108864` when analysis is requested | both | none; requires `--analysis` | none |
| CLI-024 | cli-flag | `--precision-budget` | none | Inclusive maximum for canonical positions with selected reasons; zero permits none. Analysis file optional. | `pyo3_bindgen_cli::args::CliArgs` | absent | both | none | none |
| CLI-025 | cli-flag | `--precision-reason` | none | Replace default fallback reasons with repeated exact codes; may select `explicit_any`. | `pyo3_bindgen_cli::args::CliArgs` | all fallback reasons; excludes explicit_any | both | none; requires `--precision-budget` | none |
| CLI-026 | cli-flag | `--precision-symbol` | none | Filter policy and explanations by repeated canonical symbols, descendants, or all; each pattern must match. | `pyo3_bindgen_cli::args::CliArgs` | all canonical positions | both | none; requires `--precision-budget` | none |
| CLI-027 | cli-flag | `--call-builders` | none | Add attachment-bound builders for optional arguments; keep ordinary callable signatures. | `pyo3_bindgen_cli::args::CliArgs` | `false` | both | none | none |
| CLI-028 | cli-flag | `--root` | none | Select repeated exact qualified roots after full acquisition; retain structural dependencies and reject missing or disabled roots. | `pyo3_bindgen_cli::args::CliArgs` | absent; full generation | both | none | none |
| CLI-029 | cli-flag | `--referenced-types` | none | `include` retains optional local types; `dynamic` explains fallback for omitted targets. | `pyo3_bindgen_cli::args::CliArgs` | `include` with roots | both | none; requires `--root` | none |
| CLI-030 | cli-flag | `--semantic-manifest` | none | Write a size-limited manifest with selected Rust and optional analysis. | `pyo3_bindgen_cli::args::CliArgs` | absent | both | none; requires `--root` | none |
| CLI-031 | cli-flag | `--explicit-none` | none | Map explicitly declared Python None to checked Rust unit while preserving absent annotations as dynamic. | `pyo3_bindgen_cli::args::CliArgs` | `false` | both | none | none |
| CLI-032 | cli-flag | `--typed-numpy` | none | Map statically declared supported NumPy dtype/rank to typed bound array handles. The flag exists only when the CLI is built with its `numpy` feature; other builds omit it from help and reject it as an unknown argument (exit 2). | `pyo3_bindgen_cli::args::CliArgs` | `false` | both | none | none |
| CLI-033 | cli-flag | `--literal-unions` | none | Map supported finite scalar literals and size-limited unions with checked conversion and explained fallback. | `pyo3_bindgen_cli::args::CliArgs` | `false` | both | none | none |
| CLI-034 | cli-flag | `--overloads` | none | Emit explicitly named correlated overload entry points from retained live or external metadata. | `pyo3_bindgen_cli::args::CliArgs` | `false` | both | none | none |
| CLI-035 | cli-flag | `--async-adapters` | none | Add typed Task helpers for retained coroutine metadata using an explicit caller-owned running event loop. | `pyo3_bindgen_cli::args::CliArgs` | `false` | both | none | none |
| CLI-036 | cli-flag | `--flag-enum-values` | none | Map supported flag values from retained live or enum-value metadata. | `pyo3_bindgen_cli::args::CliArgs` | `false` | both | none | none |
| CLI-037 | cli-flag | `--open-enum-values` | none | Map supported open integer or string enum values with checked conversion. | `pyo3_bindgen_cli::args::CliArgs` | `false` | both | none | none |
| CLI-038 | cli-flag | `--enum-alias-identity` | none | Resolve imported enum lookup names to their canonical definition before mapping containers and selection. | `pyo3_bindgen_cli::args::CliArgs` | `false` | both | none | none |
| CLI-039 | cli-flag | `--nested-classes` | none | Preserve nested Python owners and emit wrappers in a companion Rust namespace. | `pyo3_bindgen_cli::args::CliArgs` | `false` | both | none | none |
| MACRO-001 | macro-policy | `feature:macros` | none | When enabled, re-export `import_python!` from the facade; the feature does not expose any `Config` controls through the macro. | `pyo3_bindgen::Cargo.toml` | disabled | n/a | none | none |
| MACRO-002 | macro-policy | `import_python!("module")` | none | Accept exactly one string literal and introspect that module at compile time with `Codegen::default`; this executes trusted Python imports and introspection with compiler-process privileges, so use it only for trusted environments; failures become a call-site `compile_error!`, and the invocation has no external-IR mode or Config override. Cargo reruns the expansion when an imported `.py` file of the requested top-level package or the compile-time `PYTHONPATH`/`PYTHONHOME` changes; other inputs are untracked. With `PYO3_BUILD_EXTENSION_MODULE` set, even to an empty value, the macro reports a call-site `compile_error!`. | `pyo3_bindgen_macros::import_python` | not invoked | live | requires `feature:macros` | generated output still requires the consumer dependency rows below |
| DEP-001 | consumer-dependency | `generated ::pyo3` | none | Generated bindings always reference the consumer's `pyo3` crate directly, so the consumer declares the compatible `pyo3` dependency itself. | `pyo3_bindgen_engine::syntax` | required | both | none | `pyo3 = "0.30"` directly in the consumer |
| DEP-002 | consumer-dependency | `feature:numpy -> ::numpy::PyUntypedArray` | none | With generator feature `numpy`, map unknown-dtype `numpy.ndarray` annotations to `::numpy::PyUntypedArray`. | `pyo3_bindgen_engine::typing::into_rs` | feature disabled | both | none | `numpy = "0.30"` directly in the consumer |
| DEP-003 | consumer-dependency | `feature:num-complex -> ::num_complex::Complex64` | none | With generator feature `num-complex`, map Python `complex` annotations to `::num_complex::Complex64`. | `pyo3_bindgen_engine::typing::into_rs` | feature disabled | both | none | `num-complex = "0.4"` directly in the consumer and PyO3 feature `num-complex` |
| INT-001 | workspace-internal | `feature:__internal-test-hooks` | none | Workspace-internal only, and unsupported for consumers; the leading underscores follow the Cargo convention for a private feature: it exposes publication fault injection and the lock-owner counter, so enabling it lets a caller fail the next real publication on its thread. A default build compiles neither the hooks nor their state. The CLI requests it through a dev-dependency on the facade, which keeps it out of the binary the CLI publishes. | `pyo3_bindgen_engine::publication`; re-exported by `pyo3_bindgen` | feature disabled | both | none | none; never enable it in a consumer |

## Symbol selection and semantic manifest

The engine and facade expose `selection::SelectionOptions::new(roots)` and
`ReferencedTypes::{Include, Dynamic}`. `with_referenced_types(policy)` replaces the
inclusion default; `roots()` and `referenced_types()` inspect the requested values.
`Codegen::with_selection(options)` must precede **all** source registration,
including external IR. Replacing options before registration is allowed; late
activation fails. `capture()` rejects configured selection before acquisition,
because capture retains the acquired interface rather than applying selection.
Root validation and metering occur during terminal generation.
The process CLI uses repeatable `--root` and `--referenced-types include|dynamic`.
Macros always generate the full surface.

Roots are exact qualified Python lookup names. Duplicates and permutations have
the same canonical selection identity. An explicitly empty set is an error;
absence of selection options keeps full generation. Supported roots are modules,
classes, functions, methods, properties, resolvable in-tree aliases and enums.
Type variables are not valid roots, but can be retained through aliases or modules.
A module/class requests its available surface under configuration; properties and
enums are atomic. Constructors/callable objects use `__init__` and
`__call__`. Wildcards, Rust `new`/`call`, builder helpers and individual enum members
are not independent roots. Missing, disabled, unsupported and unacquired roots or
required dependencies fail; missing refers to the acquired inventory.

Owners, ancestors, exports, alias targets and required own shadows remain in the
closure. Inclusion follows local type dependencies retained by the actual lowering.
Dynamic policy preserves already-retained targets and explains omitted/disabled
local targets; it cannot replace required structural dependencies. Configuration
always governs availability. Selection follows full acquisition and validation;
it does not avoid live imports, suppress omitted-source diagnostics or prove
complete discovery. External IR does not initialize or execute Python.
Unproven named live property-accessor scopes fail explicitly. The selected projection
preserves original declaring scopes and actual dispatch. Full namespaces still reserve
names. Generation emits one normalized model; model values `single`, `deduplicated`,
and `flat` remain in existing analysis and semantic wire contracts.

All generation, build, analysis and precision terminals honor selection.
`generate_artifact_with_selection()` and its `_detailed()` variant additionally
return `SelectedArtifact`, with `generated()`, `manifest()`, `manifest_artifact()`
and consuming `into_parts()`. They require prior selection activation and return
no files. The detailed failure retains operation correlation through
`GeneratedArtifactFailure`. `SemanticManifest` has stable summary accessors;
complete semantic data is in its JSON artifact. Both result types have private fields.

The closed [semantic-manifest schema](../schemas/semantic_manifest.json)
defines the wire format. `generator_version` identifies the writer. Key fields:

- `requested` holds canonical roots, referenced-type policy, canonical `Config`,
  and call-builder policy. Resource and delivery limits are not identity.
- `source` hashes the complete acquired input, `operation_id` is the operation identity,
  and `rust` identifies exact Rust bytes.
- `interfaces` records actual Rust paths, signatures (lifetimes, generics, and
  where clauses), visibility, and trait/inherent exposure. It excludes function
  bodies and keeps docs separate from signatures.
- Callable `parameters` describes the ordinary signature. Correlated overloads
  remain in overload records and type positions.
- Python-facing records retain declared and actual Rust exposure. Unknown source
  facts are `null`. Generated support aliases lack Python identity.
- `selection` causes use `(symbol, extent)` keys. Roots have null predecessors.
  dependencies record predecessor symbol and extent.
- `precision` counts each canonical position once. Aliases and repeated or inherited
  Rust exposure do not multiply counts. Parameters, returns, and accessors stay
  distinct.

Serialization produces compact UTF-8 JSON without a newline, capped at 64 MiB
inclusive and independently of Rust output size. It checks the cap before growth
and shares generation wall/RSS budgets. Oversize output is a generation error.
Wall/RSS failures keep their resource error. Fields follow the DTO. Roots
and set-like values are sorted, while parameter order, MRO, and positional fields
retain their meaning. Generator-version or adaptive-winner changes alone do not break
interface compatibility.

Selection alone uses the analysis/selection operation ID seed with the `op:` prefix.
Selection causes and counts appear only in the semantic manifest, not the analysis
document. The result stays in memory. Coordinated delivery is described below.

### Coordinated semantic-manifest delivery

`Codegen::generate_artifact_with_selection_output(SelectionOutputOptions)` returns
one checked `SelectionOutput`: the selected Rust/manifest pair, optional observed
analysis and precision assessment, and optional analysis bytes. Selection must
already be active. `with_analysis(AnalysisOutputOptions)` requests analysis;
`with_precision(PrecisionPolicy)` applies policy even without analysis and takes
precedence over a policy nested in analysis options. All generation, precision and
serialization checks finish before a publishable bundle exists. The typed failure
retains the operation report and generation, precision or analysis-cap cause.

The closed [semantic-manifest schema](../schemas/semantic_manifest.json)
requires `producer`: `status`, `source_complete`, `representation_complete` and
`schema_sha256`. Default status is `not_supplied`; `absent`, `invalid` and
`schema_mismatch` also have three null facts. `ProducerAssessment::recognized`
requires a lowercase 64-digit SHA-256 and two booleans, after callers validate the
metadata shape and schema association. These claims are advisory, not authenticated.
The CLI validates capture and stub metadata separately. A recognized stub
`complete` claim supplies both booleans; `false` makes both incomplete. When both
producer manifests are recognized, schema-associated booleans combine with AND.
Each recognized manifest keeps its claims; invalid status from the
other stays in its diagnostics. Unchecked metadata never supplies completeness.
Without recognized metadata, capture status takes precedence; otherwise stub status
applies. An absent stub keeps capture-only behavior. `acquisition.complete` and
`complete()` describe only acquisition/generation of the supplied graph; successful
IR generation proves neither assessment. Producer claims do not change Rust,
analysis bytes, operation identity or policy. The 64 MiB cap and operation
wall/RSS budget also apply.

`publication::Request::with_semantic_manifest(path)` creates `SemanticRequest`;
its optional `with_analysis(path)` requests both sidecars. `SemanticSession` accepts
only the checked bundle with matching requested analysis presence. The engine
snapshots IR, Rust, report, analysis and semantic paths together, rejects every
pairwise alias and final symlink write destination, locks the complete set in order
and revalidates it before each operation. IR input symlinks retain the ordinary
input policy: their canonical target and file identity are pinned and revalidated,
including the identity of the opened file. Delivery proceeds through Rust, semantic manifest, optional analysis,
then report; a failure stops subsequent generated-artifact writes. Recovery reports
retain complete-set safety checks. There is no multi-file rollback.

`SemanticOutcome` and `CliOutcome` retain both sidecar receipts. Semantic failures
use `semantic_manifest_check_failed`, `semantic_manifest_write_failed`,
`semantic_manifest_publication_uncertain` or `semantic_manifest_durability_failed`.
Legacy conversion preserves exit class, operation identity, Rust/report state and
ordered failures while mapping sidecar codes to legacy output codes and omitting
the extra receipts. Successful earlier delivery followed by failure is exit 3.

The process flag `--semantic-manifest PATH` requires `--root`, accepts optional
`--analysis` and precision controls, and leaves stdout as Rust only. With `--check`,
all requested generated files must be current and policy-accepted before any gets
a verified receipt. `semantic_manifest_drift` identifies unequal manifest bytes.
No generated file is written in check mode; the report remains independent.
`--write-if-changed` retains equal Rust and still delivers the requested sidecars.

### Semantic comparison

The engine/facade `comparison` module exposes `Manifest::from_slice`,
`ComparisonOptions`, `compare`, private-field `Comparison`/`Change` results, and
`FailurePolicy`. It does not initialize Python. Its closed reader validates required
nullable fields, vocabulary, digests, precision counts, and unique identities.
Duplicate JSON keys fail. Identical split `impl` headers
combine. Different headers stay separate. Set-valued policies ignore order, while
parameter, field, and inheritance order matters.

Inputs must agree on manifest/selection/lowering versions, requested roots,
reference policy, complete configuration, builders, effective features and source
kind. Explicit incomplete acquisition or recognized incomplete producer assessments
fail. Unknown producer status is retained in result scope; no producer claim is
authenticated. Generator versions and adaptive winners are informational changes.
Hashes identify inputs and never substitute for comparing the actual interface.

Each change separately classifies Rust source and Python calling impact as `none`,
`compatible`, `review` or `breaking`. Categories distinguish additions, removals,
renames backed by stable Python identity, signatures/types/layout, trait/inherent
availability, wrapper inheritance, property access, enum values/representation,
default presence, required/optional arguments, builders, selection precision and
documentation. Closed-enum growth affects exhaustive matches. Default removal is
a Python requirement change even when the direct Rust signature stays the same;
builder requirements also affect Rust. Uncertain effects require review. The
observable scope excludes function bodies and Python runtime equivalence.
Callable signatures that differ only by elidable lifetime parameters, such as
`fn f<'py>(py: Python<'py>)` and `fn f(py: Python<'_>)`, declare the same
late-bound lifetime and compare equal. A lifetime parameter is elidable when it
has no bounds and appears exactly once, in a parameter type.

Changing a positional-only parameter to positional-or-keyword broadens Python
calls compatibly when the old signature has no `**kwargs` parameter. If the old
signature accepts `**kwargs`, a formerly accepted keyword may instead duplicate
the positional binding, so this transition remains breaking. The generated Rust
builder interface is unchanged by this kind transition alone. Other simultaneous
changes retain their separate impacts, reverse narrowing remains breaking, and
uncertain Python effects still require review.

`pyo3_bindgen compare OLD NEW` reads two regular files and writes a human report to
stdout. `--format json` selects the closed [comparison schema](../schemas/semantic_comparison.json).
The opener rejects final symlinks, directories and FIFOs. The command accepts no
generation flags or output paths and never changes its inputs. Human output escapes
paths and values from the documents. Argument and formatting errors go to stderr as
one escaped `ERROR[code]: ...` line. Stdout contains only the human report or JSON,
including JSON errors.

`--fail-on breaking` (default) rejects either breaking axis; `review` also rejects
review concerns, `any` rejects every recorded change, and `none` permits valid
changes. Exit codes: 0 accepted, 1 rejected by policy, 2 invalid arguments or
invalid/incompatible/incomplete/resource-limited input, 3 failed output delivery
with a possible visible prefix. Input errors never become success under `none`.
JSON errors have `status: invalid` and a stable `comparison_*` code; valid results
include input identities, producer statuses and changes ordered by path/category/detail.

Inclusive defaults are 64 MiB per input, one million JSON nodes per input including
object keys, 100,000 changes, and 64 MiB output including its newline. Options and
CLI `--max-input-bytes`, `--max-nodes`, `--max-changes`, `--max-output-bytes` may lower
these caps. Engine options clamp larger limits; CLI rejects them. JSON nesting stays
within serde_json's bounded parser. `compare()` preflights only the Breaking-policy
JSON rendering; each renderer (JSON under either policy, and human) enforces the
output cap itself, so a successful comparison does not imply that every rendering
fits. Output is fully bounded before stdout delivery;
if even an error document exceeds the cap, stderr carries `comparison_output_limit`
and stdout remains empty.

### Type-family semantic manifests

Any type-family opt-in adds optional content to the semantic manifest
(`schemas/semantic_manifest.json`). `requested.type_families` uses the sorted family
registry from the analysis document. The manifest always includes producer assessment;
unknown facts are explicit. In-memory results and coordinated delivery keep the same
format when delivery facts are added. Without an enabled family,
`requested.type_families` is absent.

Semantic comparison requires matching policies. It refuses comparisons across unequal
family registries as `comparison_incompatible`. Comparison results use the
`schemas/semantic_comparison.json` format. Invalid
requests produce an error document, which has no manifest identities.

## Static stub command

With Cargo feature `stubs`, `pyo3_bindgen stub` creates an IR envelope from
`.pyi` files without running Python. It requires repeated `--source-root` and
`--module-name`, plus `--python-version MAJOR.MINOR` and `--platform`.
`--allow-partial` keeps representable declarations with producer diagnostics.
Malformed syntax, ambiguous source identities and resource failures still reject it.

The command accepts `--max-files`, `--max-file-bytes`, `--max-total-bytes`,
`--max-syntax-nodes`, and `--max-nesting`; defaults and measurement boundaries are
defined in [resource budgets](RESOURCE_BUDGETS.md#static-stub-acquisition).
`--output` (`-o`) selects a file instead of stdout. `--check` and
`--write-if-changed` are mutually exclusive and require `--output`; they reuse
the facade's publication sessions and ordinary delivery exit classes. Clap
argument failures return 2, producer failures return 1, and uncertain output
delivery returns 3. Unsupported producer facts and replay warnings follow the
[stub producer contract](PRODUCER_SUPPORT.md#static-stubs) and
[IR metadata contract](EXTERNAL_IR_LOWERING_CONTRACT.md#stub-manifest).

Root `--help` lists `stub` in every build. A build without the feature marks it
as requiring `stubs` and rejects any `stub` command line, including `--help`, with
exit 2 and one `ERROR[invalid_arguments]` line naming the missing feature.

## Optional type families

Family options default off. Any enabled family changes operation identity and adds
optional content to the analysis document. The
[analysis file contract](#analysis-file-serialization-contract) defines its wire
format. Family records and locations count against the analysis model budget.
Each `rust_locations` list sorts and deduplicates emitted locations containing
`bound_symbol`, `rust_module`, `scope`, and Rust `member`.

Observation-dependent options must be enabled before live source registration.
Reapplying unchanged `GenerationOptions` after registration is allowed; enabling
an observation-dependent option only after registration remains an error.

Only an explicit `None` declaration maps to Rust unit. A unit argument passes
Python `None`; a declared-`None` result succeeds only when the actual result is
Python `None`, otherwise returning `PyTypeError`. This check applies to ordinary
calls, builders, properties, and forwarded calls. Absent or unknown annotations
retain their dynamic handle. Existing `Optional[T]` semantics remain unchanged;
container occurrences of explicit `None` must use conversions that preserve and
check Python `None`, never unchecked unit extraction. Unsupported positions retain
an explained fallback. Generated Rust continues to depend only on the existing
runtime dependencies.

Enabled type families participate in operation identity and observed analysis.
Successful explicit-`None` lowering reports `mapped`; disabled explicit `None`
retains `none_dynamic`, while absent annotations retain `missing_annotation`.
Observation collection is internal to this policy and does not enable unrelated
capture behavior or alter default generation.

`with_literal_unions(true)` independently enables finite scalar mappings under
family contract `literal_unions: 1`. Supported literals are exact Python strings,
signed 64-bit integers, and booleans. Supported union branches are these literal
sets and the broad `str`, `int`, and `bool` types; existing optional wrapping may
add `None`. Normalize and deduplicate by Python type and value, so `True` and `1`
remain distinct. Exact runtime type checks prevent Python's bool-as-int subtype
relation from choosing an integer branch. Overlapping literal/broad branches
and unsupported types retain a dynamic mapping with an ambiguity or unsupported
mapping explanation; generation never guesses the caller's intended branch.
Literal arguments are values, not type expressions; a string such as `"don't"` remains a
literal string and is not parsed as an annotation name.

Each supported normalized mapping has a deterministic generated enum with
conversion in both directions. Literal variants admit only their fixed values;
invalid Python values return `PyTypeError`. Broad string payloads own their Rust
strings. Helpers share the candidate's ordinary-name reservations, are reused
for equal mappings within each emitted Rust module namespace, and participate in
generated-size accounting. Class methods share their module's helpers. An annotation
is eligible only with at most eight normalized union branches and 32 distinct
literal values; larger forms retain an explained dynamic mapping. Disabled
generation keeps the existing parsed model, bytes, and identities unchanged.

Static parsing also accepts the tuple-wrapped subscript arguments that Python
3.8 stores for postponed annotations, such as `Literal[('red', 'blue')]` and
`Union[(str, int)]`. These retain the same scalar branches as the equivalent
ordinary spellings without evaluating annotation text. Nested tuple values,
calls, and other unsupported scalar expressions remain explained fallbacks;
the existing depth and value limits still apply.

Runtime fallback classification recognizes genuine `typing.Literal` and
`typing.Union` origins across supported interpreter alias classes. Unsupported
runtime scalar values retain an explained fallback without calling their
formatting hooks. Capture reports representation loss when the observed value
cannot be retained; an already available annotation string remains eligible for
lossless opaque capture even when its mapping is unsupported.

`with_typed_numpy(true)` enables family `numpy_dtype_rank: 1` when the generator's
existing `numpy` Cargo feature is enabled. It recognizes statically declared
`numpy.ndarray[Shape, numpy.dtype[Scalar]]` annotations with a fixed tuple rank
from zero through six and scalar `bool_`, signed/unsigned 8/16/32/64-bit integers,
or `float32`/`float64`. Shape tuple entries may be `int` or finite integer literal
dimensions; an ellipsis or unknown shape leaves rank unknown. `NDArray[Scalar]`
alone does not declare a rank and keeps the existing untyped mapping. Local types
retain precedence over external NumPy names.

Known dtype/rank maps to `Bound<'py, numpy::PyArrayN<T>>` for results and a borrowed
bound handle for direct parameters. Extraction checks actual dtype and rank;
contiguous, Fortran-order, and strided arrays remain eligible. This mapping retains
Python ownership and exposes no Rust element borrow or mutability guarantee.
Wrong dtype or rank returns the dependency's normal Python conversion error.
Unknown/unsupported facts keep the existing untyped or feature-disabled fallback
and its analysis explanation. IR uses its existing annotation string fields;
live observations normalize the same declaration without reading array values.

`with_overloads(true)` enables family `overloads: 1`. Each retained signature has
one explicitly named entry point, allocated from `NAME_overload_1` in source
signature order after ordinary names have been reserved. No runtime dispatcher
or merged union chooses an overload. Existing live ordinary entries remain
available; stub-only overload groups need no invented ordinary signature. Optional
builders use the same correlated signature as their entry point. Method metadata
must state the existing IR callable kind; receiver spelling alone never determines
instance, class, or static dispatch. Live overload inspection is requested before
acquisition and uses available `typing.get_overloads` or `typing_extensions`
metadata without evaluating annotation strings. Unavailable inspection retains
the ordinary callable with an explicit explanation.
The generated Rust identifier for each overload entry point follows the same `rust_ident`
normalization and collision planning as ordinary generated members, including when its Python
attribute name contains punctuation such as `-`.
On Python 3.14, deferred overload declarations retain STRING introspection.
For an exact Python function whose `__annotate__` is `None`, the collector may
retain its already materialized annotation values instead of accepting formatted
object representations as source text. It never reads deferred `__annotations__`
to obtain values or changes the function's annotation state.

With overloads enabled, analysis type positions retain the signature ordinal, so equal parameter
shapes with different return types remain distinct. Defaults are represented only
by `has_default`, never by serialized values.

When the family is enabled, the document includes an `overloads` array, sorted by
canonical `symbol` and `symbol_kind`. Each group has those two fields and
`signatures` in source order. A signature records its one-based `ordinal`, ordered
`parameters`, nullable `return_annotation`, and sorted, deduplicated
`rust_locations`. Each parameter records `name`, lower-snake-case IR parameter
`kind`, nullable `annotation`, and `has_default`; absent declarations become null,
while explicit `Any` remains a declaration. Locations record `bound_symbol`,
`rust_module`, the existing Rust `scope` shape, and final `member` name. Only
actually emitted locations contribute. Overload type-position identities add
`signature_ordinal`; ordinary identities omit it. Neither added field appears
when overloads are disabled. Runtime annotation
objects and default values are never serialized through invented representations.
Groups, signatures, declarations, and locations count against the analysis model
budget.

`with_async_adapters(true)` enables family `async_tasks: 1` and keeps the raw
coroutine-returning entries. A `NAME_task` helper schedules on an explicitly
supplied caller-owned event loop and returns an attachment-bound generated Task
wrapper. Before creating a coroutine, it checks that the loop is open, running,
and identical to `asyncio.get_running_loop()` on the calling thread. Scheduling
failure attempts to close the newly created coroutine and preserves the original
exception, attaching a close failure as its cause when necessary.
The wrapper exposes its actual Task, cancellation, completion state, and a typed
`result()` returning `None` while pending or `Some(value)` after success. Task
exceptions and `CancelledError` remain Python errors; an enabled explicit-`None`
result uses that family's runtime check. The caller owns awaiting, cancellation progress, retained
pending tasks, and loop shutdown. Helpers never drive or drain the loop, perform
cross-thread submission, or claim bounded cancellation. Only coroutine functions
and property getters with retained awaited-return metadata are eligible; async
generators and async setters keep their existing behavior. Constructors retain
their existing `Self`-returning ABI and have no Task helper: that ABI cannot expose
the immediate coroutine handle. Analysis or diagnostics explain this exclusion.
No Rust executor or new runtime dependency is required.

With async adapters enabled, analysis adds an `awaited_return` position for each actually emitted task
helper. Its owned mapping describes the successful value inside `Task`, using
the same annotation observation and lowering decision as runtime extraction.
The raw return/getter position keeps its existing coroutine-handle explanation.
Helper parameter locations reuse the ordinary parameter decisions; helper
locations never become locations of the raw coroutine result. This position is
absent when `async_tasks` is disabled.
Overload signatures keep their raw entries: the async metadata contract has no
signature ordinal and cannot manufacture correlated awaited results for them.

Awaited declarations acquired as runtime annotation objects use the existing
safe capture spelling rules. Unrepresentable declarations retain an explained
capture loss; they never become an absent declaration or arbitrary `repr` text.
Retained signature globals determine the declaring module when that provenance
can be proved. Inherited and wrapped callables resolve awaited type names in
that scope; placing a helper in another Rust namespace does not change it.
Inherited helpers follow the same retained inheritance winner as their raw
entry. Class methods bind the called child class; a child override keeps its own
async status and awaited declaration.
Instance helpers keep a Rust receiver first, followed by the Python token,
explicit event loop, and ordinary caller arguments. Other helpers take the token
and loop before their ordinary arguments.

`with_flag_enum_values(true)`, `with_open_enum_values(true)`, and
`with_enum_alias_identity(true)` independently enable `flag_enum_values: 1`,
`open_enum_values: 1`, and `enum_alias_identity: 1`. Rich values require validated
metadata; ordinary refusal, mirror, class-fallback, and omission policies remain
unchanged when it is absent or the option is disabled. Numeric flags retain
nonnegative `u64` values, named combinations, aliases, and unknown bits where the
Python class permits them. Conversion uses the actual Python class constructor
and checks its result; unsupported signed flags and conform/eject boundary policies
keep the existing fallback. Rust bit operations do not include complement.

For these three independent enum policies, replacing generation options after
live registration with the policy disabled clears a transient late request.
The final disabled policy needs no enum observations. A final enabled policy
set after registration still fails the timing check; acquisition is not repeated.
Nested-class policy retains its separate owner-graph restriction below.

Open integer values use `i64` or `u64`. Open string wrappers own unknown values;
named constants may retain their static string literals without allocating.
Rich wrappers expose named value constants and `from_value`/`value` accessors;
string wrappers also expose `into_value() -> String`. Checked Python conversion
uses `from_py`/`into_py` and the normal owned/borrowed PyO3 conversion traits.
Unknown domain values remain representable in Rust, while construction of a
class-backed Python enum may still fail under the runtime class's policy.
String-backed IR enum sets retain their string transport; they never become
numeric flag sets. Alias identity resolves declaring-scope lookup names to one
canonical definition before container hashability and selection decisions, so
imported or inherited aliases do not create duplicate mirrors or change owners.

When either value family is enabled, analysis includes `enum_mappings` for
enum definitions considered by the final emission candidate. Each record has
canonical `symbol`, `family` (`flag_bits`, `open_integer`, or `open_string`),
`outcome` (`mapped`, `fallback`, or `omitted`), `reason`, and sorted, deduplicated
`rust_locations`. A location contains `bound_symbol`, `rust_module`, the existing
`scope` shape, and the actual type or alias `member`. Reasons are `mapped`,
`metadata_absent`, `metadata_unavailable`, `unsupported_policy`,
`unsupported_value`, `configuration_disabled`, `class_fallback`, or
`mirror_fallback`. Omitted definitions have no invented Rust locations; rejected
or unselected candidates contribute no records. Exact member values and alias
targets remain in enum-value metadata rather than being duplicated in analysis.

When enum alias identity is enabled, a position mapping with retained enum
references adds a sorted, deduplicated `enum_references` array. Each record has
the type-component `path`, actual lookup `bound_symbol`, and canonical enum
`symbol`. These records come from finalized resolution; analysis does not resolve
annotations again. Ordinary type positions retain their existing locations and
mapping reasons. Both additions are absent when their respective policies are
disabled. Records and locations use the analysis model
budget.

`with_nested_classes(true)` enables `nested_classes: 1` before live acquisition.
Options may change before registration. Once acquisition starts with this policy,
later changes and late activation fail because the owner graph cannot be reset.
Nested classes keep canonical paths in their real `ModuleIr`. A validated owner
table allows the hierarchy without changing the IR. Rust wrappers use a public
companion namespace allocated from `__nested_classes` after ordinary names. For
`pkg.Outer.Inner`, the path is
`__nested_classes::Outer::Inner::InnerClass`, with one module per owner and a
`Class` suffix on the wrapper. Collisions are diagnosed or resolved by deterministic
allocation rules. Imports, downcasts, annotations, aliases, inheritance, and roots use
canonical owner paths and actual module-plus-attribute lookup. Inherited nested
attributes alias their defining class in Python C3 order in both modes, while a
declared child shadows an inherited one. Function-local classes remain unsupported
because their paths are not importable.

Nested static and class methods keep their descriptor roles, including explicit
`self` arguments. Only an actual instance receiver is omitted. Quoted self
annotations such as `"Inner"` and short references to declared child classes keep
the declaring nested class's identity. Module-level bindings take precedence over
these local aliases. Inherited methods and property accessors use proven declaring
identities even when child classes share a short name or flat output is requested.
Unproven sources cannot borrow a child-local alias. Class builders and async adapters
keep the wrapper's companion module in code, analysis, and selected interfaces.
Shared helper paths are relative to that module. Async result lowering completes
before new Literal helpers are emitted.

## Optional call builders

`GenerationOptions::new()` and `default()` disable call builders.
`with_call_builders(true)` enables them; `call_builders()` reads the flag.
`Codegen::with_generation_options(options)` selects this emission policy without
changing `Config` or reacquiring inputs. Reapplying the effective options after
live registration is allowed; newly enabling an observation-dependent option
after registration is an error. The engine and facade expose the same
option type; the macro cannot enable builders.

CLI `--call-builders` selects the same option for generation, analysis and
precision workflows and composes with output, check and unchanged-write policy.
Enabled bytes and identities are their own surface. External IR stays Python-free.

A generated `<member>_builder(py, required_arguments...)` returns
`PyResult<Builder<'py>>`; instance entry points also take `&self`. Typed consuming
`with_<parameter>` setters return `PyResult<Self>`, and consuming `call` returns
the callable's `PyResult<Return>`. Required keyword-only arguments are entry
arguments; defaulted and variadic arguments are setters. The names are allocated
after all ordinary names and gain deterministic numeric suffixes on collision.
Helper types use the containing module and the actual lowered types. No extra
names are reserved when disabled. Entries and helper types live beside their
generated declarations; import and prelude re-exports keep the ordinary symbol
surface. Class entry allocation reserves ordinary member names across the candidate
and shares one entry per final Rust/Python member pair, including overrides; module
entry allocation stays local. Setter names omit the parameter binding's generated
`p_` prefix. Inherent diamond builders use the nearest callable winner; trait-only
diamond calls still require explicit UFCS.

An unused setter omits that argument. Supplying Rust `None` for an Optional passes
Python `None`. Setters replace earlier supplied values. Conversions happen at entry
or setter time and can execute Python before `call`; conversion failure never
dispatches the target. Owned Python handles keep converted values and a method
receiver alive without borrowing the caller's Rust inputs. The builder stays
within its Python attachment and resolves the callable/defaults at call time.

Generated method-trait calls with a required argument lowered to argument-position
`impl Trait` have `where Self: Sized`; the same applies to a builder entry whose required
arguments include such a type. These bounds keep the containing method trait dyn-compatible, but
the sized-only methods cannot be called through `dyn`. Methods with concrete typed arguments or
lifetime-only generics remain callable through `dyn`. Optional setters live on the builder as
inherent methods, so an opaque optional type does not make the method-trait entry sized-only. The
sized-only method itself remains available on concrete wrappers.

Without nonempty `*args`, positional-only values form a contiguous prefix and
other supplied named values are passed by keyword. Nonempty `*args` require all
preceding positional slots. Omission holes and raw-kwargs collisions with supplied
named slots return `PyTypeError` before dispatch. Raw kwargs may use a
positional-only parameter's spelling. These restrictions apply only to builders,
not the ordinary direct API or dynamic escape hatch. The synthetic `**kwargs`
parameter keeps its optional-dictionary mapping: supplying its `None` value means
an empty keyword dictionary, not a named Python `None` argument.

Analysis counts canonical source positions in ordinary signatures and reuses their
lowered types. Builder storage/control methods add no positions or source
definitions. Analysis `options.call_builders` is `true` only when enabled, so
bytes and identity distinguish builder output.

## Trusted live capture

`Codegen::with_capture(capture::CaptureOptions)` must precede source registration;
the `Codegen::capture` terminal returns a checked SchemaIr plus one bounded
version-1 envelope, emitting no Rust and publishing no files. Options:
`with_allow_partial` (strict default rejects any loss), `with_max_bytes` (inclusive,
default 67,108,864), `with_distributions` and `with_provenance`. `GenerationBudget`
also applies; recorded Config is provenance, never replay configuration. Wire format:
[capture manifest](EXTERNAL_IR_LOWERING_CONTRACT.md#capture-manifest).

## Observed generation analysis

`Codegen::generate_artifact_with_analysis` and its `_detailed` variant work in both
source modes and return `analysis::AnalyzedArtifact`, whose `generated()`,
`analysis()` and `into_parts()` expose the ordinary artifact and an immutable
`GenerationAnalysis`. Terminal generation performs no extra Python introspection.
Live input registered with `deduplicate_inherited_members=false` requires
`Codegen::with_analysis` before any source registration (a late call fails) to
acquire ownership; the opt-in stores only analysis ownership, so flat Rust and
default hashes are unaffected. Default adaptive registration and external IR need
no opt-in. An unavailable owner stays unproven in `declaring_member()`; its source
position is retained conservatively instead of inferring alias equivalence.

Analysis records operation ID, selected model, effective features, canonical type
positions, contextual Rust mappings, explicit exports, and node count. Position
identity combines source symbol, member kind, and position kind. Parameter ordinals
include removed Python receivers. Synthetic wildcards have a distinct final-slot
identity. Inheritance uses the observed declaring owner, preserving overrides.
Positions may have multiple Rust locations and bound contexts. Export edges use
final absolute Rust paths and are not recursively expanded, including aliases.

Coverage includes emitted callable parameters/results, getter results, setter
values/unit results, and dynamic type aliases; constructors explain their `Self`
result. Python tokens, receivers, lifetimes, `PyResult` shells, wrapper storage,
conversion/helper methods, support traits, suppressed members and other non-emitted
source members contribute no positions. Explanations describe generated
conversions, not enforcement of all Python runtime constraints.

Each contextual mapping retains owned, parameter and emitted Rust type spellings,
Rust module and locations, direct annotation status and effective type origin.
Class-declaration and getter fallback preserve both the direct input and the
observation used; runtime objects have no invented repr. Parser causes
(`explicit_any`, `mapping`, `sequence`, `iterable`, `iterator`, `callable`,
`forbidden_name`) apply to the whole annotation. An Any component is intentional
only when retained flags distinguish it from other dynamic parser branches; mixed
ambiguous branches use `dynamic_annotation`.

Component paths are zero-based child indices in the retained lowering tree; the
empty path names its root, and erased container children have no invented
decisions. Container children use owned element mappings in both directions, so
IPv4/IPv6 widen to `IpAddr` for owned extraction while direct parameters keep the
precise address type. A declared nominal type is `known_type_unavailable` only when
its retained exact source declaration matches an unresolved input name; analysis
performs no additional name lookup.

Stable `Reason::code()` values are:

| Codes | Meaning |
| --- | --- |
| `mapped`, `explicit_any`, `constructor_self`, `setter_unit` | A retained direct mapping, distinguishable intentional Any, or generated structural result; these are not fallback reasons. |
| `missing_annotation`, `unreadable_annotation`, `uninspected_annotation`, `untrusted_annotation`, `invalid_annotation`, `missing_type_information` | The actual observation explains missing type information; deliberately skipped metadata is never labeled absent. |
| `dynamic_annotation`, `unresolved_reference`, `known_type_unavailable`, `type_variable`, `non_runtime_protocol` | An ambiguous dynamic parser result, unresolved name, exactly observed unavailable declaration, or erased alias. |
| `unsupported_union`, `none_dynamic`, `unsupported_builtin`, `async_handle` | A union, explicit None, unsupported builtin, or immediate asynchronous handle uses the selected dynamic mapping. |
| `literal_union_ambiguous`, `literal_union_limit`, `literal_union_unsupported` | An enabled Literal/scalar-union mapping falls back because branches overlap, the finite helper bounds are exceeded, or a retained scalar declaration is unsupported. |
| `dictionary_unhashable_key`, `dictionary_dynamic_value`, `set_element_erased`, `frozen_set_element_erased`, `tuple_elements_erased`, `collection_wrapper_unavailable` | The selected container branch loses element detail or lacks a support wrapper; a dictionary can carry both reasons. |
| `numpy_untyped`, `local_arguments_erased`, `callable_signature_erased`, `ip_address_widened` | The chosen mapping retains its Python/Rust category while omitting observed type arguments or widening its result. |

`TypePosition::has_fallback()` considers the actually emitted direction across its
contextual mappings and counts a position once regardless of nested reasons,
aliases or forwarding locations. It is descriptive, not a precision policy, and
does not change discovery completeness or report diagnostic counts. Owned/parameter
alternatives remain inspectable. Public analysis enums are non-exhaustive.

### Precision policy contract

`analysis::PrecisionPolicy` and `Codegen::generate_artifact_with_precision(policy)`
return a private-field `PrecisionArtifact` exposing its `AnalyzedArtifact` and
`PrecisionAssessment` in memory. Explicitly flat live acquisition still requires
the `with_analysis` opt-in.

`PrecisionPolicy::new(maximum)` checks all canonical positions for fallback reasons.
By default it uses the base reason set. Enabling
`literal_unions` also selects `literal_union_ambiguous`, `literal_union_limit`,
and `literal_union_unsupported`. Use `with_reasons` to replace the default set.
Order and duplicates do not matter. Literal-union reasons require `literal_unions`.
The set must be nonempty and cannot include `mapped`, `constructor_self`, or
`setter_unit`. Select `explicit_any` explicitly to count it.
The inclusive maximum counts canonical positions with any selected active reason
in an emitted direction, once across nested components and contextual mappings.
Zero permits none. Assessment reports the effective policy and independent counts
for total selected, fallback, and explicit-Any positions. The latter categories may
overlap.

The configured default policy and an explicit reason set are distinct values,
even when their current reason lists match: only the default resolves against
enabled type families. Operation identity contains the effective reason set, not
the configured-default marker.

`with_symbols` replaces the canonical source-symbol filter set. Supported patterns
are an exact dotted member path, `prefix.*` for descendants across one or more dot
boundaries, and `*` for all symbols. Nonempty literal path segments are required;
whitespace, control characters, backslashes and other glob syntax (`?`, `[` or
`]`, or a misplaced `*`) are invalid. Literal Unicode and punctuation otherwise
remain literal. Patterns are sorted/deduplicated. An explicitly empty filter list
is invalid; omitting filters means all positions. Every explicit pattern must
match at least one emitted canonical source symbol, even when another pattern
already covers it. Unmatched patterns are configuration failures.

Filters use `PositionIdentity::symbol()`, not final Rust names, bound aliases or
recursive export expansion. Selecting a member includes all of its source slots
and contextual mappings. Explanations omit unselected positions but retain the
finite explicit export graph; generated Rust is unchanged. This is explanation
scope, separate from `--root` selection. Filter matching occurs after final
candidate selection and strict-completeness checks.

Invalid policy construction or feature-dependent policy resolution returns
`PrecisionConfigError` with stable code `invalid_precision_policy`. Terminal
`PrecisionFailure` distinguishes `invalid_precision_policy`, `generation_failed`,
`precision_empty_selection` and `precision_limit_exceeded`. A configuration
failure has no assessment or derived operation ID because it is rejected before
the terminal runs; its ordinary report uses the stable `unavailable` identity.
The CLI rejects an explicitly disabled literal-union reason before
source acquisition. A `Codegen` may already own acquired source when its terminal
resolves the policy; this validation does not reverse earlier acquisition effects.
An underlying generation error remains available in its typed form. A policy
failure after generation retains scoped analysis, assessment and the ordinary
generation report with its operation ID and truthful discovery completeness; it
returns no publishable artifact. Empty selection takes precedence over the
numeric limit. Effective reasons, limits and filters are semantic identity
inputs; the configured-default marker is not.

### Analysis sidecar serialization contract

`Codegen::generate_artifact_with_analysis_output(options)` is the terminal API.
`AnalysisOutputOptions::default()` selects observed analysis without precision
rejection and a 64 MiB serialized-byte maximum. `with_precision` selects an already
validated `PrecisionPolicy`; `with_max_bytes` replaces the inclusive byte maximum.
Zero permits no nonempty sidecar. Explicitly flat live registration requires
`with_analysis` before source acquisition.

`AnalysisOutput` has private fields and exposes the `AnalyzedArtifact`, optional
accepted `PrecisionAssessment`, and canonical JSON `TextArtifact`. It writes no
files. `AnalysisOutputFailure` retains the report and typed generation/precision
error. Serialization overflow reports attempted size and limit as
`analysis_byte_limit_exceeded`. Strict discovery, precision checks, and serialization
run in that order. Only a size failure exposes the Rust artifact and report through
`generated_artifact()`, allowing Rust-only fallback without reacquiring or rerunning
Python. This is not a successful `AnalysisOutput`: it has no partial document and
publishes nothing. The CLI rejects every requested output on analysis failure.
The artifact keeps its analyzed report identity even when no analysis file
is requested.

`schemas/analysis.json` defines a strict document. Its root fields, in order,
are `operation_id`, `generator_version`, `source_kind`, `selected_model`, `effective_features`,
`options`, `rust`, `model_nodes`, `positions`, `exports`, and `precision`. `options` contains `mode: "observed"`, retained
`capture_ownership`, and generation configuration with set-like lists sorted and
deduplicated. `rust` holds the exact artifact's `sha256` (64 lowercase hex digits)
and `bytes`. `precision` is null or contains the validated policy and four counts.
Delivery paths, timestamps, diagnostic prose, and the byte cap are excluded.

Positions retain canonical identity, contextual mappings, input/effective
annotation observations, owned/parameter/emitted type strings, component paths
and actual Rust locations. Wire enums use explicit snake-case strings; structured
position/scope variants use a `kind` discriminator and their documented fields.
Reasons use their `Reason::code()` values. Optional observations remain null;
unavailable provenance is never filled by inference. Position, mapping, location,
component and export order follows the in-memory contract. All finite export edges
remain present under precision filters.

The document is compact UTF-8 JSON with a trailing newline. Borrowed-view
serialization checks the inclusive cap before appending and generation wall/RSS
budgets while hashing and writing. This cap is separate from the Rust output limit.
Analysis files use the analysis-only or precision operation ID seed, which differs
from default generation.

Type-family opt-ins add `options.type_families`, a sorted map from enabled family
names to positive integers. Explicit `None` is `{"explicit_none":1}`. New family
names do not change the schema. Consumers must not infer mappings for unknown names
or values.

`capture_ownership` records the annotation-fact option used by the seed, not
owner lookup success. Live records the pre-registration opt-in even when adaptive
acquisition observes the same owners. External IR records declared owners
independently and sets it to `false`.

### Text primary delivery

`publication::Session` delivers exact `TextArtifact` bytes (for example `RustArtifact::as_text`) through `check_text_output`,
`publish_text_output`, `publish_text_output_if_changed` and `write_text_stdout`, sharing the Rust delivery core (request modes, locks, revalidation, one primary attempt per session, typed receipts) without reformatting.

### Capture process controls

`pyo3_bindgen capture -m MODULE [MODULE ...]` captures trusted installed modules.
The private parser accepts `--module-name`/`-m`, `--output`/`-o`, `--check`,
`--write-if-changed`, `--allow-partial`, `--max-capture-bytes`, repeated
`--distribution NAME`, repeated `--provenance KEY=VALUE`, `--include-private`,
`--no-traverse-submodules`, repeated `--blocklist-name NAME`,
`--generate-dependencies`, `--no-docstrings`, `--typed-numpy` (only in builds with
the `numpy` feature), `--literal-unions`,
`--overloads`, `--async-adapters`, `--flag-enum-values`, `--open-enum-values`,
`--enum-alias-identity`, and `--nested-classes`, plus help/version. Each of the last
eight retains the matching annotation or ownership fact during acquisition, as the
top-level flag of the same name does; `--open-enum-values` retains only open integer
enum values, because open string enum mappings are selected during external-IR
generation. Check and conditional modes require an explicit output file and conflict
with each other.
No output means JSON on stdout. Generation/report/analysis flags do not belong
to this command. Ordinary generation remains the top-level invocation.

Capture is strict by default. `--allow-partial` records every retained loss and
source uncertainty in the validated subset. The inclusive capture-byte limit
defaults to 67108864; zero rejects every envelope before delivery. Distribution
names follow the engine's normalization and bounds. Provenance splits at the
first `=`; duplicate keys are rejected, and empty values are allowed. Keys/values
and counts use the engine's byte limits. Accept at most 256 module names, each
1–4096 UTF-8 bytes. Blocklist entries replace the default set when supplied.
Other acquisition defaults are `Config::default()`; both ordinary Python output
streams remain suppressed.

Argument/metadata errors return `invalid_arguments` (exit 2) before locks or Python
startup. Capture failures exit 1 with available completeness counts on stderr and
no artifact: `module_parse_failed` for module registration, `capture_failed`
without interpreter initialization. Serialization precedes delivery. Drift returns
`output_check_failed`. Delivery errors use publication codes and visible or
uncertain failures exit 3. No report document is created.

Replay of a capture through `--ir`: see the
[replay contract](EXTERNAL_IR_LOWERING_CONTRACT.md#replay-interpretation).

### Coordinated analysis delivery

`publication::Request::with_analysis(path)` consumes the ordinary request and
returns `AnalysisRequest`; starting it returns `AnalysisSession` or
`AnalysisOutcome`. The session takes a checked `AnalysisOutput` for file
publication, standard-output delivery or check mode. It does not accept
independently supplied Rust and analysis bytes, and generation/policy rejection
can finish through the recovery-report mechanism before any primary write.

All four requested artifact identities must be distinct. The engine locks Rust,
report and analysis targets together and revalidates the complete set before
each delivery/check. Normal file delivery and standard output attempt Rust first;
only a successful primary attempt proceeds to analysis. `--write-if-changed`'s
library policy applies only to Rust: equal Rust is synchronized and retained,
while the requested sidecar is written. Check mode requires a Rust file and checks
both canonical artifacts, retaining separate statuses; acceptance requires both
current. Check mode never rewrites either artifact. Reports keep their independent
normal/recovery behavior.

The failure surface adds `analysis_check_failed`, `analysis_write_failed`,
`analysis_publication_uncertain` and `analysis_durability_failed`; revalidation
uses `artifact_revalidation_failed`. Analysis receipts retain path, byte count,
artifact hash and durability; the JSON's `rust.sha256` remains the separate
canonical Rust association. Sidecar failure after a successful Rust delivery is
partial publication. Unsupported or failed directory synchronization keeps a
visible receipt and CLI exit 3. Repeated or wrong-mode attempts cannot erase an
earlier receipt/failure, and finalization rejects requested deliveries that were
never completed.

`AnalysisOutcome::into_legacy_outcome` is an explicit compatibility conversion.
It keeps the exit class, operation ID, Rust/report state and ordered messages;
analysis failure codes become the corresponding legacy output categories, and
analysis receipts are omitted because the old type cannot represent them.

### Process analysis controls

The process controls are `--analysis PATH`, `--max-analysis-bytes N`,
`--precision-budget N`, repeated `--precision-reason CODE` and repeated
`--precision-symbol PATTERN`. They are private `CliArgs` fields, not additions to
`Args` or `Config`. `--analysis` writes the version-1 sidecar to that explicit
file; it can accompany file output or Rust-only stdout. `--max-analysis-bytes`
requires `--analysis`, defaults to 67108864 when omitted, and includes the final
newline in its inclusive cap. Zero rejects every sidecar before publication.

`--precision-budget` selects the inclusive canonical-position limit and works
with or without a sidecar. Reason and symbol flags require that budget. Repeated
values replace the default reason/filter sets and follow the engine's validated,
sorted/deduplicated semantics above. Codes are exact, case-sensitive stable
`Reason::code()` values; structural/direct reasons are rejected. Selecting a
`literal_union_*` reason requires `--literal-unions`; otherwise the CLI rejects
the precision policy before source acquisition. Explicit Any remains excluded
unless selected. Filters do not change generated Rust. Every explicit pattern
must match, including when another pattern already covers it. No comma splitting
or alternative glob syntax is supported.

Malformed values, missing dependencies and mode conflicts are usage errors (exit 2).
Policy rejections happen before publication, and diagnostic reports keep the code and
empty outputs. `invalid_precision_policy` and `precision_empty_selection` (unmatched
pattern) are argument errors and exit 2; `precision_limit_exceeded` and
`analysis_byte_limit_exceeded` exit 1.
Strict discovery rejection precedes precision and serialization and keeps
per-origin diagnostics; warning policy
runs on the accepted report before delivery.

`--check --analysis PATH` requires existing Rust and analysis files and accepts
only two current artifacts. Neither file is written. Rust and analysis drift
diagnostics are `output_drift` and `analysis_drift`; unreadable/missing analysis
uses `analysis_check_failed`. Reports remain independently delivered. Analysis
publication failures retain the four stable delivery codes above; Rust delivery
precedes analysis, so sidecar failure after successful Rust delivery is exit 3.
`--write-if-changed` retains only equal Rust, then writes the sidecar/report.
There is no all-or-nothing multi-file guarantee. Report outputs keep their
Rust-only meaning; the additional receipt lives in the CLI outcome.

`run_cli_outcome(CliArgs)` returns a private-field `CliOutcome`; the process uses
its typed failures and analysis receipt. `run_cli_detailed(CliArgs)` returns the
legacy `RunOutcome` through explicit conversion. Configuration and empty-selection
codes become `InvalidArguments`; numeric/byte rejection becomes `GenerationFailed`;
sidecar delivery codes map to corresponding output categories. Exit class,
operation correlation, ordered messages and receipts survive; the legacy type
cannot carry the extra receipt.

### Environment diagnosis

`doctor` has its own parser. Plain `doctor` prints human-readable build,
linked-runtime, environment, PATH, and diagnostic facts. `doctor --json` writes
UTF-8 JSON with a trailing newline and
`kind: "pyo3_bindgen.doctor"`. Build/runtime facts, environment/PATH observations,
optional inspection, and ordered diagnostics are separate. Unperformed checks are
`not_requested`, not successful. This snapshot is not a generation report,
reproducibility identity, or readiness guarantee.

| Doctor control | Default | Contract |
|---|---|---|
| `--json` | false | Serialize the JSON document instead of the human rendering. |
| `--initialize` | false | Start the trusted embedded interpreter in a fresh probe and inspect its actual implementation/version, executable, prefixes and `sys.path`. |
| `--module-name NAME` | empty | Repeat nonempty module names; preserve order. Implies initialization and explicitly authorizes these trusted imports. |
| `--require-feature NAME` | empty | Repeat exact `numpy` or `num-complex` requirements. Diagnose missing effective engine features without changing generation configuration. |
| `--timeout-seconds N` | 30 | Deadline for the optional startup/import probe. |
| `--help`, `--version` | display only | Exit zero without inspection; exit 3 with `ERROR[output_publication_uncertain]` when stdout rejects the text. |

Probe limits (module-name count and size, timeout range, output thresholds,
termination and cleanup) are in the
[probe resource contract](RESOURCE_BUDGETS.md#environment-diagnosis-probes).

Only `PYO3_PYTHON`, `PYTHONHOME`, `PYTHONPATH` and `VIRTUAL_ENV` values are reported.
PATH lookup reports `python3`/`python` candidates without executing them; native
Windows lookup uses the corresponding executable names. Non-Unicode path/value
rendering is explicitly marked lossy. Build selection, linked runtime and PATH
candidates cannot substitute for one another. Portable binaries may outlive their
build interpreter path; a missing historical build executable is a warning, not
proof that the linked runtime is absent. A runtime selection variable is advisory
for rebuilding and never retargets the current binary.

`build.python.implementation` and `build.python.version` preserve PyO3's resolved
interpreter configuration. Native discovery usually records the build interpreter;
cross, configuration-file and interpreter-free stable-ABI builds need not detect
one. These fields are not runtime observations. `target_implementation`,
`target_version` and `target_abi` describe the separately resolved ABI, including
its compatibility minimum; `executable` is null when unavailable.

Exit zero means the requested checks completed with no error diagnostics; warnings
are retained. Diagnosis/import/probe failures use exit 1; parser and range errors
use exit 2. Output write failure uses the partial-output exit 3 class.
Machine output stays on stdout and command/probe diagnostics stay on stderr.
Diagnostic entries retain severity, stable code, message and actionable guidance.
Distinct codes cover incompatible runtime version, unavailable runtime metadata,
missing PATH/build candidates, ignored runtime build selection, missing requested
features, module import failure, probe startup/exit/protocol/timeout/output limits,
cleanup failure and output I/O failure.

Optional probes disable ordinary bytecode-cache writes in their own environment;
trusted startup/import code retains its normal capabilities. No package
installation or persistent environment repair is performed.

The [doctor schema](../schemas/doctor.json) defines the document.
`inspection.runtime` records `sys` after startup, before requested imports. Module
results preserve argument order and duplicates as `ok`, `error`, or `unavailable`
when no trustworthy result arrives. `unavailable` does not say whether import
began or finished.
Inspection is `not_requested`, `completed`, or `failed`. Overall status includes
build and feature diagnostics. Captured bytes use the environment path value/lossy
format. Failed or oversized captures may be null, as may OS-unavailable probe exit
codes. Non-string `sys.path` entries are inspection errors, not fabricated strings.

JSON diagnostics use the code spellings enumerated by the schema. Parser errors
(`invalid_arguments`), serialization errors (`doctor_serialization_failed`) and
stdout write/flush errors (`doctor_output_failed`) are process diagnostics on
stderr, since the document may be absent or only partially delivered.
`build.python.initialization_supported` reflects this diagnostic command's
CPython embedding capability. Explicit initialization on other builds returns
`runtime_initialization_unsupported` without a probe; external-IR generation and
default build/linked-runtime inspection retain their independent boundaries.
The documented pre-initialization metadata calls are CPython-only. Other
interpreter builds return `runtime_metadata_unsupported` (exit 1) with null linked
facts, including the unknown initialization state, while retaining build/PATH
observations. This preserves their supported external-IR linking behavior.
