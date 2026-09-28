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
the additive `GenerationReport.operation_id`, CLI lifecycle events, and publication events. Failures
before normalized source identity exists use `operation_id="unavailable"`; no second random ID is
invented. Generated Rust bytes and provenance constants never contain the operation ID.

The opt-in observed-analysis API derives the ID from a canonical JSON seed that
contains the default seed as `generation`, mode
`observed`, effective generator/interpreter feature flags, and the retained
annotation observations. Callable observations serialize as sorted key/value
pairs; other observation maps have sorted string keys. Vector order is preserved,
including roots and original signature slots. Set-like Config vectors are sorted and deduplicated. No Python object, arbitrary repr, timing, resource limit,
delivery destination, or publication mode enters this projection. Effective flags
include NumPy/complex, limited API, interpreter implementation, free-threading and
the compiled Python-version boundaries; internal publication test hooks are excluded.
Serialization streams into the hash under the existing operation timer/RSS checks.
The observations include the live ownership-acquisition option and its retained
owner map. This distinguishes explicit pre-registration analysis opt-in even when
existing adaptive acquisition would have observed the same owners.

The committed precision extension appends a `precision` seed member only when a policy
is supplied; omission preserves the analysis-only byte projection.
The member contains the inclusive maximum, lexically sorted/deduplicated reason
codes and sorted/deduplicated symbol patterns. Policy changes are identifiable
even when canonical Rust is unchanged. Invalid policy construction precedes an
operation; unmatched-filter and limit failures retain the derived ID. Their
stable failure kinds are `precision_empty_selection` and
`precision_limit_exceeded`. Policy evaluation emits bounded position/count/limit
fields; raw symbol patterns remain human/debug details, never stable telemetry
labels. Discovery completeness retains its original meaning on these failures.

The builder option uses the same observation-based identity even when no
analysis result is requested. Append `generation_options: {"call_builders": true}`
after the optional precision member only when builders are enabled. Default/false
options omit this member: ordinary generation keeps the default seed, and existing observed analysis/precision keep their
exact projection. Include helper bytes
in the ordinary generated-Rust hash, never in source fingerprints. Sidecars expose
the enabled option separately; configuring emission alone adds no Python reads.

Analysis sidecar serialization keeps that same identity: requesting sidecar bytes and choosing
their byte limit change delivery, not source semantics. The document's Rust SHA-256
is a separate content-integrity association. The new stable generation failure kind
`analysis_byte_limit_exceeded` retains the operation ID and precedes successful
completion or warnings. Generation completes only after requested serialization
and its final resource checkpoint succeed; no raw annotation text enters INFO events.

Coordinated sidecar delivery preserves that identity. Its additional target kind
is `analysis`; lock and revalidation summaries include the requested analysis
path. Analysis publication uses the `pyo3_bindgen.publication.analysis` span and
an `analysis publication completed` event with operation ID, outcome,
bytes/hash and durability when delivery is visible. Stable failure codes are
`analysis_check_failed`, `analysis_write_failed`, `analysis_publication_uncertain`
and `analysis_durability_failed`; identity rejection retains
`artifact_revalidation_failed`. Human paths and raw JSON remain outside stable
telemetry fields. New typed outcomes retain analysis receipts; legacy conversion
keeps exit classification but uses the corresponding coarse output failure code.

Process analysis controls preserve these identities and use the same CLI lifecycle
events. Opted-in spans add `analysis_requested` and `precision_requested` booleans.
Completion/failure codes retain `invalid_precision_policy`,
`precision_empty_selection`, `precision_limit_exceeded`,
`analysis_byte_limit_exceeded` and the four analysis delivery codes. Raw filters,
annotation text and JSON are not stable fields. Syntax/dependency rejection still
belongs to parser dispatch. Semantic policy failures are ordinary operation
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
the compatibility `generate_artifact_with_report` method continues to return only
`PyBindgenError`.

## Event catalog

Capture uses its own `pyo3_bindgen.capture` span. `capture completed` carries
source/representation/combined completeness, loss and
discovery-observation counts, canonical schema SHA-256 and raw envelope SHA-256
and byte count. `capture failed` carries only the stable failure code:
`capture_failed`, `capture_incomplete`, `capture_byte_limit_exceeded`,
`resource_limit_exceeded` or `resource_measurement_unavailable`. Capture never
claims a normalized Rust operation ID or emits `generation completed`. Raw
metadata, provenance, annotation text, Python paths and exceptions are not stable
capture event fields. Completion follows successful serialization and final
resource checks. CLI/publication correlation follows the separate process span below.

Text primary publication uses the existing generic output events and exact text
byte count/artifact hash. It neither derives a Rust operation ID nor emits a
generation event. Without an observed generation report, the existing operation
ID field remains `unavailable`; the capture CLI parent span carries its
separate capture identity. The artifact's raw SHA-256 remains distinct from the
ordinary receipt hash.

The capture process uses `pyo3_bindgen.cli.capture` with bounded requested-module
count, partial/check/conditional/file-output flags and the raw `capture_sha256`
field once serialization succeeds. `CLI capture completed` and `CLI capture failed` carry exit class and stable operation code. The span nests acquisition,
capture and generic text-publication events. It never assigns a Rust operation
ID; raw module arguments, package metadata and provenance are absent from its
stable fields. Completion follows accepted delivery/check, not serialization
alone.

Replay interpretation emits bounded events under
`pyo3_bindgen_cli::capture_replay`. Recognized metadata exposes source and
representation completeness, grouped observation/loss counts and the checked
schema digest. Invalid, unsupported or mismatched metadata exposes a stable
warning code and unknown producer completeness. The application's default filter
enables warnings for this target alongside existing engine warnings; an explicit
`RUST_LOG` remains authoritative. Report diagnostics retain the same distinctions
without replacing the actual generation-completeness fields or identities.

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
- One generation summary, at most two candidate records, one record per requested delivery, and
  aggregate discovery counts are emitted. No stable per-module/import series exists.
- Raw filesystem/lock/staging paths, module origins, adapter Rust type names, PIDs, thread IDs, and
  exception strings are excluded from the stable catalog. Existing human diagnostics and debug-only
  path fields remain compatibility output, not telemetry labels.
- Content hashes and external SHA-256 identities are retained. Operation IDs and hashes are
  correlation payloads, never metric labels.
- Timing/resource values stay in tracing; deterministic reports contain no timestamps or latency.

## CLI color policy

ANSI is enabled only when stderr is a terminal and `NO_COLOR` is absent. `NO_COLOR` always disables
color. Non-terminal stderr is never colored; `FORCE_COLOR` is ignored. Generated stdout and typed
error protocol output are uncolored. Tests remove ambient color variables and verify the non-TTY
contract directly.

No OpenTelemetry, metrics, or exporter dependency is included because no in-scope collector consumes
one. Applications embedding the engine remain free to install their own subscriber.

## Environment diagnosis

Doctor is not a generation operation and creates no operation ID or generation
report. Its application span is `pyo3_bindgen.cli.doctor` with an initialization-requested boolean and requested module count. Completion retains
exit class and aggregate warning/error counts. Raw environment values, executable
paths, module names, captured output and exception details are diagnostic payloads,
not stable telemetry labels. The default inspection emits no live-generation or
publication events; only the application installs a subscriber.
