# Resource limits

`GenerationBudget` applies to `Codegen::generate`, `generate_with_report`, `build`,
`build_with_report`, and `capture`. Set it with `Codegen::with_budget`. `Config` and the CLI
do not expose it. Tracking starts after source acquisition and registration; registration,
parsing, and file delivery are outside this budget.

### Limits

| Resource | Default | What counts |
|---|---:|---|
| Definitions | 100,000 | Modules, classes, enums and variants, aliases, functions, properties, and type variables. Imports and preludes are references. |
| Recursion depth | 32 | Module nesting, dotted paths, parsed types, and inheritance (always for external IR; for live classes only with deduplication). Module paths cap at 256 levels; type parsing at 64. |
| Model nodes | 1,000,000 | Domain entities and type-relation nodes in raw and normalized graphs. Derived analysis and selection graphs are checked separately against the same limit. |
| Canonical output | 512 MiB | Formatted Rust artifact bytes, or compact capture JSON including its newline. Exceeding the limit fails; generation does not try another model. |
| Wall time | 300 s | Cooperative checks during validation, lowering, dependency/context imports, normalization, and emission. The timer starts after acquisition and registration. |
| Peak RSS increase | 2 GiB | Increase in process-wide peak RSS from the generation baseline. Measured on supported Unix and Windows targets; default is unlimited where measurement is unavailable. |

A requested finite RSS limit fails with `ResourceMeasurementUnavailable` when the target
cannot measure it. Limit errors report the resource, phase, observed value, and limit.
Checks are cooperative, not hard deadlines. RSS is process-wide: memory used before the
baseline is not counted, and dependency imports during generation can raise the measured
peak. The delta neither attributes memory to one operation nor caps total process memory.

## Input and generation

The CLI reads external-IR input up to its inclusive byte limit plus one sentinel byte,
before decoding or hashing. The limit covers input bytes only. Generic `BindingSource`
adapters have no shared transport snapshot or byte budget. During decoding, raw bytes,
parser values, and `SchemaIr` may coexist; programmatic callers construct sources before
generation tracking.

Limits count structure and work, not wire bytes, parser storage, or allocator overhead.
The complete materialized graph is checked before recursive external-IR lowering, then the
normalized graph is checked again. Dotted paths and explicit nesting count the root and
obey the lower configured limit, up to 256 levels. Nested-class output also counts real
module paths, companion namespaces, and class-owner namespaces before building the Rust
tree. Annotation text is scanned linearly but is not counted as model nodes.

The output limit counts exact `prettyplease`-formatted Rust bytes, including inserted
`SAFETY` comments. Optional call builders add at most one builder and call-shape record per
callable and one supplied-value slot per finalized parameter; helper bytes count toward
output, but builders add no source definitions.

Capture has its own limits. Public capture starts tracking after registration, checks the
source graph and observations before projection, and applies `max_model_nodes` independently
to projection bookkeeping and projected `SchemaIr`. It checks wall time/RSS at phase
boundaries and every 128 projection visits. Metadata accepts at most 256 distribution names
(256 bytes each), 4,096-byte versions, and 256 provenance entries (256-byte keys and
4,096-byte values); failed, non-string, or oversized values remain unknown. Serialization
and hashing check at most every 64 KiB. The inclusive `CaptureOptions` byte limit defaults
to 64 MiB including the newline and is checked before buffer growth. `max_output_bytes` also
limits the envelope. Python callbacks cannot be preempted.

Analysis projection and selected-generation data each have their own `max_model_nodes`
accounting. Analysis output has an independent inclusive 64 MiB default, including its
newline; exceeding it returns `analysis_byte_limit_exceeded`. The finished Rust artifact
and report remain available, but partial analysis bytes are discarded. Semantic comparison
uses `ComparisonOptions`, not `GenerationBudget`; see the
[semantic comparison contract](CONFIG_CLI_POLICY_MATRIX.md#semantic-comparison).

## Optional finite type mappings

Literal/union mapping accepts at most eight normalized scalar union branches and 32 distinct
literal values per annotation. Larger annotations remain dynamic and include an analysis
explanation. Generated helper types and variants count toward model and output limits.

Overload metadata is capped at 64 MiB, 1,024 groups, 64 signatures per group, 4,096 total
signatures, 256 parameters per signature, 256 UTF-8 bytes per parameter name, and 4,096
bytes per callable path or annotation. Groups, signatures, and parameters count toward the
generation model limit before derived emission state is allocated.

Other type-family metadata inputs are capped at 64 MiB. Retained paths, annotations, names,
and strings are limited to 4,096 UTF-8 bytes. Async and nested tables retain at most 100,000
records; enum tables at most 100,000 enums and 100,000 members total. These input limits
are separate from terminal generation budgets, while consumed records and helper state
also count toward the model limit. Readers reject duplicate JSON keys and enforce bounded
depth, canonical identity, and cross-record consistency.

## Static stub acquisition

Stub acquisition defaults to 1,024 files, 8 MiB per file, 32 MiB total source, 100,000
syntax nodes per file, and nesting depth 64. `max_files` also caps explicit source roots.
Root handles do not count as acquired files. Bytes are counted while reading, including
imports, before parsing. Each read is capped at the smaller of the remaining total allowance
and the per-file limit, plus one byte to detect overflow. Duplicate/ambiguous identities and
symlinked paths are rejected; import traversal uses a visited set. Limits are fatal even in
partial mode, and no declaration is registered after a limit failure.

Import resolution checks each root for `module.pyi` and `module/__init__.pyi`. Probes have
no separate budget: missing imports acquire no file and do not count toward `max_files`.
Their total is indirectly limited by imports in acquired sources, but partial stubs with many
missing imports can cause many directory lookups. Keep roots short for untrusted trees.

Alias expansion counts emitted annotation bytes, not lookups. Cycles and replacement sizes
are resolved before allocation. Alias work is bounded by token lookups and graph visits;
dependency discovery tokenizes references once. Retained diagnostics cap at 100,000 records
and `max_total_bytes` of cumulative UTF-8 text. Exhaustion is an error, including in partial
mode.

Inheritance finalization uses `max_total_bytes` for separate ceilings on C3 paths/vectors,
graph/member facts plus copied inherited declarations, and traversal work. Charges happen
before retaining or cloning paths, names, signatures, annotations, and docstrings. C3 counts
UTF-8 path bytes and 24 units per vector slot, including temporary merge sequences; this is
a deterministic accounting unit, not process memory. Cycles, inconsistent C3 order, and
unresolved bases never produce guessed inherited callables. Exhaustion is fatal.

Tree-sitter allocates its syntax tree before node/depth checks. These limits bound accepted
input and traversal, not peak memory or a hard deadline. Callers processing hostile input
need process isolation. The ordinary generation budget applies separately to resulting IR;
stub parsing never executes Python.

The stub manifest has fixed reader limits independent of acquisition settings.
Serialization checks fields, schema depth, and encoded size before returning an envelope.
Programmatic output may be complete yet too large for `StubOutput::to_json`. Reader limits
do not clamp `StubLimits`; unrepresentable overload groups are diagnosed and omitted before
producer completeness is decided.

## Browser playground

- Source input: 16 MiB UTF-8 total. Asset chunks: 16 MiB each, checked against declared size and hash.
- Compile/runtime: five-minute overall deadline plus worker-phase deadlines. Verified gzip is decompressed before tar extraction. Archive limit: 512 MiB; staged file: 16 MiB.
- Guest memory: 1 GiB resident, shared by linking and Python. Total browser memory is not bounded.
- Idle/cache: release worker and caches after five idle minutes; retain only the latest successful linked module (16 MiB).
- Shared Python links: 16,000 encoded characters, 1 MiB decoded UTF-8, and 10,000 lines. Enforce limits before encoding or decoding. Local edits are unrestricted.
