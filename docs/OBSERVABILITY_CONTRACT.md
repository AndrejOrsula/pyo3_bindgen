# Observability

The library emits `tracing` spans and events but installs no subscriber. Applications can
install their own; the CLI installs a formatting subscriber. Only fields documented here
as stable are suitable for integrations. Debug diagnostics and exception details may change.

## Operation IDs

Operation IDs have the form `op:fnv1a64:<16 lowercase hex>`. Default generation
correlates source and output-affecting configuration. Analysis, call builders, or symbol
selection use the same `op:` prefix with a different seed, which also accounts for
retained observations and the requested opt-in behavior. The ID is not an integrity check,
cache key guarantee, or authorization token. Early failures may use
`operation_id="unavailable"`.

`GenerationReport.operation_id` and generation/publication events carry the same ID.
Generated Rust and provenance constants do not. Custom `BindingSource` type names affect
default identity, so compiler differences can change IDs for custom adapters. A custom adapter
change may therefore require an identity compatibility decision.

Requesting analysis bytes or changing their output limit does not change identity. Analysis
output has its own Rust SHA-256 to associate it with generated content. Raw annotation text,
Python objects, paths, and arbitrary representations are not identity inputs.

## Stable event fields

| Event | Stable fields |
|---|---|
| `pyo3_bindgen.cli.run` | `operation_id`, `source`, `check`, `output_requested`, `report_requested`, `analysis_requested`, `semantic_requested`, `precision_requested`; final events add `exit_class` and `operation_code`. |
| `generation completed` | Operation ID, selected model (`single`, `deduplicated`, or `flat`), pass/render counts, module and diagnostic totals, completeness, and aggregate discovery counts. |
| `pyo3_bindgen.publication.output` | Operation ID, target kind, bytes, hash, and durability on completion. |
| `analysis publication completed`, `semantic publication completed` | Operation ID, target kind, outcome, bytes, hash, and durability. |
| `report delivery completed` | Operation ID, target kind, recovery flag, and `published` or `failed` outcome. |
| `pyo3_bindgen.cli.doctor` / `doctor completed` | Whether initialization was requested, module count, exit class, and warning/error totals. |

Other stable fields and failure codes are defined by the
[CLI options](CONFIG_CLI_POLICY_MATRIX.md#process-analysis-controls). The CLI's
default filter enables warnings for capture and stub replay. Explicit `RUST_LOG` takes
precedence.

## Privacy and cardinality

Stable events use bounded source kinds, candidates, target kinds, outcomes, durability
values, and operation codes. They emit aggregate discovery counts, not per-module or
per-import series. They exclude raw paths, module origins, adapter type names, process and
thread IDs, and exception strings. Path-related INFO/WARN events use `path_hash` or
`parent_hash`. Reports and human error lines can include paths; they escape control and
bidirectional formatting characters to keep each diagnostic on one line.

Hashes and IDs are correlation data, not metric labels. Timing and resource measurements
belong in tracing; deterministic reports contain no timestamps or latency.

## CLI output and environment diagnosis

Only terminal stderr uses ANSI color. `NO_COLOR` disables it; the CLI ignores
`FORCE_COLOR`. Generated stdout and typed error output remain plain.

Doctor's default inspection does not initialize Python or import modules. An explicitly
requested probe runs in a fresh process with a 30-second default deadline (configurable
from 1 to 300 seconds), accepts at most 32 module names of 4,096 UTF-8 bytes each, and
retains at most 1 MiB per output stream. Trusted startup/import code can exceed the nominal
deadline or use memory and filesystem space; this is not a security sandbox. Doctor emits
no operation ID or generation report. Raw environment values, executable paths, module
names, captured output, and exception details are diagnostic data, not stable labels.
