# Generation resource budgets

`GenerationBudget` bounds the canonical generation phase reached by terminal
`Codegen::generate`, `generate_with_report`, `build`, `build_with_report`, or `capture`. It does not bound the
whole `build` call: publication planning, path validation, and publication-session lock acquisition
(including lock wait) happen before budget tracking, while output and any report-file filesystem
delivery happen after generation. Pre-generation source acquisition and parser/materialization are
also outside the budget; live work performed inside terminal generation falls within the measured
phase and its cooperative checks. Select it with `Codegen::with_budget`; it is intentionally
separate from `Config` and has no CLI flag.

The limits cover generation after source acquisition, not every allocation made by the process.
The boundaries are:

- **Transport:** For CLI external IR, the reader is given a `limit + 1` byte sentinel window. The
  CLI rejects `raw_bytes.len() > limit` before JSON decoding or hashing, so `limit` is the accepted
  maximum; an oversized input can be retained transiently with that one sentinel byte. This
  transport check does not bound parser working memory or the decoded graph. `BindingSource` has
  no transport receipt or transport-byte budget.
- **Parser and materialization:** Decoding can hold raw bytes, parser values, and the resulting
  `SchemaIr` at the same time, so materialized memory can exceed the raw-byte cap. Programmatic
  callers and `BindingSource` adapters provide an already-materialized source; source construction,
  custom acquisition, and any pre-operation allocation needed to retain it occur outside
  `GenerationBudget`.
- **Structural generation:** The generation budget checks the complete materialized graph before
  recursive external-IR validation/lowering, and checks the normalized candidate set again. These
  are iterative shape/count checks, not byte limits over the wire, parser values, or allocator
  overhead.
- **Output:** The canonical-output limit applies to exact `prettyplease`-formatted Rust bytes. In
  adaptive live generation it is candidate-local: an oversized candidate may lose to one that fits.
- **Optional call builders:** Enabled emission retains one call-shape
  record and at most one supplied-value slot per finalized parameter, then emits
  one builder per callable rather than one per optional-argument subset. Reuse
  existing lowered types and parameter preprocessing. Extra helper bytes belong
  to each candidate's ordinary canonical output limit and exact selection. Source
  definition/model counts and canonical analysis positions keep their existing
  meanings; generated helper/storage types are not new source definitions. This
  linear-shape contract is checked with functional counters/AST counts, not a
  benchmark or a whole-process allocation cap.
- **Capture acquisition:** Extra observations remain disabled outside the
  pre-registration capture opt-in. The table retains one key and fixed-size
  ownership/overload states per observed definition, callable or property accessor.
  It does not retain overload bodies, qualified-name text or exception messages.
  Qualified names above 4,096 UTF-8 bytes produce an unavailable observation; this
  bounds accepted metadata, not Python's allocation or callback cost. Registration
  remains outside the terminal budget, as for ordinary annotation observations.
  Preparation also groups retained diagnostic codes/paths and class-read
  uncertainty by occurrence count. It discards diagnostic messages and unknown
  code text. Public capture meters these Python-free projection tables as below.
- **Public capture:** The capture terminal starts a fresh
  tracker after registration. Check retained graph structure and observation
  cardinality before dependency work, then again before Python-free projection.
  Reuse the 256-level explicit-module hard guard even when the configurable limit
  is raised. Independently bound derived projection bookkeeping (lookup entries,
  projected schema entities, diagnostic groups, losses and repair entries) before
  insertion; check wall/RSS at phase boundaries and every 128 projection visits.
  Retained annotation/ownership entities and metadata selections have independent
  `max_model_nodes` checks. Check the projected SchemaIr before
  recursive validation. These are shape limits, not string/allocation caps.
  Runtime/package metadata follows the bounded selection contract.
  Serialize/hash with cooperative checks at most every
  64 KiB. The inclusive `CaptureOptions` maximum defaults to 64 MiB and includes
  the final newline; reject an append before buffer growth. Existing
  `max_output_bytes` also limits the capture envelope. Hash SchemaIr through a
  streaming sink, without retaining a second full serialized schema. Independent
  byte-cap failures use `capture_byte_limit_exceeded`; existing structural and
  wall/RSS failures retain typed resource errors. Publication remains outside
  terminal tracking, and Python callbacks cannot be preempted by these checks.
- **Capture replay metadata:** Interpretation stays inside the CLI's
  existing bounded external-IR acquisition, before generation tracking. Metadata
  shares the raw input-byte limit and JSON parser depth limit; field/cardinality
  validation applies the producer's byte bounds without claiming an allocator
  quota. Schema association uses a streaming SHA-256/length sink, retaining no
  second serialized schema. Keep only bounded scalar summary facts after
  validation and add at most three report diagnostics, independent of loss count.
  Unknown/malformed metadata produces one warning, with unknown completeness.
- **Observed analysis:** The opt-in result is projected once, after selection and strict
  completeness, inside the same terminal-generation tracker. `max_model_nodes` also
  bounds this derived graph independently of the raw/normalized checks: one node per
  canonical position, contextual mapping, retained component, emitted location and
  explicit export edge. Annotation fields, reason flags, strings and enum labels do
  not add nodes. Check before appending each entity, with cooperative wall/RSS checks
  at entry, every 128 entities and completion. Failures use `ModelNodes` at `Emission`;
  the detailed API retains the established ID. This is a work/shape limit, not a
  byte cap or allocator accounting. No sidecar is serialized or delivered by this API.
- **Precision policy:** Filter state is checked independently against
  `max_model_nodes` before allocation. Scoped projection retains only selected
  canonical positions and their mappings/components/locations, plus all finite
  exports, under the ordinary derived-graph count. Matching and assessment use the
  same terminal wall/RSS tracker, including comparisons that reject every position.
  Check at entry, every 128 comparisons/component visits and completion. Assessment
  walks existing observations without allocating another per-position graph. Policy
  input construction precedes the terminal budget, like other programmatic inputs.
- **Analysis sidecar:** The additive analysis-output operation hashes
  canonical Rust and serializes borrowed selected observations under the same terminal
  tracker after precision acceptance. `AnalysisOutputOptions` provides an independent
  inclusive serialized-byte maximum, default 64 MiB, including the final newline.
  Check the maximum before appending bytes; a rejected append retains no over-limit
  buffer. Hashing and serialization check cooperative emission wall/RSS limits at
  entry, at most every 64 KiB of processed bytes, and completion. Allocation capacity
  and serializer overhead are not byte-accounted. No public `GenerationBudget` field
  or `ResourceKind` variant changes: `analysis_byte_limit_exceeded` has its own typed
  attempted-size/limit receipt. Existing wall/RSS failures keep their typed generation
  errors. Filesystem publication remains outside generation tracking.
- **Selected generation:** The opt-in selection route
  retains all ordinary source definitions/depth/model checks. Roots and derived
  source inventories, candidate projections, closure states, reference edges and
  finite predecessor explanations have independent `max_model_nodes` accounting.
  Check before insertion or bulk copying and checkpoint wall/RSS at entry, every
  128 visits and completion. Inventory uses validation/normalization phases;
  candidate work and semantic results use emission. Each candidate has its own
  derived counter; both share the terminal wall/RSS tracker. A candidate-specific
  structural/output failure may allow another candidate to win. Wall/RSS and
  unavailable resource measurements fail the operation even if another candidate
  is valid. Persistent selected namespaces, member caches and replay visits have
  their own model-node counter; they share the original terminal start time and
  RSS baseline. These counters measure cumulative derived work and table entries,
  including repeated projection passes, rather than peak live allocation.
  Registration-time root construction and live sidecar acquisition stay
  outside the terminal budget, as for ordinary source and capture observations;
  their complete retained cardinality is checked before terminal copying.
  The winner's semantic result has separate bounded construction and deterministic
  encoding. Its compact JSON bytes have an independent inclusive 64 MiB ceiling,
  checked before buffer growth; serialization and artifact hashing checkpoint at
  most every 64 KiB. These are work/shape and serialized-byte limits, not an allocator cap.
  Public budget fields, defaults and resource variants remain unchanged.
- **Semantic comparison:** This separate read-only operation uses `ComparisonOptions`,
  not a new generation budget. Defaults cap each input at 64 MiB and one million
  JSON nodes including object keys, retained changes at 100,000, and encoded output
  at 64 MiB including its newline. Callers may lower limits. The parser rejects
  duplicate keys and keeps serde_json's recursion bound. Change payload sizes are
  measured before retaining clones; final human/JSON output is checked before
  delivery. These are cooperative input/work/output bounds, not wall-time or RSS
  measurements and not whole-process isolation.
- **RSS:** The peak-RSS baseline is sampled when terminal generation starts, after pre-generation
  source loading and external-IR decoding/materialization. The delta therefore measures later
  process high-water growth from work performed inside terminal generation. A live module may have
  been imported or introspected before this baseline; a module-name or `LiveModules` value is only a
  source descriptor until registration resolves it, while dependency or context acquisition can
  import more modules during terminal generation. RSS is a process-wide observation, not allocator
  attribution to this operation or an allocation cap. It does not retroactively include memory
  already consumed by transport buffers, parser values, or a programmatic `SchemaIr`.

The generation budget is therefore not a second transport-byte limit, and a successful RSS check
does not prove that total process memory stayed below the configured delta.

| Resource | Default | Measurement |
|---|---:|---|
| Definitions | 100,000 | Modules, classes, enums, enum variants/aliases, functions, properties, and type variables in the complete graph. Imports and preludes are references, not definitions. |
| Recursion depth | 32 | Maximum explicit module nesting or dotted-path expansion, parsed type-relation depth, and class-inheritance chain in external IR or live acquisition with inherited-member deduplication enabled. Non-deduplicated live acquisition retains direct-base identity but does not materialize a transitive hierarchy for this limit. Existing parser hard guards remain last-resort ceilings above this default. |
| Normalized model nodes | 1,000,000 | Domain entities and type-relation nodes in the complete raw or normalized graph; field labels and string bytes are not nodes. |
| Canonical output | 512 MiB | Exact `prettyplease`-formatted Rust bytes, or capture's compact JSON envelope including its newline. In adaptive live generation this is candidate-local: an oversized candidate may lose to one that fits. |
| Wall time | 300 s | Cooperative elapsed time checked at validation, lowering, the terminal live dependency/context checkpoint, normalization, and emission seams. Initial source acquisition/registration precedes this timer. |
| Peak RSS delta | 2 GiB | Increase in process high-water RSS after the terminal-generation baseline, using `getrusage` on supported Unix targets and `K32GetProcessMemoryInfo` on Windows. |

Structural limits are measured by iterative graph walks, without serializing or recursively cloning
the graph. Here, "raw external IR" means the already-materialized `SchemaIr`, not its JSON bytes or
parser representation. The raw graph is checked before recursive validation and before dotted
module names are recursively canonicalized, then again against the normalized candidate set. Raw
metering combines each dotted or explicitly nested module depth with its direct member/type depth;
neither dimension can hide an over-limit combined shape until normalization.
Raw annotation node metering is conservative: delimiters and element separators
account for tuple/callable width, array dimensions, and PEP-604 branches before
type lowering. Punctuation inside opaque metadata may be overcounted; normalized
node counts remain a separate check. A 256-level explicit submodule hard ceiling
is checked iteratively before recursive indexing even when the configurable
budget is raised. Registration rejection, raw-state validation failure, and disposal
drain nested modules iteratively, including when an unused `Codegen` is dropped.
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
each child record and pins deterministic output/work oracles in
[`scale_workloads.rs`](../crates/pyo3_bindgen_engine/tests/scale_workloads.rs).

Elapsed time and peak-RSS delta remain printed and parsed as useful environment evidence, but are
intentionally not exact assertions because scheduler and allocator behavior are not deterministic.

## Environment diagnosis probes

Doctor's default metadata inspection performs no Python initialization or module
imports. An explicitly requested initialization/import probe runs in a fresh
process with a 30-second default deadline, configurable from 1 through 300 seconds.
Limit requests to 32 module names of at most 4096 UTF-8 bytes each. The parent
polls direct-child completion and the two private capture-file lengths, rejecting
an observed stream above 1 MiB. Retained reads use a 1 MiB plus one sentinel-byte
window; oversized or malformed protocol output cannot be accepted as success.

These are an elapsed-time guard and observed output thresholds, separate from
`GenerationBudget`. Scheduling, process startup, filesystem calls, termination
and cleanup can exceed the nominal deadline; capture writes can overshoot between
polls. The guards do not bound Python memory, total disk use or descendant process
lifetime. Kill and reap the direct probe on timeout/output failure; do not wait on
inherited pipes. Cleanup owns only the freshly created system temporary directory.
The inspection executes trusted code and does not promise a security sandbox.
The temporary base must be trusted. Unix directories/files use 0700/0600 modes;
Windows retains inherited ACLs. After requesting direct-child termination, the
parent polls for at most five additional seconds. Unconfirmed termination is an
error and retains the owned capture directory for diagnosis instead of claiming
successful cleanup. OS calls and scheduling can still exceed that polling window.
