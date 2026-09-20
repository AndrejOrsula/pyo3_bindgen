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

For the built-in external-IR route, source events describe an already-materialized `SchemaIr`; the
route does not initialize, attach to, import from, or execute Python. Any custom `BindingSource`
acquisition happens outside this engine execution-free guarantee and may occur before a normalized
source identity or stable operation ID exists.

`Codegen::generate_artifact_with_report_detailed` returns `GeneratedArtifactFailure` so failures
after identity derivation retain that ID in a failure report. The CLI uses this detailed boundary;
the compatibility `generate_artifact_with_report` method continues to return only
`PyBindgenError`.

## Event catalog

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
