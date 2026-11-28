# pyo3_bindgen 0.6 Release Notes

## Before upgrading

Regenerate checked-in bindings, compile their crates, and review the
[Rust API changes](#rust-library-api), [wrapper imports](#wrapper-semantics),
and [enum changes](#enum-mirror-behavior).

Version 0.6 adds reproducible artifacts and external-IR generation without
running Python. Bindings still require PyO3 0.30 and Python linkage.

## Compatibility

- Generated code targets PyO3 `0.30`; the workspace uses `pyo3 = 0.30.1`.
  Facade and macro consumers must use the same dependency so PyO3 links Python
  once per build graph.
- Version 0.6 uses edition 2024 and requires Rust 1.85. Version 0.5.0
  required Rust 1.74. CI checks stable and beta.
- Live introspection supports CPython 3.9–3.14, not 3.8. Linux CI covers 3.9, 3.10,
  3.14, and free-threaded 3.14. Windows and macOS compile checks do not verify
  native filesystem, ACL, locking, replacement, or durability behavior.
- Python 3.14 deferred annotations use `annotationlib.Format.STRING`. Because
  annotation metadata may execute code, introspect only trusted input. Captured
  strings are not evaluated. See [Python's annotation security guidance](https://docs.python.org/3.14/library/annotationlib.html#security-implications-of-introspecting-annotations).
- Tests cover `abi3-py310`, NumPy, and complex mappings separately. PyO3
  cannot initialize embedded PyPy or GraalPy: live introspection and
  `import_python!` are unsupported there. Python-free `--ir` works on PyPy 3.11
  and compiles for GraalPy.
- The Gymnasium test checks generated bindings with `CartPole-v1`; the generator
  sets no Gymnasium-specific Python policy.

## New workflows

See the [quick start](../README.md) and [option reference](CONFIG_CLI_POLICY_MATRIX.md).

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

These changes affect callers of `pyo3_bindgen` and `pyo3_bindgen_engine`.

- `PyBindgenError` adds `ResourceLimitExceeded` and
  `ResourceMeasurementUnavailable`. When matching `PyBindgenError`, `StubFailure`,
  `ResourceKind`, `ResourcePhase`, or `DiagnosticSeverity`, include a wildcard
  arm (`_`). These enums are `#[non_exhaustive]`.
- `GeneratedArtifact`, `GenerationWork`,
  `GeneratedBindings`, `GenerationReportDocument`, `GeneratorMetadata`,
  `PythonMetadata`, `ModuleReport`, `EnumReport`, `EnumVariantReport`,
  `EnumAliasReport`, `GeneratedCounts`, `GenerationDiagnostic`,
  `OutputMetadata`, `ResourceLimitExceeded`,
  `ResourceMeasurementUnavailable`, and `EnumVariantPlan` are
  `#[non_exhaustive]` structs. Callers can read fields and use `..` in patterns.
  Only the defining crate can construct literals. Use `GenerationDiagnostic::new`.
  `GenerationReport`, `Config`, `GenerationBudget`, and external-IR types remain
  exhaustive.
- With `stubs`, create profiles with `StubTargetProfile::try_new` and handle its
  `Result`. Public functions marked `#[must_use]` warn when their results are ignored.

### Generated bindings

Regeneration uses PyO3 0.30's `Bound`, `Borrowed`, `FromPyObject`, and
`IntoPyObject`. Imports, conversions, signatures, helper names, enum types,
formatted bytes, and hashes can change.

- Deduplicated wrappers use root traits for `bind`, `as_any`, and `clone_ref`;
  see [wrapper semantics](#wrapper-semantics) for imports.
- Live generation preserves inherited method traits by default: concrete calls
  (for example, `circle.describe(py)`) use inherent forwarders; generic code can
  use `T: ShapeMethods`. Set `deduplicate_inherited_members = false` for the
  legacy flat interface. Without forwarders, deduplicated code calls declaring
  traits; colliding generic methods may require UFCS. External IR always
  deduplicates inheritance.
- Fixed tuples above arity 12 and empty, singleton, variadic, or PEP 646 unpacked
  tuples use checked Python tuple handles; arities 2–12 remain native. Handle-based
  contents and lengths are opaque in signatures.
- Untyped dict handles, dicts with unmapped key/value types, and their setters
  change from `impl IntoPyDict<'py>` to
  `impl ::pyo3::IntoPyObject<'py, Target = ::pyo3::types::PyDict>`. `Bound<PyDict>`
  preserves identity and mutations; `HashMap` and `BTreeMap` still convert, but
  pair sequences no longer meet the bound. Optional handles stay
  `Option<Bound<PyDict>>`, preserve `None`, and pass dicts through. Typed
  `HashMap` and synthetic `**kwargs` are unchanged.
- Live `Annotated[T, ...]` containers lower to `T`; imported `pathlib.Path` and bare
  `typing.List`, `Dict`, and `Tuple` resolve from the module namespace without
  evaluating strings. Literal strings in `Literal[...]` are preserved, and
  `typing.AbstractSet` stays a standard-library type despite a local `Set`.
  Qualified capture paths and some report identities change. Python 3.14 retains
  typed wrappers for renamed imported classes. Overload entry points sanitize
  non-Rust Python attribute names (for example `f_my_f_overload_0`); stub aliases
  keep dotted names such as `torch.Tensor`.
- Callables use `<'py>` only when argument or result types borrow it. Otherwise
  they take `Python<'_>`; the spellings compare equally in manifests.
  `#[automatically_derived]` marks trait implementations only. Generated module
  allowances add `missing_docs`, Clippy restrictions, and rustdoc lints.
- Argument-position `impl Trait` method traits remain dyn-compatible, but those
  methods and shared checked downcasts require sized receivers (Rust 1.85 has no
  trait upcasting). Builders impose the same bound on required opaque arguments;
  optional opaque setters stay inherent. Regenerate and compile generic and
  trait-object consumers.
- Generated docstring bodies retain layout in a `text` fence after common
  indentation and trailing whitespace are removed; previously lines were trimmed
  and whitespace collapsed. Examples, argument lists, and tables remain text.
  Generated bytes and hashes change, not signatures or items.

## Wrapper semantics

Each generated class owns a `Py<PyAny>` newtype. `from_py_any` and
`FromPyObject` validate its concrete Python class at runtime and return `PyTypeError` on
mismatch. `bind` and `as_any` borrow under `Python<'py>`, `clone_ref` clones the
Python reference, and `into_py_any` transfers ownership.
Owned and borrowed wrappers implement PyO3 0.30 `IntoPyObject`. Constructors,
methods, and properties preserve Python exceptions as `PyResult`. Live descriptor
inspection preserves instance, static, and class-method behavior, including
built-in class-method descriptors.
External IR uses the declared method kind and Python's bound class-method
signature; positional receivers are required only for instance methods,
constructors, and callable objects.

Flat wrappers keep helpers inherent. For deduplicated wrappers, import generated
root traits for `bind`, `as_any`, and `clone_ref`:

```rust
use bindings::{PyObjectBase as _, PyTypeMarker as _};
```

`from_py_any` and `into_py_any` stay inherent in both models. In generic code,
`PyTypeMarker::__into_obj` exposes the object; inherent `into_py_any` avoids the
blanket `IntoPyObjectExt` ambiguity (`E0034`).

Direct class and mirror-enum arguments borrow as `&Class`/`&Enum`. Returns are
owned. In static stubs, undecorated `__new__` is static and keeps `cls`.
`__init_subclass__` and `__class_getitem__` are class methods. They bind or
remove `cls` as appropriate. Explicit decorators win. `__init__` remains the
constructor. Live capture follows runtime binding. Authored IR follows its
declared method kind. See
[static-stub support](PRODUCER_SUPPORT.md#static-stubs) and Python's
[`__new__`](https://docs.python.org/3.10/reference/datamodel.html#object.__new__),
[`__init_subclass__`](https://docs.python.org/3.10/reference/datamodel.html#object.__init_subclass__),
and [`__class_getitem__`](https://docs.python.org/3.10/reference/datamodel.html#object.__class_getitem__).

Static stubs add inherited constructors, static methods, and class methods to
child wrappers. They resolve annotations in the declaring module and dispatch
class methods on the child. Annotated fields gain setters. `Final` and `ClassVar`
give typed, getter-only instance views but do not enforce Python immutability.
Review generated methods and corrected signatures. The [wallet example](../examples/typed_wrapper.rs)
shows fallible wrapping, application validation, and borrowed composition;
domain validation remains the application's responsibility.

External-IR `PyCollection<T>` adds fallible `get_item(py, key) -> PyResult<T>`
and lazy `try_iter(py) -> PyResult<impl Iterator<Item = PyResult<T>>>`. Eager
`iter`, `get`, and `get_by_key` remain. Its iterator owns the Python iterator,
converts lazily, stays attached to Python, and can outlive the wrapper. Class
wrappers are `#[repr(transparent)]`. Direct bases keep declaration order and
expand to nearest-first ancestry. Missing, non-class, or cyclic bases fail
before emission. See the [external-IR contract](EXTERNAL_IR_LOWERING_CONTRACT.md).

## Enum mirror behavior

Closed `Enum`, `IntEnum`, and `StrEnum` classes map to Rust enums. Canonical
members become variants, and aliases point to canonical variants. `as_py_name`
and `from_py_name` preserve Python names. PyO3 conversions validate the backing
class. For classes without an importable definition (such as Blender RNA in
external IR), opt into member-name conversion with `--enum-string-backed` or
`EnumIr::string_backed`.

Live `Flag` and `IntFlag` are mirrored as `u64` value newtypes, not Rust enums.
Closed mirrors and enabled rich wrappers provide bit-valued constants, `value`,
`contains`, `is_empty`, and `BitOr`, `BitAnd`, and `BitXor` with assignment
forms. They omit `Not` because Python's `STRICT`, `KEEP`, or `CONFORM` boundary
defines complement behavior. Arbitrary combinations may have no Python member name.

Mirrors require plain, non-negative `u64` values. Otherwise the Python-object
wrapper and `enum_flag_fallback` warning remain. Force that wrapper for
supported live enums with `Config::enum_raw_fallback_paths`. External IR rejects
flag/open semantics unless `plain_mirror: true` or lenient IR drops them. Its
flags do not use the live newtype mirror. Unrepresentable external enums fail
unless `--enum-class-fallback` opts into an owning class wrapper. Lenient IR
handles these differently.

Enum reports add names, aliases, backing kind, and value descriptions to the
`kind` field. Live values use stable scalars, normalized tuples, or sorted frozen
sets. Other values use a qualified type placeholder. External-IR `value_repr` remains
caller-controlled. See the
[enum and IR contract](EXTERNAL_IR_LOWERING_CONTRACT.md#enum-semantics) and
[option matrix](CONFIG_CLI_POLICY_MATRIX.md#indexed-policy-rows).

## Names and type lowering

Names for definitions and references are planned together. Python callables
colliding with generated helpers get deterministic `py_...` names. Irreconcilable
type/value collisions, including Unicode NFC collisions, fail. Qualified Rust
paths prevent names such as `i64`, `Vec`, and `Some` from capturing references.
Python identities stay unchanged.

Opaque live annotations fall back to untyped instead of address-bearing `repr`.
Real types, strings, `typing`, and PEP 585/604 annotations lower structurally.
Bare `typing` collection aliases lower to untyped containers. External IR maps
`set[bytes]` to `HashSet<Vec<u8>>` and typed `dict[bytes, V]` to
`HashMap<Vec<u8>, V>`. `bytearray` and dynamic-content containers retain native
Python-object fallbacks. See the
[lowering contract](EXTERNAL_IR_LOWERING_CONTRACT.md).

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

- `generate_with_report` describes unformatted `token_stream`;
  `build_with_report(PATH)` describes exact canonical file bytes.
- CLI stdout reports one `stdout` output; `--output FILE` and `--output-dir DIR`
  report exact bytes (`DIR/bindings.rs` for the latter).
- `--check` requires file output and reports only a byte match.
- Parse, generation, warning-policy, drift, and publication failures leave
  `outputs` empty.

The input hash covers the ordered
inspected tree, direct class bases, exact Python/Rust identifiers, and property
getter presence. Embedded-source hashes remain raw-source hashes. Authored-IR
hashes use deterministic parsed JSON. Composite parent hashes include ordered
child hashes, preserving child changes and sibling reordering. See the
[generation report schema](../schemas/generation_report.json).

## Artifact delivery

Build scripts and CLI share canonical formatting, stable hashes, drift checks,
and atomic replacement. Publication creates missing parents, retains existing
Unix permissions and Windows ACLs, sets new Unix files to `0600`, and rejects
final symlinks. Windows also rejects Win32 aliases, reserved names, forbidden
characters, trailing spaces/dots, and UTF-16 NUL. IR, output, report, analysis,
and semantic-manifest paths must be distinct.

Locks serialize cooperating writers on the same account, host, and namespace,
including hard-link and same-directory aliases. They do not coordinate across
accounts, hosts, or Unix mount namespaces. Keep output directories trusted and
prevent other processes from replacing them. Leave active lock files in place.
Staging-cleanup errors attach to the primary I/O error without changing its
`ErrorKind`. The next locked write removes staging left by an interrupted write.

The delivery record covers directory sync for the immediate parent only.
Create durable parent directories beforehand if files must survive a crash or
reboot. If a Windows replacement may be partial, the writer retains the synced
staged file and returns its recovery path. The CLI records this and exits with
code 3 if parent sync is unconfirmed or a later manifest, analysis, or report
write fails after Rust output delivery. Direct `RustArtifact`/`TextArtifact`
writes and `Codegen::build` keep their compatibility behavior. `--write-if-changed` and
`Codegen::build_if_changed` preserve identity, mtime, and permissions for equal
output. `--check` compares every requested artifact without replacing it.
Atomicity is per file. Output sets are not rolled back together.

Parsed argument errors use usage exit class 2. Every file path rejects literal
`-`. `--typed-numpy` exists only in CLI builds with
`numpy`. `compare` sends human-format and argument errors to stderr.
`ERROR[...]` escapes control and bidirectional formatting characters.
`Outcome::exit_class()` reports `Usage` for invalid arguments. INFO/WARN
telemetry uses path hashes. Each run emits one completion event, even on early
argument failure (`operation_code="ok"` on success). See the
[observability contract](OBSERVABILITY_CONTRACT.md).

Wire readers accept exact integral spellings such as `1.0` and `1e0` in enum,
overload, async, and comparison metadata; fractions and near-integers fail.
Schemas use canonical `$id` references. Stub, overload, and async schemas set
per-array limits; aggregate limits such as 4,096 signatures remain reader-only.
External IR requires object-shaped structs and documented enum encodings.
Selected generation skips unreturned semantic manifests.

## Warning policy and known fallbacks

Warnings appear in `diagnostics` but do not fail generation by default.
`--deny-warnings` rejects any warning. `--warning-budget N` rejects only when
warnings exceed `N`. On policy failure, the tool writes the report when possible,
withholds code.

Warnings flag renamed or skipped names, `PyAny` fallbacks for dynamic or ambiguous
annotations, incomplete signatures, unsupported live enum semantics, and
best-effort imports. Malformed or colliding external IR, invalid ancestry, and
unsupported enum semantics fail unless documented fallback is enabled. Duplicate
JSON keys fail at any depth. Legacy external-IR unknown-field detail lists at
most 256 paths, then reports the exact total. Warning policies count every field.
Default metadata never serializes or evaluates Python defaults. With call
builders, `has_default` marks required entries and optional setters. Assembly
enforces positional rules. See the [configuration matrix](CONFIG_CLI_POLICY_MATRIX.md)
and [external-IR contract](EXTERNAL_IR_LOWERING_CONTRACT.md).

## Live-source boundaries

Each `Codegen` registers a live module path once; duplicate embedded sources
fail before execution. Invalid C strings, imports, or introspection return
errors, not panics. Members sort deterministically. Aliases keep their resolved
`__name__`. Embedded sources keep their registered identity. Python
stdout/stderr redirection is process-global. Calls nest reentrantly on the same
thread. Cross-thread contention returns a bounded error.

Private-module policy checks the resolved module object's dotted `__name__`,
not caller-controlled class `__module__`. It skips public-looking aliases into
private modules unless `include_private` is enabled. Live generation supports
one main CPython interpreter per process; finalization, reinitialization, and
subinterpreters are unsupported.

Embedded source (`module_from_str` and generated `pyo3_embed_python_source_code`)
runs in a fresh module. It reuses `sys.modules` only when the entry has the
matching `__pyo3_bindgen_embedded__` source hash; otherwise it errors without
changing the entry. If source raises, only its inserted module is removed.
Suppressed output uses real `os.devnull`, supporting `reconfigure`, `.buffer`,
`.fileno()`, and `faulthandler`. Sentinel restoration preserves names other
code adds to `builtins` and undoes only engine reassertions, so effects such as
`gettext.install()` survive.

On free-threaded CPython, sentinel restoration updates changed entries in place.
It reinserts unchanged keys only if a callback changed insertion order.
Non-exact-string-key dictionaries are still cleared and refilled.

On Unix CPython, `import_python!` caches a best-effort `RTLD_GLOBAL` preload,
using `sysconfig` for shared libraries, absolute install names, and macOS
frameworks. Static-only builds or incomplete metadata emit a compiler warning.
Requested introspection determines success or compile error. Cargo reruns macro
expansion when imported `.py` files change in the requested package, `PYTHONPATH`, or
`PYTHONHOME`. If `PYO3_BUILD_EXTENSION_MODULE` is set, even empty, the macro
reports a call-site compile error instead of failing to load.
