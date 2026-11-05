# Observability contract

The engine emits `tracing` spans/events but never installs a subscriber, exporter, metrics
recorder, or global state. The CLI installs the formatting subscriber. Fields outside the stable
structured event catalog, especially debug diagnostics, are not a machine contract.

## Correlation identity

Operation IDs have the form `op:fnv1a64:<16 lowercase hex>`. Default generation
correlates source and output-affecting configuration. Analysis, call builders, or symbol
selection use the same `op:` prefix with a different seed, which also accounts for
retained observations and the requested opt-in behavior. The ID is not an integrity check,
cache key guarantee, or authorization token. Early failures may use
`operation_id="unavailable"`.

The ID is a correlation fingerprint, not an authorization or cryptographic integrity token.
Identical source/config operations share an ID. It appears in generation/source/candidate traces,
the `GenerationReport.operation_id` field, CLI lifecycle events, and publication events. Failures
before normalized source identity exists use `operation_id="unavailable"`; no second random ID is
invented. Generated Rust bytes and provenance constants never contain the operation ID.

Custom `BindingSource` provenance currently includes the adapter's Rust type name
(`binding_source:{type_name}`). Its spelling is compiler-dependent, so the same custom
adapter is not guaranteed the same operation ID across toolchains. Built-in adapter
labels are stable. Changing the custom-adapter seed requires an identity compatibility

Observed analysis, enabled call builders, and symbol selection derive the ID from a
canonical JSON seed that contains the default seed as `generation`, mode `observed`, effective
generator/interpreter feature flags, and the retained annotation observations. Callable
observations serialize as sorted key/value pairs; other observation maps have sorted
string keys. Vector order is preserved, including roots and original signature slots.
Set-like Config vectors are sorted and deduplicated. No Python object, arbitrary
repr, timing, resource limit, delivery destination, or publication mode enters this
projection. Effective flags include NumPy/complex, limited API, interpreter
implementation, free-threading and the compiled Python-version boundaries; internal
publication test hooks are excluded. Serialization streams into the hash under the
operation timer/RSS checks. The observations include the live ownership-acquisition
option and its retained owner map, so an explicit pre-registration analysis opt-in is
distinguishable even when adaptive acquisition would observe the same owners.

Optional members follow in this order and are omitted when absent:

- `precision`, only when a policy is supplied: the inclusive maximum, sorted/deduplicated
  reason codes, and sorted/deduplicated symbol patterns. Policy changes are identifiable
  even when canonical Rust is unchanged.
- `generation_options: {"call_builders": true}`, only when builders are enabled. Helper
  bytes enter the generated-Rust hash, never source fingerprints.
- `selection`, only when symbol selection is requested: the
  sorted/deduplicated requested roots, and `referenced_types` (`include` or `dynamic`).

Default generation without these options keeps the default seed. Invalid policy construction precedes
an operation; unmatched-filter, precision-limit, and sidecar byte-limit failures retain
the derived ID. Requesting sidecar bytes or choosing their byte limit changes delivery,
not identity; the sidecar's Rust SHA-256 is a separate content-integrity association.
Generation completes only after requested serialization and its final resource
checkpoint succeed. Raw symbol patterns, filters, annotation text, and JSON are never
stable telemetry fields. Stable failure codes are owned by the
[policy matrix](CONFIG_CLI_POLICY_MATRIX.md#process-analysis-controls).

Analysis and semantic-manifest delivery preserve the operation identity, add target
kinds `analysis` and `semantic`, and include the requested path in lock and revalidation
summaries. Their stable failure codes are owned by the policy matrix
([analysis](CONFIG_CLI_POLICY_MATRIX.md#coordinated-analysis-delivery),
[semantic manifest](CONFIG_CLI_POLICY_MATRIX.md#coordinated-semantic-manifest-delivery)). Process analysis
controls use the same CLI lifecycle events; opted-in spans add `analysis_requested` and
`precision_requested` booleans. Precision-policy failures are ordinary operation
failures; a durable recovery report alone does not make them partial publication.

Derivation precedes emission, so the opted-in report, traces and detailed failure
share one ID. Source/normalization failures before derivation have no ID.
Default report bytes and IDs are unaffected by these options.
Neither ID is a content-integrity or cache-validity proof. Source events for
external IR follow the
[external-IR contract](EXTERNAL_IR_LOWERING_CONTRACT.md#wire-document-limits-and-identity);
custom `BindingSource` acquisition may precede any operation ID.

`Codegen::generate_artifact_with_report_detailed` returns `GeneratedArtifactFailure` so failures
after identity derivation retain that ID in a failure report. The CLI uses this detailed boundary;
the compatibility `generate_artifact_with_report` method returns only `PyBindgenError`.

## Event catalog

Capture, capture-process, and text-publication events never derive a Rust operation ID
or emit `generation completed`; without an observed generation report the operation ID
field is `unavailable`. Raw module arguments, metadata, provenance, annotation text,
Python paths, and exceptions are not stable fields.

| Event/span | Stable bounded fields |
|---|---|
| `pyo3_bindgen.cli.run` | `operation_id`, `source`, `check`, `output_requested`, `report_requested`, `analysis_requested`, `semantic_requested`, `precision_requested`; final events add `exit_class` and `operation_code`. |
| `generation completed` | Operation ID, selected model (`single`, `deduplicated`, or `flat`), pass/render counts, module and diagnostic totals, completeness, and aggregate discovery counts. |
| `pyo3_bindgen.publication.output` | Operation ID, target kind, bytes, hash, and durability on completion. |
| `analysis publication completed`, `semantic publication completed` | Operation ID, target kind, outcome, bytes, hash, and durability. |
| `report delivery completed` | Operation ID, target kind, recovery flag, and `published` or `failed` outcome. |
| `pyo3_bindgen.cli.doctor` / `doctor completed` | Whether initialization was requested, module count, exit class, and warning/error totals. |

Completeness uses the existing diagnostic-derived counters; there is no second discovery algorithm.
Best-effort incomplete generation reports `complete=false` and may publish. Strict incomplete
generation fails before output publication. Visible-but-not-durable or uncertain delivery remains
typed partial publication (exit class 3).

## Cardinality and redaction

- Stable fields use allowlisted source kinds, candidates, target kinds, outcomes, durability values,
  and operation codes.
- One generation summary, one selected-model record, one record per requested delivery, and
  aggregate discovery counts are emitted. No stable per-module/import series exists.
- Raw filesystem/lock/staging paths, module origins, adapter Rust type names, PIDs, thread IDs, and
  exception strings are excluded from the stable catalog. INFO and WARN events identify CLI and
  artifact paths only by `path_hash` or `parent_hash` (the stable hash of the path bytes). Report
  diagnostics and human `ERROR[...]` lines keep paths; those lines escape control characters, so
  each diagnostic stays on one line, and bidirectional embedding, override, isolate, and mark
  characters, so a terminal cannot reorder it. The parser's report that follows a rejected command line
  escapes control characters per line and indents any line that would begin with `ERROR[`. Debug-only path fields remain compatibility output, not
  telemetry labels.
- Content hashes and external SHA-256 identities are retained. Operation IDs and hashes are
  correlation payloads, never metric labels.
- Timing/resource values stay in tracing; deterministic reports contain no timestamps or latency.

## CLI color policy

ANSI is enabled only when stderr is a terminal and `NO_COLOR` is absent. `NO_COLOR` always disables
color. Non-terminal stderr is never colored; `FORCE_COLOR` is ignored. Generated stdout and typed
error protocol output are uncolored.

No OpenTelemetry, metrics, or exporter dependency is included because no in-scope collector consumes
one. Applications embedding the engine remain free to install their own subscriber.

## Environment diagnosis

Doctor is not a generation operation and creates no operation ID or generation
report. Its application span is `pyo3_bindgen.cli.doctor` with an initialization-requested boolean and requested module count. `doctor completed`
carries exit class and aggregate warning/error counts. Raw environment values, executable
paths, module names, captured output and exception details are diagnostic payloads,
not stable telemetry labels. The default inspection emits no live-generation or
publication events; only the application installs a subscriber.
