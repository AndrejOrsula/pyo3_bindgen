# Generation resource budgets

`GenerationBudget` bounds the canonical generation phase reached by terminal
`Codegen::generate`, `generate_with_report`, `build`, `build_with_report`, or `capture`. It does not bound the
whole `build` call: publication planning, path validation, and publication-session lock acquisition
happen before budget tracking, while output and any report-file filesystem delivery happen after
generation. Lock acquisition never waits for a holder: a build whose output, report, or sidecar
is locked by another active publication of the same user on the same host that resolves the same
lock root fails at once with an "is locked by active process" error (on Windows, acquisition
retries a lock file that is pending deletion at most 32 times, 1 ms apart). Locks do not exclude other users,
other hosts, or processes that resolve a different lock root. Pre-generation source acquisition
and parser/materialization are also outside the budget; live work performed inside terminal generation falls within the measured
phase and its cooperative checks. Select it with `Codegen::with_budget`; it is intentionally
separate from `Config` and has no CLI flag.

The limits cover generation after source acquisition, not every allocation made by the process.
The boundaries are:

- **Transport:** For CLI external IR, the reader is given a `limit + 1` byte sentinel window. The
  CLI rejects `raw_bytes.len() > limit` before JSON decoding or hashing, so `limit` is the accepted
  maximum; an oversized input can be retained transiently with that one sentinel byte. This
  transport check does not bound parser working memory or the decoded graph. `BindingSource` has
  no transport receipt or transport-byte budget.
- **Bare IR warnings:** Unknown-field warnings from bare CLI IR input retain the
  first 256 paths in encounter order and keep an exact aggregate warning count; further paths are
  counted but never stored. When the count exceeds the retained paths, the report adds one
  `ir_bare_unknown_field_summary` diagnostic (`count=N;retained=256;truncated=true`) and
  generation continues. With `--deny-warnings`, decoding retains only the first unknown-field
  path, and the CLI rejects the input after decoding and before normalization or generation.
- **Parser and materialization:** Decoding can hold raw bytes, parser values, and the resulting
  `SchemaIr` at the same time, so materialized memory can exceed the raw-byte cap. Programmatic
  callers and `BindingSource` adapters provide an already-materialized source; source construction,
  custom acquisition, and any pre-operation allocation needed to retain it occur outside
  `GenerationBudget`.
- **Structural generation:** The generation budget checks the complete materialized graph before
  recursive external-IR validation/lowering, and checks the normalized graph again. These
  are iterative shape/count checks, not byte limits over the wire, parser values, or allocator
  overhead. With nested classes enabled, recursion depth includes the real module path,
  the companion namespace, and each class-owner namespace segment. Check this depth before
  constructing the recursive Rust namespace tree; flat `ClassIr` records do not bypass it.
  External-IR C3 validation charges every linearization node (each class and its ancestors) to
  `ModelNodes` in the `Validation` phase and checks wall time and RSS at each C3 work charge
  that reaches a new multiple of 256 cumulative work units while building and merging
  linearizations. C3 work units and retained bytes are also capped, at the `ModelNodes` limit
  and 256 times it; exhausting either is reported as `ModelNodes` in `Validation`, so a wide
  multiple-inheritance schema can stop before its linearizations reach the node count. This
  charge is separate from the later normalized-graph check. A schema with
  only single inheritance skips C3 linearization, because it is always consistent. Validation
  also checks wall time and RSS after every 256 model nodes it charges and, as a separate
  cumulative count, at each new multiple of 256 traversal units. One unit is counted per
  visited module (including the submodule-depth preflight and the root-support scans), class,
  method, function, property, enum, type variable, import, prelude name, direct base, callable
  parameter, inheritance-graph entry, and inheritance-traversal step; each prelude name also
  counts the declarations and imports of its module that it scans. Some counts are charged as
  one batch before the scan they measure (a callable's parameters, a class's direct bases, a
  module's imports or prelude, a prelude name's declarations, a C3 merge sequence); a batch that spans several
  multiples of 256 checks once, before its scan. Every check is cooperative, not a hard
  deadline. Sorting the inheritance roots and deriving nested-class owners (bounded by the fixed
  nested-metadata ceilings) are each followed by one check. Scans of one annotation's text are
  linear in that text and are not counted. Import resolution builds one schema-wide index of
  definition paths and import prefixes, charging index construction and each traversed
  import-chain step to validation work. Resolution preserves longest-prefix, ambiguity, cycle, and
  chain-depth semantics instead of rescanning the complete schema at each lookup.
- **Output:** The canonical-output limit applies to emitted artifact bytes after `prettyplease`
  formatting and generated `SAFETY` comments are materialized from the single normalized model. An
  oversized result fails generation; no alternate model is tried.
- **Optional call builders:** One builder per callable (not per optional-argument subset), one
  call-shape record and at most one supplied-value slot per finalized parameter. Helper bytes count
  toward the canonical-output limit; they add no source definitions.
- **Capture acquisition:** Retained ownership/overload observations hold one key and fixed-size
  states per observed definition, callable, or property accessor; no overload bodies, qualified-name
  text, or exception messages. Qualified names above 4,096 UTF-8 bytes produce an unavailable
  observation. Registration stays outside the terminal budget.
- **Public capture:** The capture terminal starts a fresh tracker after registration and checks
  graph structure and observation cardinality before dependency work and again before projection.
  The 256-level explicit-submodule hard guard applies even when the configurable limit is raised.
  Derived projection bookkeeping and the projected `SchemaIr` have independent `max_model_nodes`
  checks; wall/RSS is checked at phase boundaries and every 128 projection visits. Runtime/package
  metadata is bounded: at most 256 requested distribution names of 256 bytes, 4,096-byte versions,
  and 256 caller provenance entries with 256-byte keys and 4,096-byte values; failed, non-string,
  or oversized values stay unknown. Serialization and hashing checkpoint at most every 64 KiB. The
  inclusive `CaptureOptions` maximum defaults to 64 MiB including the final newline and is checked
  before buffer growth (`capture_byte_limit_exceeded`); `max_output_bytes` also limits the
  envelope. Python callbacks cannot be preempted by these checks.
- **Capture replay metadata:** Interpretation runs inside the CLI's bounded external-IR
  acquisition, sharing its raw-byte and JSON-depth limits, and adds at most three report diagnostics.
- **Observed analysis:** The opt-in result is projected once, after selection and strict
  completeness, inside the same terminal-generation tracker. `max_model_nodes` also
  bounds this derived graph independently of the raw/normalized checks: one node per
  canonical position, contextual mapping, retained component, emitted location and
  explicit export edge. Overload source locations are sorted and deduplicated before they
  are charged, matching enum-mapping location accounting. Annotation fields, reason flags,
  strings and enum labels do not add nodes. Check before appending each entity, with cooperative
  wall/RSS checks at entry, every 128 entities and completion. Failures use `ModelNodes` at `Emission`.
  This is a work/shape limit, not a byte cap or allocator accounting.
- **Precision policy:** Filter state is checked against `max_model_nodes` before allocation; scoped
  projection uses the ordinary derived-graph count. Matching and assessment share the terminal
  wall/RSS tracker, checked at entry, every 128 comparisons/component visits, and completion.
- **Analysis sidecar:** Hashing and serialization run under the terminal tracker after precision
  acceptance. `AnalysisOutputOptions` sets an independent inclusive serialized-byte maximum
  (default 64 MiB including the final newline), checked before appending
  (`analysis_byte_limit_exceeded`); wall/RSS checkpoints run at most every 64 KiB. Filesystem
  publication is outside generation tracking. A byte-limit failure retains the already
  completed Rust artifact and report until the error is dropped, including when wrapped
  by selection output. The partial sidecar and analysis graph are not retained. No second
  generation or unbounded serialization is needed for an explicit Rust-only fallback.
- **Selected generation:** Selection retains all ordinary definition/depth/model checks. Roots,
  derived inventories, the selected projection, closure states, reference edges, and predecessor
  explanations have independent `max_model_nodes` accounting, checked before insertion, with
  wall/RSS checkpoints at entry, every 128 visits, and completion. Blocked-availability lookup
  probes the requested path and its ancestors in the blocked-prefix index, charging each prefix
  probe as selection work; it does not scan every blocked fact per declaration. Inherited-scope
  lookup paths are indexed once while inherited declarations are built. Charge each index insertion
  and each resulting scope-member edge to selection accounting instead of rescanning all
  declarations for every class. Root alias scans charge each inspected alias, including
  nonmatching entries, before continuing the scan. The selected projection shares
  the terminal wall/RSS tracker; structural, output, wall/RSS, and measurement-unavailable failures
  fail the operation. Counters measure cumulative work, not peak live allocation. The semantic result's
  compact JSON has an independent inclusive 64 MiB ceiling, checked before buffer growth, with
  checkpoints at most every 64 KiB.
- **Semantic comparison:** Uses `ComparisonOptions`, not `GenerationBudget`; see
  [semantic comparison](CONFIG_CLI_POLICY_MATRIX.md#semantic-comparison).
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
| Recursion depth | 32 | Maximum explicit module nesting or dotted-path expansion, parsed type-relation depth, and class-inheritance chain in external IR or live acquisition with inherited-member deduplication enabled. Dotted module paths and explicit submodule nesting share the same 256-level hard ceiling, even when this configurable limit is raised. Non-deduplicated live acquisition retains direct-base identity but does not materialize a transitive hierarchy for this limit. Existing parser hard guards remain last-resort ceilings above this default. |
| Normalized model nodes | 1,000,000 | Domain entities and type-relation nodes in the complete raw or normalized graph; field labels and string bytes are not nodes. |
| Canonical output | 512 MiB | Exact `prettyplease`-formatted Rust bytes from the single normalized model, or capture's compact JSON envelope including its newline. Oversize fails the operation. |
| Wall time | 300 s | Cooperative elapsed time checked at validation, lowering, the terminal live dependency/context checkpoint, normalization, and emission seams. Initial source acquisition/registration precedes this timer. |
| Peak RSS delta | 2 GiB | Increase in process high-water RSS after the terminal-generation baseline, using `getrusage` on supported Unix targets (Linux, Android, macOS, and the BSDs) and `K32GetProcessMemoryInfo` on Windows. On any other target the default is `None`, so peak RSS is unbounded there. |

Structural limits are measured by iterative graph walks, without serializing or recursively cloning
the graph. Here, "raw external IR" means the already-materialized `SchemaIr`, not its JSON bytes or
parser representation. The raw graph is checked before recursive validation and before dotted
module names are recursively canonicalized, then again against the normalized candidate set. Raw
metering combines each dotted or explicitly nested module depth with its direct member/type depth;
neither dimension can hide an over-limit combined shape until normalization.
The dotted-segment depth check is iterative and applies the 256-level hard ceiling before recursive
canonicalization, using `RecursionDepth` in `Validation`; the configurable recursion limit remains
effective below that ceiling. Explicit nesting and dotted segments use the same depth convention,
including the root module level.
Raw annotation node metering is conservative: delimiters and element separators
account for tuple/callable width, array dimensions, and PEP-604 branches before
type lowering. Punctuation inside opaque metadata may be overcounted; normalized
node counts remain a separate check. A 256-level explicit submodule hard ceiling
is checked iteratively before recursive indexing even when the configurable
budget is raised. Registration rejection, raw-state validation failure, and disposal
drain nested modules iteratively, including when an unused `Codegen` is dropped.
Wall/RSS failures fail the operation. Every failure
is typed: `ResourceLimitExceeded` carries `ResourceKind`,
`ResourcePhase`, observed value, and limit. A requested finite RSS limit on an unsupported target
returns `ResourceMeasurementUnavailable` instead of silently disabling enforcement.

Scale workloads and their deterministic work oracles live in
[`scale_workloads.rs`](../crates/pyo3_bindgen_engine/tests/scale_workloads.rs). With benchmark
authorization, time them with `cargo bench -p pyo3_bindgen_engine --bench scale` and measure
isolated child-process RSS with `cargo test -p pyo3_bindgen_engine --test scale_workloads isolated_scale_resource_matrix -- --ignored --nocapture --test-threads=1`. The NumPy row requires
`numpy==2.2.4`. Elapsed time and RSS are evidence, never exact assertions.

## Optional finite type mappings

The literal/union family accepts at most eight normalized scalar union branches
and 32 distinct literal values per annotation. These are representation caps:
larger annotations keep a dynamic mapping and its analysis explanation. Parsing
still obeys the enclosing acquisition and model limits. Generated helper types
and variants count toward existing model/output budgets; sharing an equal helper
does not hide unbounded acquisition work. The opt-in adds no background process
or unbounded cache.

Overload metadata has an inclusive 64 MiB parser input cap, at most 1,024 groups,
64 signatures per group and 4,096 signatures in total, 256 parameters per
signature, 256 UTF-8 bytes per parameter name, and 4,096 bytes per callable path
or annotation. Charge each group, signature, and parameter to the generation
model budget before allocating derived emission state. Generated entries,
builders, and correlated analysis also use the ordinary model/output budgets.

Other type-family metadata readers cap each input at 64 MiB and each retained
path, annotation, name, or string value at 4,096 UTF-8 bytes. Async and nested
tables retain at most 100,000 records; enum tables retain at most 100,000 enums
and 100,000 members in total. These are acquisition caps, independent of the
terminal generation budget. Records, enum members, and derived helper state also
count toward the ordinary model budget when generation consumes them. JSON depth
remains bounded and duplicate object keys are rejected before interpretation.
Before recursively serializing a supplied `SchemaIr` for metadata association,
an iterative preflight enforces the existing 256-level explicit-module ceiling.
JSON Schema oracles check closed structure and character-count ceilings; readers
add the UTF-8 byte limits, canonical identity checks, and cross-record semantics
that the schema alone does not establish.
Analysis charges every retained enum mapping, enum mapping Rust location, and
enum-reference record as a model node. Overload Rust locations are sorted and
deduplicated before model-node charging, so duplicate input locations add no
retained-location nodes. Path-component indices and strings remain
subject to their existing field/output limits rather than adding separate nodes.

## Static stub acquisition

The total-source byte limit separately caps cumulative bytes scanned and positive
growth when expanding annotation aliases. Expansion bytes charge only positive growth in emitted
annotation text; a missing alias or lookup alone consumes no expansion-byte allowance. Resolve
alias cycles explicitly and compute replacement sizes before allocation; limit exhaustion is a hard
producer error even in partial mode. Tokenized alias lookup has a separate bounded work allowance
charged by identifier-token lookups and graph visits, not by scanning every alias spelling for every
definition. Alias dependency discovery tokenizes references once and uses bounded graph walks.
Retained diagnostics
have a hard cap of 100,000 records and a separate cumulative UTF-8 text-byte cap
equal to `max_total_bytes`; either cap is a hard producer error in partial mode too.

Inheritance finalization uses `max_total_bytes` as independent ceilings for cumulative
C3 path/vector accounting, non-C3 graph/member facts plus copied inherited
declaration bytes, and deterministic traversal work. Charge paths, names, signatures, annotations, and docstrings
before retaining or cloning them, and use checked accounting. These are independent
of the alias-expansion and diagnostic budgets. C3 charges UTF-8 path bytes and a
fixed 24 units per vector slot, including temporary merge sequences; the logical
slot cost is target-independent and does not claim exact process memory usage.
Cycles, inconsistent C3 order, and
unresolved bases never produce guessed inherited callables. Resource exhaustion
is a hard failure even in partial mode. The shared C3 helper retains the existing
unlimited normalization policy outside stub production; ordinary generation
budgets remain owned by generation.

`StubLimits` separately bounds acquisition: by default 1,024 files, 8 MiB per
file, 32 MiB total source, 100,000 syntax nodes per file, and nesting depth 64.
The `max_files` value also independently caps the number of explicit source
roots, bounding the directory handles retained before file discovery. Root
handles do not consume the distinct acquired-file count.
Count bytes while reading (including sources reached through imports), before
parsing. Each read is capped at `min(max_file_bytes, max_total_bytes - bytes_already_read) + 1`;
the extra byte is the overflow sentinel. Aggregate overflow therefore reads at most one byte
beyond the remaining total allowance. Reject duplicate/ambiguous identities and symlinked paths; traverse
imports with a visited set and the same file/byte budget. Use iterative syntax
walking and bounded alias resolution. No declaration is registered after a
limit failure, and partial mode cannot convert a limit failure into success.

Import resolution probes each source root for `module.pyi` and
`module/__init__.pyi`. Probes have no budget of their own: an unresolved import
acquires no file, so it does not count against `max_files`. Their number is
bounded only indirectly, by the imports that fit in the acquired sources (file
count, bytes, and syntax nodes) times the number of roots. In partial mode a
stub with many missing imports therefore costs many directory lookups; keep the
root list short for untrusted stub trees.

The stub manifest has fixed reader limits independent of configurable
acquisition limits. Serialization checks the source and diagnostic fields, schema
depth, and the exact encoded manifest size before returning an envelope. An output
may be complete for programmatic use while exceeding those transport limits;
`StubOutput::to_json` then returns an error. Reader limits do not silently clamp
`StubLimits`. Overload facts must also fit their shared reader and lowering limits;
unrepresentable groups are diagnosed and omitted before producer completeness is
decided, as described in the producer contract.

Tree-sitter allocates its syntax tree before node/depth validation. These limits
bound accepted input and traversal, not whole-process peak memory or a hard wall
deadline; process isolation belongs to callers handling hostile input. The
ordinary `GenerationBudget` applies independently when the resulting IR is
generated. Source-profile selection and parsing never execute Python.

## External-IR service example

The unpublished Linux example treats every request as hostile JSON. It accepts
only the existing strict IR envelope; it never executes submitted Python or Rust.
Limits cover the complete job, including parsing and publication of its response:
1 MiB request, 5,000 definitions, 100,000 model nodes, depth 32, 8 MiB Rust,
16 MiB encoded response, 10 seconds, 512 MiB cgroup memory with swap disabled,
64 MiB aggregate writable tmpfs, 128 KiB diagnostics per stream, two running jobs,
and sixteen queued jobs. Queue residence has a separate bounded timeout;
cancellation removes queued work or kills and reaps every running descendant.

Each job is a transient user service with cgroup memory/task limits, a runtime
deadline, and control-group termination. Inside rootless Bubblewrap, a nested
user/mount namespace mounts the private tmpfs with its explicit size before
dropping all capabilities. Only the fixed worker and required runtime libraries
are exposed read-only; network and host home directories are unavailable.
Before parsing a request, the fixed worker installs a seccomp filter with
`no_new_privs` that denies new namespaces and mount operations. Preflight checks
the active filter and actual denials, alongside read-only root and writable-tmpfs
enforcement. A cleanup failure or worker-task panic stops admission before a
concurrency permit can be reused.
The backend must verify effective cgroup/filesystem limits and fail closed when
the user manager, delegation, namespace tools, or enforcement are unavailable.
Per-process `RLIMIT_AS`, `RLIMIT_FSIZE`, and the generator's RSS delta are not
substitutes for these aggregate bounds. OOM, timeout, cancellation, and shutdown
all require confirmed process-group cleanup before a concurrency slot is reused.
Responses and downloads use a fixed artifact manifest; request paths never reach
the filesystem, and all generated text is rendered as text.

## Environment diagnosis probes

Doctor's default metadata inspection performs no Python initialization or module
imports. An explicitly requested initialization/import probe runs in a fresh
process with a 30-second default deadline, configurable from 1 through 300 seconds.
Limit requests to 32 module names of at most 4096 UTF-8 bytes each. The probe's
stdout and stderr are anonymous pipes, each drained by its own parent reader thread
into memory. A reader retains at most 1 MiB plus one sentinel byte; the sentinel
marks the stream as oversized, and that reader then closes its pipe end, so later
writes by the probe or its descendants fail instead of growing the capture. No
capture touches the filesystem. The parent polls direct-child completion and both
readers; oversized or malformed protocol output cannot be accepted as success.

These are an elapsed-time guard and exact retained-output limits, separate from
`GenerationBudget`. Scheduling, process startup, termination and pipe draining can
exceed the nominal deadline. The guards do not bound Python memory, files written
by trusted startup/import code or descendant process lifetime. On timeout or output
failure the parent kills the direct probe and polls at most five more seconds to
reap it; unconfirmed termination is a `probe_cleanup_failed` error. After the direct
probe stops, the parent waits at most five more seconds for both streams to close.
A stream that a descendant keeps open past that grace fails the inspection with
`probe_io_failed` and reports the bytes read so far; the parent neither waits for
nor terminates descendants. On Unix the readers wait for pipe data in 20 ms poll
steps, so once the grace passes each reader stops and closes its pipe end, and the
descendant's later writes to it fail. Elsewhere such a reader stays blocked until
the descendant closes the stream or the doctor process exits.

The parent passes its deadline to the probe, which enforces it as well, measured
from its own later start: a probe whose parent is gone, or one started directly
through the private transport, exits with status 1 one second after that deadline
passes. The parent's earlier deadline still decides the reported `probe_timeout`. The probe
executes trusted code and is not a security sandbox.
