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
| MACRO-002 | macro-policy | `import_python!("module")` | none | Accept exactly one string literal and introspect that module at compile time with `Codegen::default`; this executes trusted Python imports and introspection with compiler-process privileges, so use it only for trusted environments; failures become a call-site `compile_error!`, and the invocation has no external-IR mode or Config override. | `pyo3_bindgen_macros::import_python` | not invoked | live | requires `feature:macros` | generated output still requires the consumer dependency rows below |
| DEP-001 | consumer-dependency | `generated ::pyo3` | none | Generated bindings always reference the consumer's `pyo3` crate directly, so the consumer declares the compatible `pyo3` dependency itself. | `pyo3_bindgen_engine::syntax` | required | both | none | `pyo3 = "0.29"` directly in the consumer |
| DEP-002 | consumer-dependency | `feature:numpy -> ::numpy::PyUntypedArray` | none | With generator feature `numpy`, map unknown-dtype `numpy.ndarray` annotations to `::numpy::PyUntypedArray`. | `pyo3_bindgen_engine::typing::into_rs` | feature disabled | both | none | `numpy = "0.29"` directly in the consumer |
| DEP-003 | consumer-dependency | `feature:num-complex -> ::num_complex::Complex64` | none | With generator feature `num-complex`, map Python `complex` annotations to `::num_complex::Complex64`. | `pyo3_bindgen_engine::typing::into_rs` | feature disabled | both | none | `num-complex = "0.4"` directly in the consumer and PyO3 feature `num-complex` |
| INT-001 | workspace-internal | `feature:internal-test-hooks` | none | Workspace-internal only, and unsupported for consumers: it exposes publication fault injection and the lock-owner counter, so enabling it lets a caller fail the next real publication on its thread. A default build compiles neither the hooks nor their state. The CLI requests it through a dev-dependency on the facade, which keeps it out of the binary the CLI publishes. | `pyo3_bindgen_engine::publication`; re-exported by `pyo3_bindgen` | feature disabled | both | none | none; never enable it in a consumer |

## Symbol selection and semantic manifest

The engine and facade expose `selection::SelectionOptions::new(roots)` and
`ReferencedTypes::{Include, Dynamic}`. `with_referenced_types(policy)` replaces the
inclusion default; `roots()` and `referenced_types()` inspect the requested values.
`Codegen::with_selection(options)` must precede **all** source registration,
including external IR. Replacing options before registration is allowed; late
activation fails. Root validation and metering occur during terminal generation.
The process CLI uses repeatable `--root` and `--referenced-types include|dynamic`.
Reusable `Args`, `Config`, budget/report/artifact structs and existing exhaustive
enums remain compatible. Macros keep their existing full-generation behavior.

Roots are exact qualified Python lookup names. Duplicates and permutations have
the same canonical selection identity. An explicitly empty set is an error;
absence of selection options keeps full generation. Supported roots are modules,
classes, functions, methods, properties, resolvable in-tree aliases, type variables
and enums. A module/class requests its available surface under configuration;
properties and enums are atomic. Constructors/callable objects use `__init__` and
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
For materialized `SchemaIr`, completeness describes the supplied validated graph;
it cannot establish how fully that graph represents an earlier Python environment.
Recognized capture metadata supplies separate advisory producer-discovery and
representation assessments. Existing replay attaches those facts to report
diagnostics without changing analysis or IR-generation completeness. A successful
IR generation does not establish either producer assessment. Typed producer facts need a separate
representation; the semantic-manifest schema and its completeness meaning remain unchanged.
Unproven named live property-accessor scopes fail explicitly. Candidate projections
preserve original declaring scopes and actual dispatch, then use exact canonical
Rust bytes to select the adaptive winner. Full namespaces continue reserving names.

All existing generation, build, analysis and precision terminals honor selection.
`generate_artifact_with_selection()` and its `_detailed()` variant additionally
return `SelectedArtifact`, with `generated()`, `manifest()`, `manifest_artifact()`
and consuming `into_parts()`. They require prior selection activation and return
no files. The detailed failure retains established operation correlation through
the existing `GeneratedArtifactFailure`. `SemanticManifest` has stable summary
accessors; complete semantic data is in its JSON artifact. Both result types have
private fields. The [README example](../README.md#selecting-python-symbols) executes
through the facade in both supported consumer editions.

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
pairwise alias and symlink, locks the complete set in order and revalidates it before
each operation. Delivery proceeds through Rust, semantic manifest, optional analysis,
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
within serde_json's bounded parser. Output is fully bounded before stdout delivery;
if even an error document exceeds the cap, stderr carries `comparison_output_limit`
and stdout remains empty. Existing generation `--check` still compares exact bytes.

## Optional call builders

`GenerationOptions::new()` and `default()` disable call builders.
`with_call_builders(true)` enables them; `call_builders()` reads the flag.
`Codegen::with_generation_options(options)` selects this additive emission policy
without changing `Config`, reacquiring inputs or changing the macro default.
The engine and facade expose the same option type.

The process CLI's private `--call-builders` control selects this same option for
ordinary generation, analysis and precision workflows. Reusable public `Args`
struct literals and the macro syntax remain unchanged. It composes with existing
output, check and unchanged-write policy; enabled bytes and identities are checked
as their own surface. IR remains Python-free, including with this flag.

A generated `<member>_builder(py, required_arguments...)` returns
`PyResult<Builder<'py>>`; instance entry points also take `&self`. Typed consuming
`with_<parameter>` setters return `PyResult<Self>`, and consuming `call` returns
the existing callable's `PyResult<Return>`. Required keyword-only arguments are
entry arguments; defaulted and variadic arguments are setters. The names are
allocated after all ordinary names and gain deterministic numeric suffixes on
collision. Helper types use the containing module and the actual lowered types.
No extra names are reserved when disabled.
Entries and helper types live beside their generated declarations; existing
import and prelude reexports retain their ordinary symbol surface.
Class entry allocation reserves ordinary member names across the candidate and
shares one entry per final Rust/Python member pair, including overrides; module
entry allocation stays local. Setter names omit the parameter binding's generated
`p_` prefix. Inherent diamond builders use the existing nearest callable winner;
trait-only diamond calls still require explicit UFCS.

An unused setter omits that argument. Supplying Rust `None` for an Optional passes
Python `None`. Setters replace earlier supplied values. Conversions happen at entry
or setter time and can execute Python before `call`; conversion failure never
dispatches the target. Owned Python handles keep converted values and a method
receiver alive without borrowing the caller's Rust inputs. The builder stays
within its Python attachment and resolves the callable/defaults at call time.

Without nonempty `*args`, positional-only values form a contiguous prefix and
other supplied named values are passed by keyword. Nonempty `*args` require all
preceding positional slots. Omission holes and raw-kwargs collisions with supplied
named slots return `PyTypeError` before dispatch. Raw kwargs may use a
positional-only parameter's spelling. This first-version restriction does not
change the ordinary direct API or dynamic escape hatch.
The synthetic `**kwargs` parameter retains its existing optional-dictionary
mapping: supplying its `None` value means an empty keyword dictionary, not a
named Python `None` argument.

Analysis continues to count and explain canonical source positions through the
ordinary signatures, whose lowered input/result types the builders reuse. Builder
storage and control methods add no positions or source-definition counts. For
enabled builders, analysis `options.call_builders` is `true`; it is omitted
when disabled, preserving existing serialized documents. Generated bytes,
operation identity and the optional flag distinguish the enabled surface.
## Trusted live capture

`Codegen::with_capture(capture::CaptureOptions)` must precede source registration;
the `Codegen::capture` terminal returns a checked SchemaIr plus one bounded
version-1 envelope, emitting no Rust and publishing no files. Options:
`with_allow_partial` (strict default rejects any loss), `with_max_bytes` (inclusive,
default 67,108,864), `with_distributions` and `with_provenance`. `GenerationBudget`
also applies; recorded Config is provenance, never replay configuration. Wire format:
[capture manifest](EXTERNAL_IR_LOWERING_CONTRACT.md#capture-manifest).

## Observed generation analysis

`Codegen::generate_artifact_with_analysis` and its `_detailed` variant are additive
terminal APIs for both source modes. They return `analysis::AnalyzedArtifact`,
whose `generated()`, `analysis()` and `into_parts()` expose the ordinary artifact
and an immutable `GenerationAnalysis`. Those calls introduce no Config field,
CLI flag, precision rejection or sidecar delivery. Terminal generation performs no extra
Python introspection for analysis. `Codegen::with_analysis` opts into ownership
acquisition before any source registration and rejects a late call. It is required
when analyzing live input registered with `deduplicate_inherited_members=false`:
that legacy route otherwise skips owner acquisition. The opt-in uses the existing
hierarchy reader but stores only analysis ownership outside legacy models; generated
flat Rust and default hashes stay unchanged. Default adaptive registration already
observes owners and can use the terminal API directly. External IR needs no extra
acquisition. An unavailable owner stays unproven in `declaring_member()`; its bound
source position is retained conservatively instead of inferring alias equivalence.

Analysis records operation ID, selected model, effective features, canonical type
positions, contextual Rust mappings, explicit exports, and node count. Position
identity combines source symbol, member kind, and position kind. Parameter ordinals
include removed Python receivers. Synthetic wildcards have a distinct final-slot
identity. Inheritance uses the observed declaring owner, preserving overrides.
Positions may have multiple Rust locations and bound contexts. Export edges use
final absolute Rust paths and are not recursively expanded, including aliases.

Coverage includes emitted callable parameters/results, getter results, setter
values/unit results, and dynamic type aliases. Constructors explain their `Self`
result. Python tokens, receivers, lifetimes, `PyResult` shells, wrapper storage,
conversion/helper methods and support traits do not represent independent source
annotation positions. Suppressed members and discarded adaptive candidates
contribute no positions. These explanations describe generated conversions, not
a proof that all Python runtime constraints are enforced.

Each contextual mapping retains actual owned, parameter and emitted Rust type
spellings, Rust module and locations, direct annotation status and effective type
origin. Class-declaration and getter fallback preserve both direct input and the
observation actually used. Runtime objects have no invented repr. Parser causes
(`explicit_any`, `mapping`, `sequence`, `iterable`, `iterator`, `callable`,
`forbidden_name`) apply to the whole annotation, not components. An Any component
is classified intentional only when retained flags distinguish it from other
dynamic parser branches. Mixed ambiguous branches use `dynamic_annotation`.

Component paths are zero-based child indices in the retained lowering tree;
the empty path names its root. Erased container children have no invented
decisions. Components distinguish reasons for the owned and parameter mappings:
container children use owned element mappings in both directions. In particular,
IPv4/IPv6 widen to `IpAddr` for owned extraction, but direct parameters retain
their precise address type. A declared nominal type is `known_type_unavailable`
only when its retained exact source declaration matches an unresolved input name;
analysis performs no additional name lookup or resolution.

Stable `Reason::code()` values are:

| Codes | Meaning |
| --- | --- |
| `mapped`, `explicit_any`, `constructor_self`, `setter_unit` | A retained direct mapping, distinguishable intentional Any, or generated structural result; these are not fallback reasons. |
| `missing_annotation`, `unreadable_annotation`, `uninspected_annotation`, `untrusted_annotation`, `invalid_annotation`, `missing_type_information` | The actual observation explains missing type information; deliberately skipped metadata is never labeled absent. |
| `dynamic_annotation`, `unresolved_reference`, `known_type_unavailable`, `type_variable`, `non_runtime_protocol` | An ambiguous dynamic parser result, unresolved name, exactly observed unavailable declaration, or erased alias. |
| `unsupported_union`, `none_dynamic`, `unsupported_builtin`, `async_handle` | A union, explicit None, unsupported builtin, or immediate asynchronous handle uses the selected dynamic mapping. |
| `dictionary_unhashable_key`, `dictionary_dynamic_value`, `set_element_erased`, `frozen_set_element_erased`, `tuple_elements_erased`, `collection_wrapper_unavailable` | The selected container branch loses element detail or lacks a support wrapper; a dictionary can carry both reasons. |
| `numpy_untyped`, `local_arguments_erased`, `callable_signature_erased`, `ip_address_widened` | The chosen mapping retains its Python/Rust category while omitting observed type arguments or widening its result. |

`TypePosition::has_fallback()` considers the actually emitted direction across
its contextual mappings. It counts a position once regardless of nested reasons,
aliases or forwarding locations. This descriptive predicate is not a precision
policy, and does not change discovery completeness or report diagnostic counts.
Owned/parameter alternatives remain available for callers to inspect. Public
enums are non-exhaustive; the separately gated sidecar will define serialization.

### Precision policy contract

The committed additive API is `analysis::PrecisionPolicy` and
`Codegen::generate_artifact_with_precision(policy)`. A successful private-field
`PrecisionArtifact` exposes its `AnalyzedArtifact` and `PrecisionAssessment`.
The engine result is in-memory; process controls and coordinated delivery are
described below. Existing analysis-only calls and their identities remain unchanged.
Explicitly flat live acquisition still requires the earlier `with_analysis` opt-in.

`PrecisionPolicy::new(maximum)` selects every current fallback reason and all
canonical positions. `with_reasons` replaces that reason set; duplicates and
order are immaterial. An empty set or a structural/direct `mapped`,
`constructor_self` or `setter_unit` reason is invalid. `explicit_any` is excluded
by default but may be selected explicitly. The inclusive maximum counts positions
bearing any selected reason in an actually emitted direction, once per canonical
position across nested components and contextual mappings. Zero permits none.
The assessment also reports total selected positions, fallback positions and
explicit-Any positions independently; these latter categories may overlap.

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
scope, separate from generated-surface roots. Filter matching occurs
after final candidate selection and strict-completeness checks.

Invalid policy construction returns `PrecisionConfigError` with stable code
`invalid_precision_policy`. Terminal `PrecisionFailure` distinguishes
`generation_failed`, `precision_empty_selection` and `precision_limit_exceeded`.
An underlying generation error remains available in its established typed form.
A policy failure retains the scoped analysis, assessment and ordinary generation
report with its operation ID and truthful discovery completeness; it does not
return an artifact that can be published. Empty selection takes precedence over
the numeric limit. Reasons, limits and filters are semantic identity inputs.

### Analysis sidecar serialization contract

`Codegen::generate_artifact_with_analysis_output(options)` is the additive terminal
API. `AnalysisOutputOptions::default()` selects observed analysis without precision
rejection and a 64 MiB serialized-byte maximum. `with_precision` selects an already
validated `PrecisionPolicy`; `with_max_bytes` replaces the inclusive byte maximum.
Zero permits no nonempty sidecar. Explicitly flat live registration requires
`with_analysis` before source acquisition, as for the existing analysis APIs.

The private-field `AnalysisOutput` exposes the `AnalyzedArtifact`, optional accepted
`PrecisionAssessment`, and canonical JSON `TextArtifact`. It writes no files.
`AnalysisOutputFailure` retains the ordinary correlated report and distinguishes
generation, precision and sidecar-byte-limit failures. Existing generation errors
and precision failures remain available in their original typed forms; byte-limit
failure exposes the attempted size and limit with code `analysis_byte_limit_exceeded`.
Strict discovery failure precedes precision; precision rejection precedes sidecar
serialization. No rejected operation returns publishable artifacts.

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
Reasons use their accepted `Reason::code()` values. Optional observations remain
null; unavailable provenance is never filled by inference. Position, mapping,
location, component and export order follows the accepted in-memory contract.
All finite export edges remain present under precision filters.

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

`publication::Session` accepts exact UTF-8 text through additive
`check_text_output`, `publish_text_output`, `publish_text_output_if_changed` and
`write_text_stdout` methods. They use the ordinary `publication::Request` and
retain its file/check/conditional modes and typed outcome. `RustArtifact::as_text`
returns an immutable `TextArtifact` view; existing Rust methods preserve their
signatures and error wording while sharing the underlying delivery core.

One session permits one primary attempt across both method families. Wrong-mode
calls fail before consuming that attempt. File and standard-output receipts keep
their generic kinds, exact byte count, stable artifact hash and actual durability;
a write failure may retain a published receipt or uncertain-prefix evidence.
No parser or formatter changes text bytes. Revalidation, locks and report-target
separation remain active, including for unchanged output. Capture JSON can use
this boundary without being identified as generated Rust or analysis.

### Capture process controls

`pyo3_bindgen capture -m MODULE [MODULE ...]` captures trusted installed modules.
The private parser accepts `--module-name`/`-m`, `--output`/`-o`, `--check`,
`--write-if-changed`, `--allow-partial`, `--max-capture-bytes`, repeated
`--distribution NAME`, repeated `--provenance KEY=VALUE`, `--include-private`,
`--no-traverse-submodules`, repeated `--blocklist-name NAME`,
`--generate-dependencies`, and `--no-docstrings`, plus help/version. Check and
conditional modes require an explicit output file and conflict with each other.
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
streams remain suppressed by the existing live session.

Argument/metadata errors return `invalid_arguments` (exit 2) before locks or Python
startup. Capture failures exit 1 with available completeness counts on stderr and
no artifact: `module_parse_failed` for module registration, `capture_failed`
without interpreter initialization. Serialization precedes delivery. Drift returns
`output_check_failed`. Delivery errors use publication codes and visible or
uncertain failures exit 3. No report document is created.

Ordinary `--ir` replay recognizes a fully checked capture manifest and reports
producer source/representation completeness separately from the generated IR's
completeness. Malformed metadata and schema-length/hash
mismatches produce bounded warnings while the underlying valid IR remains
readable. Unrelated extensions remain opaque. Replay applies only its own
generation configuration; capture provenance never selects policy or emission
options. Reports retain these diagnostics through ordinary, analysis, precision
and generation-failure paths. `--deny-warnings` and `--warning-budget` apply before
primary publication. See the
[replay contract](EXTERNAL_IR_LOWERING_CONTRACT.md#replay-interpretation)
for the diagnostic codes and compatibility rules.

### Coordinated analysis delivery

`publication::Request::with_analysis(path)` consumes the ordinary request and
returns an additive `AnalysisRequest`; starting it returns `AnalysisSession` or
`AnalysisOutcome`. Existing request/session/outcome methods and legacy public
enums retain their signatures. The new session takes a checked `AnalysisOutput`
for file publication, standard-output delivery or check mode. It does not accept
independently supplied Rust and analysis bytes, and generation/policy rejection
can finish through the existing recovery-report mechanism before any primary write.

All four requested artifact identities must be distinct. The engine locks Rust,
report and analysis targets together and revalidates the complete set before
each delivery/check. Normal file delivery and standard output attempt Rust first;
only a successful primary attempt proceeds to analysis. `--write-if-changed`'s
library policy still applies only to Rust: equal Rust is synchronized and retained,
while the requested sidecar is written. Check mode requires a Rust file and checks
both canonical artifacts, retaining separate statuses; acceptance requires both
current. Check mode never rewrites either artifact. Reports keep their independent
normal/recovery behavior.

The new failure surface preserves existing operation categories and adds
`analysis_check_failed`, `analysis_write_failed`, `analysis_publication_uncertain`
and `analysis_durability_failed`. Revalidation uses the existing
`artifact_revalidation_failed` code. New analysis receipts retain path, byte
count, ordinary artifact hash and durability; the JSON's `rust.sha256` remains
the separate canonical Rust association. Sidecar failure after a successful Rust
delivery is partial publication. Unsupported or failed directory synchronization
keeps a visible receipt and CLI exit 3. Repeated or wrong-mode attempts cannot
erase an earlier receipt/failure, and finalization rejects requested deliveries
that were never completed.

`AnalysisOutcome::into_legacy_outcome` is an explicit compatibility conversion.
It keeps the exit class, operation ID, Rust/report state and ordered messages;
new analysis failure codes become the corresponding legacy output categories,
and analysis receipts are omitted because the old type cannot represent them.
Use the new outcome when those details matter. Process flags use this boundary
through the command adapter described below.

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
`Reason::code()` values; structural/direct reasons are rejected. Explicit Any
remains excluded unless selected. Filters do not change generated Rust. Every
explicit pattern must match, including when another pattern already covers it.
No comma splitting or alternative glob syntax is added.

Malformed values, missing dependencies and existing mode conflicts retain usage
exit 2 from argument parsing. Semantic policy rejection follows the existing
command-operation failure class: invalid reasons/patterns use
`invalid_precision_policy`, and an unmatched pattern uses
`precision_empty_selection`, both exit 1 before publication. Numeric
rejection uses `precision_limit_exceeded`; byte-cap rejection uses
`analysis_byte_limit_exceeded`, both exit 1 before primary publication. Safe
diagnostic reports keep the same stable code and empty outputs. Discovery
completeness retains its meaning; strict discovery rejection precedes precision
and serialization and preserves per-origin diagnostics. Warning policy runs on
the accepted generated report before delivery.

`--check --analysis PATH` requires existing Rust and analysis files and accepts
only two current artifacts. Neither file is written. Rust and analysis drift
diagnostics are `output_drift` and `analysis_drift`; unreadable/missing analysis
uses `analysis_check_failed`. Reports remain independently delivered. Analysis
publication failures retain the four stable delivery codes above; Rust delivery
precedes analysis, so sidecar failure after successful Rust delivery is exit 3.
`--write-if-changed` still retains only equal Rust, then writes the sidecar/report.
There is no all-or-nothing multi-file guarantee. Report outputs keep their
existing Rust-only meaning; the additional receipt lives in the new CLI outcome.

`run_cli_outcome(CliArgs)` returns a private-field `CliOutcome`; the process uses
its typed failures and analysis receipt. `run_cli_detailed(CliArgs)` still returns
the identical legacy `RunOutcome` through explicit conversion. Configuration and
empty-selection codes become `InvalidArguments`; numeric/byte rejection becomes
`GenerationFailed`; sidecar delivery codes map to corresponding output categories.
Exit class, operation correlation, ordered messages and existing receipts survive;
the legacy type cannot carry the extra receipt. Default calls and `run(Args)`
retain their prior path, identities, output/report bytes and diagnostics.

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
| `--module-name NAME` | empty | Repeat up to 32 nonempty module names, each at most 4096 UTF-8 bytes; preserve order. Implies initialization and explicitly authorizes these trusted imports. |
| `--require-feature NAME` | empty | Repeat exact `numpy` or `num-complex` requirements. Diagnose missing effective engine features without changing generation configuration. |
| `--timeout-seconds N` | 30 | Inclusive 1–300-second deadline for the optional startup/import probe. |
| `--help`, `--version` | display only | Exit zero without inspection. |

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
use exit 2. Output write failure retains the existing partial-output exit 3 class.
Machine output stays on stdout and command/probe diagnostics stay on stderr.
Diagnostic entries retain severity, stable code, message and actionable guidance.
Use distinct codes for incompatible runtime version, unavailable runtime metadata,
missing PATH/build candidates, ignored runtime build selection, missing requested
features, module import failure, probe startup/exit/protocol/timeout/output limits,
cleanup failure and output I/O failure. The schema and independent process tests
pin the field names and these code spellings.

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
