# pyo3_bindgen 0.6 Release Notes

Version 0.6 restores the generator around PyO3 0.29, makes generated artifacts
and reports reproducible, and adds an external-IR input path that executes no
Python. It also adds environment diagnosis, type explanations and precision
policy, optional call builders, trusted capture/replay, and symbol selection.
Generated code checked in from an older release must be regenerated. The external-IR
path retains the generator's ordinary PyO3 build/link requirements.

## Compatibility

- Generated bindings target the PyO3 `0.29` API and the workspace pins
  `pyo3 = 0.29.2`.
- All workspace crates use Rust edition 2024. The Rust MSRV is 1.85 (raised from
  1.83); CI also checks stable and beta.
- The live-introspection surface targets CPython 3.8 through 3.14; Linux CI
  configures 3.8, 3.10, 3.14, and free-threaded 3.14. Windows and macOS are checked by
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

`PyBindgenError` gains the `ResourceLimitExceeded` and `ResourceMeasurementUnavailable`
variants; exhaustive matches must add both arms.

The output now follows PyO3 0.29's `Bound`, `Borrowed`, `FromPyObject`, and
`IntoPyObject` APIs. Regeneration can therefore change imports, conversion impls,
method signatures, helper names, enum types, and formatted bytes. Treat a
regenerated diff as an API migration and compile downstream crates before
accepting it. In particular, `bind`, `as_any`, and `clone_ref` moved off each
deduplicated wrapper's inherent `impl` onto the shared `PyObjectBase` /
`PyTypeMarker` traits, so call sites must bring those traits into scope.
`from_py_any` and `into_py_any` stay inherent under every model (see "Wrapper
semantics").

## Wrapper semantics

Each generated Python class is an owning newtype around `Py<PyAny>`.
`from_py_any` and `FromPyObject` verify the concrete Python class at runtime and
return `PyTypeError` on mismatch. `bind`/`as_any` borrow the object under a
`Python<'py>` token, `clone_ref` performs an explicit Python reference-counted
clone, and `into_py_any` transfers ownership. Owned and borrowed wrappers
implement PyO3 0.29 `IntoPyObject`; generated constructors, methods, and property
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
symmetric difference. Two omissions are deliberate:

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
Opaque live annotation objects lower to the untyped fallback instead of
injecting address-bearing `repr` text; real Python types, strings, `typing`, and
PEP 585/604 annotations keep structural lowering. Bare `typing` collection
aliases normalize to untyped containers consistently across CPython 3.8 and
newer instead of exposing 3.8's synthetic `~T` parameter.

Python `bytes` is hashable in typed external-IR containers. `dict[bytes, V]`
therefore lowers to `HashMap<Vec<u8>, V>` when `V` is typed, and `set[bytes]`
lowers to `HashSet<Vec<u8>>`, for both parameters and returns. This changes
generated signatures for those shapes. `bytearray` and containers with dynamic
content retain their native `PyDict`/`PySet` fallback.

## Report format

`Codegen::generate_with_report` and `Codegen::build_with_report` expose
`GenerationReport`. The CLI writes the same structure as pretty JSON when
`--report PATH` is present. Its schema-version-1 top level contains `generator`,
optional `python`, `modules`, `diagnostics`, and `outputs`.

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
and its recovery path is returned in the error.

Hashed lock files persist so concurrent callers keep referring to the same lock
inode. Do not remove lock files while cooperating writers may be active. Abrupt
process termination can leave `.pyo3-bindgen.*.tmp` staging files; no automatic
recovery sweep deletes potentially active or recoverable data. Directory-sync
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

## Warning policy and known fallbacks

Warnings are always present in `diagnostics` and do not fail generation by
default. `--deny-warnings` fails when at least one warning exists and appends a
`warning_policy` error. `--warning-budget N` fails only when the warning count is
greater than `N` and appends `warning_budget_exceeded`. When either policy fails,
the report is still written when possible, generated code is not delivered, and
`outputs` stays empty.

Warnings identify deliberate degradation: invalid names that were renamed or
skipped, dynamic or ambiguous annotations lowered to `PyAny`, incomplete
signatures, unsupported live enum semantics, and best-effort dependency imports.
External IR is stricter: malformed ownership, duplicate or colliding symbols,
malformed parameter signatures or preludes, unsupported enum semantics (unless
the enum opts in via `plain_mirror` or lenient external IR is enabled), and
invalid ancestry are errors rather than inferred behavior. A required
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
reinitialization, and subinterpreters are unsupported (see the README).

On Unix CPython, `import_python!` caches one best-effort `RTLD_GLOBAL` preload of
the interpreter library. The path comes from `sysconfig` and covers ordinary
shared-library installs, absolute install names, and macOS framework layouts.
Static-only Python builds and incomplete metadata produce an explicit compiler
warning; the requested module introspection still supplies the final success or
located compile error.
