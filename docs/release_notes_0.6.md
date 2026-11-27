# pyo3_bindgen 0.6 Release Notes

Version 0.6 restores the generator around PyO3 0.30, makes generated artifacts
and reports reproducible, and adds an external-IR input path that executes no
Python. It also adds environment diagnosis, type explanations and precision
policy, optional call builders, trusted capture/replay, and symbol selection.
Generated code checked in from an older release must be regenerated. The external-IR
path retains the generator's ordinary PyO3 build/link requirements.

## Compatibility

- Generated bindings target the PyO3 `0.30` API and the workspace pins
  `pyo3 = 0.30.1`. A crate that depends on `pyo3_bindgen` (the facade or the
  macro) shares one PyO3 with it, because PyO3 links Python once per build graph.
- All workspace crates use Rust edition 2024 and require Rust 1.85; version 0.5.0
  required Rust 1.74. CI also checks stable and beta.
- The live-introspection surface targets CPython 3.9 through 3.14; Linux CI
  configures 3.9, 3.10, 3.14, and free-threaded 3.14. Python 3.8 support is dropped,
  because PyO3 0.30 requires Python 3.9. Windows and macOS are checked by
  cross-compilation only; native Windows/macOS/UNC path, ACL, locking,
  replacement, and durability behavior is unverified.
- Python 3.14 deferred annotations use public `annotationlib.Format.STRING`
  introspection, preserving callable shape and typed lowering. Python may execute
  annotation metadata even in STRING mode; live introspection requires trusted
  inputs and is not side-effect-free. The generator does not evaluate captured
  annotation strings. See the
  [Python annotation security guidance](https://docs.python.org/3.14/library/annotationlib.html#security-implications-of-introspecting-annotations).
- The `abi3-py310` configuration and the optional NumPy and complex mappings are
  tested separately.
- PyO3 cannot initialize an embedded PyPy or GraalPy interpreter, so live module
  introspection and `import_python!` are not supported there. The Python-free
  `--ir` path runs on PyPy 3.11 and compiles for GraalPy.
- Gymnasium dogfood is compatibility evidence, not product policy; the generator
  remains generic and package-agnostic.

## New workflows

The [README](../README.md) has executable tutorials for each workflow; the
[configuration matrix](CONFIG_CLI_POLICY_MATRIX.md) defines every option.

- **Diagnose an environment:** `pyo3_bindgen doctor [--json]` reports generator,
  PyO3, compiler, target, linked-Python, and feature details without initializing
  Python. `--initialize` and `--module-name` run trusted Python in a bounded child.
- **Inspect type mappings.** `Codegen::generate_artifact_with_analysis` returns
  in-memory analysis. `--analysis PATH` writes JSON with optional type
  families when enabled. `--precision-budget N`, `--precision-reason`, and
  `--precision-symbol` reject excessive fallbacks before publication.
- **Build calls with optional arguments:** `GenerationOptions::new().with_call_builders(true)`
  or `--call-builders` adds typed builders without changing ordinary signatures.
  Omission uses Python's default, unlike Rust `None`.
- **Capture and replay:** `Codegen::capture` or `pyo3_bindgen capture` records an
  external-IR envelope from trusted live input. Strict capture rejects losses;
  partial capture records them. `--ir` replay runs no Python during generation,
  but generated calls need the real module at runtime. Capture maps overload
  annotations by source position when receiver removal shifts indexes.
- **Select and compare symbols.** `Codegen::with_selection` or repeatable `--root`
  emits requested symbols and dependencies. Live selection still imports
  modules. `--semantic-manifest PATH` records the interface.
  `pyo3_bindgen compare OLD NEW` classifies Rust and Python calling changes.
  Manifests describe ordinary signatures when overloads exist. `capture()` rejects
  semantic selection and captures the full interface. Reapply existing options
  after live registration; new observations cannot be enabled.
  Unsupported requested overload metadata fails when overload generation is enabled.

## Generated API breakage

### Rust library API

These changes affect crates that call the generator as a library (`pyo3_bindgen`,
`pyo3_bindgen_engine`). They do not change generated bindings, reports, wire formats or
the CLI.

- `PyBindgenError` gains the `ResourceLimitExceeded` and `ResourceMeasurementUnavailable`
  variants.
- The enums `PyBindgenError`, `StubFailure`, `ResourceKind`, `ResourcePhase` and
  `DiagnosticSeverity` are `#[non_exhaustive]`: a `match` on one of them needs a wildcard
  arm, so that a later variant is not a breaking change.
- The output and report structs `GeneratedArtifact`, `GenerationWork`,
  `GeneratedBindings`, `GenerationReportDocument`, `GeneratorMetadata`, `PythonMetadata`,
  `ModuleReport`, `EnumReport`, `EnumVariantReport`, `EnumAliasReport`, `GeneratedCounts`,
  `GenerationDiagnostic`, `OutputMetadata`, `ResourceLimitExceeded`,
  `ResourceMeasurementUnavailable` and `EnumVariantPlan` are `#[non_exhaustive]`: code
  outside the engine reads their fields but cannot build them with a struct literal or
  match them without `..`. Build a diagnostic with the new `GenerationDiagnostic::new`.
  `GenerationReport`, `Config`, `GenerationBudget` and the external-IR types stay
  exhaustive and are still built with literals and `..` updates.
- `StubTargetProfile::new` is renamed `StubTargetProfile::try_new` (feature `stubs`),
  because it returns a `Result`.
- Pure public functions are `#[must_use]`; a call that discards such a result now warns.

### Generated bindings

The output now follows PyO3 0.30's `Bound`, `Borrowed`, `FromPyObject`, and
`IntoPyObject` APIs. Regeneration can therefore change imports, conversion impls,
method signatures, helper names, enum types, and formatted bytes. Treat a
regenerated diff as an API migration and compile downstream crates before
accepting it. In particular, `bind`, `as_any`, and `clone_ref` moved off each
deduplicated wrapper's inherent `impl` onto the shared `PyObjectBase` /
`PyTypeMarker` traits, so call sites must bring those traits into scope.
`from_py_any` and `into_py_any` stay inherent under every model (see "Wrapper
semantics").

Live generation now preserves method-trait inheritance by default for every
emitted base relationship. Concrete calls such as `circle.describe(py)` use
inherent forwarders and need no method-trait import; generic code can use the
base trait, for example `T: ShapeMethods`, with a generated `Circle`. This changes
the generated interface for hierarchies and may change generated bytes and
hashes, so review regenerated code and compile downstream callers. Explicitly
setting `deduplicate_inherited_members` to `false` retains
the legacy flat interface. When deduplication stays enabled and
`generate_inherent_forwarders` is disabled, call inherited methods through their
declaring traits; generic calls with colliding trait methods may require UFCS.
External IR always uses the deduplicated hierarchy.

Fixed tuple annotations with more than 12 elements now use checked Python tuple
handles because PyO3 0.30.1 has no native tuple conversion for that arity. Arity
2–12 remains native; empty, singleton, variadic, and PEP 646 unpacked tuples use
the tuple handle mapping. Oversized tuple elements and lengths are opaque to the
generated signature. Inspect the handle explicitly when an application needs
those checks.

Dict handle parameters (untyped dictionaries, or ones whose key or value type has
no Rust mapping) and their property setters now accept
`impl ::pyo3::IntoPyObject<'py, Target = ::pyo3::types::PyDict>` instead of
`impl IntoPyDict<'py>`, and no longer copy their argument. Passing a
`Bound<PyDict>` preserves the caller's dictionary identity, so Python-side
mutations remain visible; `HashMap` and `BTreeMap` continue to convert, while
sequences of pairs no longer satisfy the bound. Optional dict handles keep their
`Option<Bound<PyDict>>` shape and `None` behavior and now pass the caller's
dictionary through as well. Typed `HashMap` parameters and synthetic `**kwargs`
are unchanged. This is a generated consumer API change.

Live `Annotated[T, ...]` containers now lower as `T`, and postponed annotations resolve imported
names such as `pathlib.Path` and bare `typing.List`, `Dict`, and `Tuple` from the module namespace
without evaluating annotation strings. `typing.AbstractSet` remains a standard-library type even
when the Python module defines a local `Set`. String values inside `Literal[...]` are treated as
literal data, not annotation expressions. A postponed annotation that names a module-global type is
captured and lowered under that type's qualified path, such as `typing.Literal[...]` or the origin
class of a renamed import, so capture text and report identities change for those modules. On
Python 3.14 a renamed imported class annotation therefore keeps its typed wrapper instead of
degrading to `Bound<PyAny>`. Overload entry points for Python attributes that are not Rust
identifiers use the sanitized member name, such as `f_my_f_overload_0`, and stub import aliases no
longer rewrite dotted attribute segments, so `torch.Tensor` stays `torch.Tensor`.

Generated callables declare `<'py>` only when a parameter or result type also borrows the
interpreter lifetime; otherwise they take `Python<'_>`. Both spellings declare the same
late-bound lifetime, so call sites are unaffected and semantic manifest comparison treats
the two as equal. `#[automatically_derived]` now marks only trait implementations, as Rust
reserves it for them. The module's lint allowance also covers `missing_docs`, Clippy
restriction lints, and rustdoc lints, so consumers with strict lint policies compile the
generated module unchanged.

Generated method traits remain dyn-compatible when they contain members with argument-position
`impl Trait`; those members add `where Self: Sized` and cannot be called through `dyn`. Methods
with concrete argument types or lifetime-only generics remain callable through `dyn`. The shared
generic checked-downcast methods also require sized receivers.
Callers of `try_downcast` and `downcast` that used `?Sized` bounds must use sized receivers or
perform a checked conversion through the concrete target wrapper's `from_py_any` or `FromPyObject`.
Rust 1.85 does not support trait upcasting. Call builders apply the same receiver bound when a
required argument is opaque; optional opaque builder setters remain inherent methods. These
signature changes affect generated APIs, so regenerate and compile consumers that call the methods
through generic bounds or trait objects.

Generated documentation keeps a docstring's body: after the summary paragraph, the body is
emitted in a `text` code fence with its common indentation and trailing whitespace
removed, so Python examples, argument lists, and tables keep their layout and never
become Rust doctests.
Earlier releases trimmed every line and collapsed whitespace. Regeneration changes
documentation bytes and output hashes for docstrings with a body; items and signatures do
not change.

## Wrapper semantics

Each generated Python class is an owning newtype around `Py<PyAny>`.
`from_py_any` and `FromPyObject` verify the concrete Python class at runtime and
return `PyTypeError` on mismatch. `bind`/`as_any` borrow the object under a
`Python<'py>` token, `clone_ref` performs an explicit Python reference-counted
clone, and `into_py_any` transfers ownership. Owned and borrowed wrappers
implement PyO3 0.30 `IntoPyObject`; generated constructors, methods, and property
accessors preserve Python exceptions as `PyResult` instead of hiding failures.
Descriptor inspection preserves instance, static, and class-method semantics,
including built-in class-method descriptors. External IR uses Python's bound
class-method signature and requires explicit positional receivers only for
instance methods, constructors, and callable objects.

Where the wrapper boilerplate lives depends on the object model. A **flat**
wrapper (the non-deduplicated live path, or a live class with no in-scope
ancestor or descendant) carries all five helpers as inherent methods, unchanged.
A **deduplicated** wrapper (external IR, and live classes in a deduplicated
hierarchy) already implements the generated root trait `PyObjectBase` and the
type marker `PyTypeMarker`, so three class-independent helpers are emitted
once as `#[inline]` default methods there instead of once per class:
`PyObjectBase::bind`, `PyObjectBase::as_any` and `PyTypeMarker::clone_ref`
(`PyTypeMarker` therefore now requires `PyObjectBase`). Both traits are `pub` at
the generated root (the same place the `*Methods` traits are reachable from), so
a consumer writes `use bindings::{PyObjectBase as _, PyTypeMarker as _};` to
call them. The behavior of all three is unchanged.

`from_py_any` and `into_py_any` stay **inherent** on every wrapper under both
models; an inherent `into_py_any` avoids ambiguity (`E0034`) with PyO3's blanket
`IntoPyObjectExt`. Generic code over the marker trait uses
`PyTypeMarker::__into_obj`.

Generated direct class and mirror-enum arguments borrow their type as `&Class` or `&Enum`; returned
values remain owned. For static-stub input, undecorated Python `__new__` is classified as static
and keeps its explicit `cls` argument. Undecorated `__init_subclass__` and `__class_getitem__` are
classified as class methods and bind/remove `cls`. Explicit `@classmethod` and `@staticmethod`
decorators take precedence. Authored external IR uses its supplied method kind, and live capture
follows runtime descriptor binding. `__init__` remains the generated constructor. See the
[Python data model](https://docs.python.org/3.10/reference/datamodel.html#object.__new__),
[`__init_subclass__`](https://docs.python.org/3.10/reference/datamodel.html#object.__init_subclass__),
and [`__class_getitem__`](https://docs.python.org/3.10/reference/datamodel.html#object.__class_getitem__).

Static stubs now retain inherited constructors and static/class methods on child
wrappers according to C3 lookup, with declaring-module annotation resolution and
child classmethod dispatch. Ordinary annotated stub fields gain setters; explicit
`Final` and `ClassVar` fields expose typed getter-only instance views. These views
do not enforce Python runtime immutability. Regenerate and review the added
methods and corrected signatures before adopting them.

The [handwritten wallet example](../examples/typed_wrapper.rs) demonstrates named,
fallible wrapping of existing Python objects, application validation of acquired
and returned handles, and borrowed composition with generated calls. Domain
validation and contextual error policy remain outside generated bindings.

External-IR `PyCollection<T>` adds `get_item(py, key) -> PyResult<T>` for PyO3-convertible keys
and `try_iter(py) -> PyResult<impl Iterator<Item = PyResult<T>>>`. Both preserve lookup or item
conversion errors; Python indexing includes negative sequence indexes. `try_iter` converts lazily,
owns the Python iterator, and remains tied to its Python attachment while being able to outlive the
wrapper. The existing eager `iter`, `get`, and `get_by_key` methods remain available.

The external-IR class wrapper is `#[repr(transparent)]`, which supports its
generated zero-cost ancestor upcasts. External IR provides each class's direct
bases in declaration order; the engine validates them and expands the full
nearest-first transitive ancestry. Every base must resolve to another generated
class. Missing, non-class, and cyclic ancestry is rejected before code emission.

## Enum mirror behavior

Closed `Enum`, `IntEnum`, and `StrEnum` classes become Rust enums. Canonical
Python members become variants; Python aliases become associated constants that
point at the canonical variant. `as_py_name` and `from_py_name` preserve the
Python spelling, including aliases, and PyO3 conversions import the actual enum
class and validate its runtime type. Conversion never silently substitutes a
string. A consumer whose Python representation has no importable backing enum
class (external IR only, e.g. Blender RNA enum properties) opts an enum into
round-tripping through its member name string instead, via the document-wide
`--enum-string-backed` flag or the equivalent per-enum `EnumIr::string_backed`
field; either source enables it (logical OR) for a given enum, and the field
lets one document mix string-backed and class-backed enums.

A live `Flag`/`IntFlag` class is a value type rather than a fixed set of names, so
it mirrors as a **value newtype struct** over `u64` instead of a Rust `enum`.
Every canonical member becomes a bit-valued associated constant (composite members
such as `RW = 3` included) and every alias becomes a constant pointing at its
canonical target; constants keep the same identifier convention as plain-mirror
variants. The struct exposes `value`, `contains` and `is_empty` (all `const fn`)
plus `core::ops::BitOr`, `BitAnd` and `BitXor` for union, intersection and
symmetric difference. Their assignment variants `BitOrAssign`, `BitAndAssign`,
and `BitXorAssign` support `|=`, `&=`, and `^=` on both closed mirrors and enabled
rich flag wrappers. Two omissions are deliberate:

- **No `core::ops::Not`.** The complement of a flag set depends on the Python
  class's boundary policy (`STRICT`, `KEEP`, `CONFORM`), which only Python can
  apply; a Rust-side `!` would invent bits the class may reject.
- **No `as_py_name`/`from_py_name`** — the asymmetry with plain mirrors. A flag
  *value* such as `R|W` need not correspond to any single named Python member, so
  there is no canonical name to expose.

Enum reports add names, aliases, backing kind, and value descriptions to the
`kind` field. Live values use stable scalars, normalized tuples, or sorted frozen
sets. Other values use a qualified type placeholder. External-IR `value_repr` remains
caller-controlled. See the
[enum and IR contract](EXTERNAL_IR_LOWERING_CONTRACT.md#enum-semantics) and
[option matrix](CONFIG_CLI_POLICY_MATRIX.md#indexed-policy-rows).

## Names and type lowering

Definitions and references share one collision-aware naming plan. Python
callables that collide with generated helpers receive deterministic `py_...`
names; irreconcilable type/value namespace collisions are errors, including
identifiers that Rust normalizes to the same Unicode NFC spelling. Sanitized
local definitions and import aliases resolve through their actual emitted Rust
paths, while references to configuration-disabled items fall back to dynamic
types. Dynamic dictionary content is tracked semantically, local generated types
outrank optional adapters, and the NumPy adapter matches `numpy.ndarray` exactly.
Generated scalar mappings and affected standard-library paths now use qualified names, so Python
definitions named `i64`, `Vec`, or `Some` do not capture these generated references. Python
identities and names remain unchanged. Generated bytes and hashes can change even when no collision
occurs.
Opaque live annotation objects lower to the untyped fallback instead of
injecting address-bearing `repr` text; real Python types, strings, `typing`, and
PEP 585/604 annotations keep structural lowering. Bare `typing` collection
aliases normalize to untyped containers consistently across supported CPython
versions instead of exposing a synthetic `~T` parameter.

Python `bytes` is hashable in typed external-IR containers. `dict[bytes, V]`
therefore lowers to `HashMap<Vec<u8>, V>` when `V` is typed, and `set[bytes]`
lowers to `HashSet<Vec<u8>>`, for both parameters and returns. This changes
generated signatures for those shapes. `bytearray` and containers with dynamic
content retain their native `PyDict`/`PySet` fallback.

## Report format

`Codegen::generate_with_report` and `build_with_report` expose
`GenerationReport`. CLI `--report PATH` writes pretty JSON with top-level fields
optional `operation_id`, `complete` (default `true`),
`generator`, nullable `python`, `modules`, `diagnostics`, and `outputs`. Its
PyO3 version comes from the engine manifest's defining workspace, even after
the checkout moves.

The report allows non-reserved producer extensions at the root. Nested typed
objects are closed.
Modules contain source kind, input fingerprint, optional source hash, counts,
and enum details. Diagnostics contain severity, code, optional Python path, and
message. Outputs contain kind, display path, byte count, and stable hash
(non-Unicode paths may be lossy).

Each module records its source kind, stable input fingerprint, optional source
hash, emitted item counts, and emitted enum details. Each diagnostic records
severity, stable code, optional Python path, and message. Each output records
kind, display path, byte count, and stable hash. Paths are human-readable and
may be lossy for non-Unicode OS paths.

The input hash covers the ordered
inspected tree, direct class bases, exact Python/Rust identifiers, and property
getter presence. Embedded-source hashes remain raw-source hashes. Authored-IR
hashes use deterministic parsed JSON. Composite parent hashes include ordered
child hashes, preserving child changes and sibling reordering. See the
[generation report schema](../schemas/generation_report.json).

## Artifact delivery

Build-script and CLI output use the same canonical Rust formatting, stable hash,
drift check, and atomic replacement implementation. Missing parent directories
are created. Existing Unix permissions and Windows ACLs are retained; new Unix
files use `0600`. Final symlink destinations are rejected. Through these
build-script and CLI publication paths, Windows artifact paths reject Win32
aliases, reserved device names, forbidden/control characters, leading/trailing
spaces, trailing dots, and UTF-16 NUL before any filesystem call. The IR input,
output, report, optional analysis and semantic-manifest paths must resolve to distinct
artifacts. Per-artifact
locks serialize cooperating writers using the same account on the same host and
lock-root namespace, including hard-link and same-directory aliases. They do
not coordinate across accounts, hosts, or separate Unix mount namespaces.
Path revalidation and atomic publication assume the requested artifact parent
directories are trusted and are not concurrently replaced or renamed by an
uncooperative process. If Windows reports that a partial replacement may have
moved or removed the destination, the synchronized staged replacement is preserved
and its recovery path is returned in the error. When removing a staging file fails
after a publication error, the cleanup failure is appended to the primary I/O
error, which keeps its `ErrorKind`; an already-absent staging file counts as clean.

Hashed lock files persist so concurrent callers keep referring to the same lock
inode; a replaced target's lock file is retired once that inode has no links left.
Do not remove lock files while cooperating writers may be active. Abrupt process
termination can leave staging files; the next locked publication of the same
output removes its own stale staging files and leaves other files alone. Directory-sync
receipts describe synchronization of the immediate destination parent only, not
newly created ancestor directory entries or a crash/reboot guarantee. Callers
requiring that stronger guarantee must provision durable parent directories first.

When the CLI publishes an output or report but cannot prove parent-directory
synchronization, or a later report or sidecar fails after Rust was delivered, it
keeps the receipt and returns partial-publication exit class 3. Direct
`RustArtifact`/`TextArtifact` writes and `Codegen::build` keep their compatibility
behavior. Opt-in `--write-if-changed` (`Codegen::build_if_changed`) keeps equal
output's identity, modification time, and permissions. `--check` compares every
requested artifact without replacing any. Atomicity is per file; there is no
rollback across the artifact set.

Command-line contract changes: an argument error found after parsing (for example
`--check` without an output) now exits with the usage class 2, as clap errors do.
A literal `-` is rejected for every file-path argument instead of naming a file
called `-`. `--typed-numpy` exists only in CLI builds with the `numpy` feature;
other builds reject it instead of silently generating untyped arrays. `compare`
writes human-format and argument errors to stderr. `ERROR[...]` lines escape
control and bidirectional formatting characters, and the parser report after a rejected command line cannot
forge one. INFO and WARN telemetry carries path hashes instead of raw
paths, and the completion event reports `operation_code="ok"` on success and is
emitted once per run, including early argument failures.
The library facade shares this classification: `Outcome::exit_class()` now
returns `ExitClass::Usage` for an `InvalidArguments` failure, including a session
finished before its requested delivery completed without caller failures.

Wire readers: integer fields of enum, overload, async, and comparison metadata
accept exact integral spellings such as `1.0` and `1e0` and reject fractions and
near-integers. Every JSON schema under `schemas/` has a canonical `$id`, and
`$ref`s resolve through those ids. The stub, overload, and async schemas now
carry the per-array count and length limits their readers enforce;
aggregate limits such as the 4,096-signature total remain reader-only. External IR must use
object-shaped structs and the documented enum encodings. Ordinary selected
generation no longer builds a semantic manifest it does not return.

## Warning policy and known fallbacks

Warnings do not fail generation by default. Every warning appears in
`diagnostics` except legacy external-IR unknown-field warnings, whose detail the
CLI caps: it keeps the first 256 `ir_bare_unknown_field` paths in encounter
order and, when more occur, adds one `ir_bare_unknown_field_summary` info
diagnostic recording the exact total (`count=N;retained=256;truncated=true`).
Both warning policies count that total. `--deny-warnings` fails when at least one
warning exists and appends a `warning_policy` error; legacy external IR with an
unknown field is rejected before generation, reporting the first path.
`--warning-budget N` fails only when the warning count is
greater than `N` and appends `warning_budget_exceeded`. When either policy fails,
the report is still written when possible, generated code is not delivered, and
`outputs` stays empty.

Warnings identify deliberate degradation: invalid names that were renamed or
skipped, dynamic or ambiguous annotations lowered to `PyAny`, incomplete
signatures, unsupported live enum semantics, and best-effort dependency imports.
External IR is stricter: malformed ownership, duplicate or colliding symbols,
malformed parameter signatures or preludes, unsupported enum semantics (unless
the enum opts in via `plain_mirror` or lenient external IR is enabled), and
invalid ancestry are errors rather than inferred behavior. External-IR JSON
rejects a repeated object key at any schema depth, in current and legacy
documents, and reports the first duplicate's JSON Pointer as `ir_parse_failed`;
namespace-owned envelope extension payloads stay opaque to schema decoding. A required
positional parameter following a defaulted one is accepted by external-IR
validation. Ordinary generated calls still take all declared arguments explicitly.
When call builders are enabled, `has_default` determines required entry arguments
and optional setters; builder call assembly enforces its documented positional
rules. Default metadata never serializes or evaluates a Python default object.

## Live-source boundaries

Live module paths may be registered only once per `Codegen`; duplicate embedded
sources are rejected before the second source executes. Invalid C-string inputs,
imports, and introspection failures return errors instead of panicking.
Submodules and members have deterministic ordering. Requested import aliases keep
their resolved `__name__`, while embedded sources must retain their registered
identity. Python stdout/stderr redirection is process-global: calls coordinate
access, same-thread nesting is reentrant, and cross-thread contention returns a
bounded error instead of racing or deadlocking.

Dependency discovery applies access policy to the resolved module object's dotted
`__name__`, not a class's caller-controlled `__module__`. A public-looking class
alias that resolves to a module with a private path segment is skipped by default
and is emitted only when `include_private` is enabled.

Live generation supports one main CPython interpreter per process; finalization,
reinitialization, and subinterpreters are unsupported (see the README), and a live
operation in an interpreter other than the first one used now fails with an error.

Embedded source (`module_from_str` and the generated
`pyo3_embed_python_source_code`) runs in a fresh module. An existing `sys.modules`
entry is reused only when it is a module whose `__pyo3_bindgen_embedded__` marker
matches the source hash; any other entry is an error and stays untouched. If the
source raises, the module the engine inserted is removed; an entry the source itself
put under that name stays. Previously the source ran in, or deleted,
whatever module already held the name. Suppressed Python output is now a real
`os.devnull` text stream, so `sys.stdout.reconfigure`, `.buffer`, `.fileno()`, and
`faulthandler` work during generation. Sentinel restoration keeps names other code
adds to `builtins` and, at the end of an operation, undoes only the engine's own
reassertions, so import side effects such as `gettext.install()` survive. Restoring
the known standard-library sentinel dictionaries no longer clears them, so on
free-threaded CPython other threads no longer see every builtin vanish during an
operation: changed entries are rewritten in place, and unchanged keys are
reinserted, one at a time, only to repair insertion order a callback disturbed. A
dictionary holding a key that is not an exact `str` is still cleared and refilled.

On Unix CPython, `import_python!` caches one best-effort `RTLD_GLOBAL` preload of
the interpreter library. The path comes from `sysconfig` and covers ordinary
shared-library installs, absolute install names, and macOS framework layouts.
Static-only Python builds and incomplete metadata produce an explicit compiler
warning; the requested module introspection still supplies the final success or
located compile error. Cargo now reruns an `import_python!` expansion when an
imported `.py` file of the requested package, `PYTHONPATH`, or `PYTHONHOME`
changes, and with `PYO3_BUILD_EXTENSION_MODULE` set, even to an empty value, the macro
reports a call-site compile error instead of failing to load.
