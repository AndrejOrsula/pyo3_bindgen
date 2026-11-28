# External-IR (`--ir`) lowering contract

[`schemas/schema_ir.json`](../schemas/schema_ir.json) defines the `SchemaIr` accepted by
`--ir`. See [consumer revalidation](#consumer-revalidation) for consumer revalidation guidance.

## Wire document, limits, and identity

`--ir` accepts a bare `{"modules": []}` root and the envelope. New producers should emit:

```json
{
  "schema": {"modules": []},
  "extensions": {}
}
```

The presence of a root `schema` key selects the envelope. Put unknown
envelope fields under `extensions`. Unknown DTO fields are ignored,
but unknown envelope fields are rejected. A bare root reports up to
256 paths as `ir_bare_unknown_field` and the exact count as `ir_bare_unknown_field_summary`.
`--warning-budget` checks that count. `--deny-warnings` rejects the first unknown field before
normalization.

Before decoding, modules, classes, functions, methods, properties, imports, enums, and submodules
must be objects; their lists must be arrays. Function `kind` accepts `Function`, `Closure`, or
`{"Method": ...}`; enum `kind` must be a string. A sequence in place of a struct or an object in
place of a required string (including `[[]]`) fails as `ir_invalid_envelope`.

Repeated keys in a bare root or envelope `schema` fail as `ir_parse_failed` with the key's JSON
Pointer. Nesting beyond 128 levels fails with the same code.
Repeated envelope `schema` keys fail as `ir_invalid_envelope`. A repeated
`extensions` key or duplicate inside `pyo3_bindgen.capture` invalidates that metadata; other
extension payloads are not inspected.

The CLI reads one immutable input snapshot (64 MiB default; configure with `--max-ir-bytes <BYTES>`)
and checks overflow before UTF-8/JSON decoding. Extensions have a separate byte cap. Reports keep
two identities:

- `external_ir_input` diagnostic path and module `source_hash`: SHA-256 of the raw snapshot,
  `sha256:<64 lowercase hex>`;
- module `input_hash` and generated provenance constants: deterministic FNV-1a fingerprint of
  normalized per-module IR.

`module_from_ir` and `modules_from_ir` accumulate raw schemas. Registration reports source-mode and
transport errors; `generate`, `generate_with_report`, and `build` validate and lower the full graph.
Batch and incremental registration emit identical bytes. See [graph limits](RESOURCE_BUDGETS.md).

Built-in external IR never initializes, attaches to, imports from, or executes Python, and records
no runtime metadata. Builds may still require PyO3/libpython. Custom `BindingSource` adapters own
their acquisition behavior.

## Capture manifest

Live capture adds `pyo3_bindgen.capture` to the envelope document without changing `SchemaIr`;
see `schemas/capture.json`. JSON Schema cannot express these rules:

- Unsigned counters have `minimum` but no `maximum` because double-based validators cannot
  represent 2^64 - 1 exactly. Replay parses `u64` and rejects larger values, so schema validation
  alone may pass a document replay rejects.
- Manifest options record producer choices, never replay policy. Only explicitly selected packages
  appear.
- `Config::generate_docs` controls captured docstrings (`capture --no-docstrings` omits them).
  Replay separately controls whether retained docs appear in Rust. Omitted docs cannot be recovered.
- `pyo3_bindgen.schema_ir.serde_json` identifies compact `SchemaIr` serialization in existing
  field/vector order, without a newline, using SHA-256 and byte length. The envelope ends in one
  newline; capture returns a separate, unembedded SHA-256.
- Observations are sorted and grouped. Losses are sorted and deduplicated. Messages, exception text,
  and implicit host/source paths are excluded. Explicit provenance is caller-selected data.
- Strict capture returns no document when discovery or representation is incomplete. Explicit
  partial capture must still validate as IR. Successful generation does not prove complete
  acquisition.

### Replay interpretation

The reader classifies metadata as absent, recognized, invalid, or schema-mismatched.
It checks required fields, constraints, completeness/partial consistency, nullable fields, and
canonical `SchemaIr` length and SHA-256. Unsigned values use exact
`u64` semantics. Integral spellings `1.0`, `1e0`, and `12.30e1` are accepted. Fractions,
rounded-to-integer values, negative nonzero values, and values above `u64` fail without
floating-point conversion. Expansion may add at most 1 MiB. Reader byte limits match the producer
API because JSON Schema character limits cannot enforce UTF-8 byte limits. Recognition reports
producer assertions, not authenticated
source or environment facts.

Valid IR remains readable despite malformed or mismatched metadata, with the
applicable `capture_manifest_invalid` and `capture_schema_mismatch` warnings. Producer
completeness is then unknown. Unrelated extensions are ignored. Recognized metadata adds `capture_manifest`
and, when applicable, `capture_source_incomplete` and `capture_representation_loss`. Diagnostics use
fixed codes, bounded scalar summaries, and the checked schema digest, never arbitrary metadata text
or individual losses.

`GenerationReport` completeness describes IR generation; diagnostics separately report producer
assessment, including on failure and in analysis. Interpretation does not change lowering, identity,
or generation options. Transport identity covers the envelope and extensions. Warning policy can
reject replay warnings.

## Stub manifest

The optional static producer emits the IR envelope with `extensions["pyo3_bindgen.stub"]`.
Its schema is [`schemas/stub.json`](../schemas/stub.json). The [producer guide](PRODUCER_SUPPORT.md#static-stubs)
defines its source subset, profile, diagnostics, and strict/partial behavior. The manifest records
static facts, not runtime or capture claims.

The manifest identifies compact `SchemaIr` bytes by `pyo3_bindgen.schema_ir.serde_json`, byte
length, and SHA-256. The reader checks fields, source identities, profile,
signatures, completeness, and schema identity. Duplicate keys, malformed data,
or mismatched hashes invalidate recognition.

Replay still accepts valid IR with `stub_manifest_invalid` or `stub_schema_mismatch`
warnings and unknown producer completeness. Recognized metadata reports
`stub_manifest` and, for partial output, `stub_producer_incomplete`; producer assessment stays
separate from generation completeness. Warning policy applies. Metadata cannot enable type mappings
or alter lowering. Envelope and normalized-schema identities remain separate.

### Correlated overload metadata

The stub manifest adds `FunctionKindIr`-encoded `kind` to each overload
group. Its schema is [`schemas/stub.json`](../schemas/stub.json). Signatures must agree on callable kind and follow IR receiver conventions, including
bound class methods. A complete group counts as represented metadata although `SchemaIr` omits the
callable; `into_schema()` discards extensions. Other unsupported declarations still make production
incomplete.

Enable overload lowering to use these groups; otherwise generation reports a loss. The groups remain
beside unchanged IR, are checked against their owners, and affect operation identity when enabled.

External IR may also carry overload groups in `extensions["pyo3_bindgen.overloads"]`, with the same schema
identity and group shape ([`schemas/overloads.json`](../schemas/overloads.json)). A matching
ordinary callable may coexist; other collisions, contradictory kinds, or disagreement with
co-located stub groups invalidate metadata. This extension makes no source/runtime authenticity
claim.

Capture opts in independently with `--typed-numpy`, `--literal-unions`, `--overloads`,
`--async-adapters`, `--flag-enum-values`, `--open-enum-values`, `--enum-alias-identity`, and
`--nested-classes`. It retains portable facts, not bindings; replay selects generation options
separately. Typed NumPy normalization also requires the `numpy` Cargo feature during capture;
otherwise dynamic fallback and representation loss apply. Omitting flags preserves default bytes
and policy. Without `typing.get_overloads`, capture reports `overloads_unavailable`;
`typing_extensions` groups may be used in partial capture but do not prove complete discovery.

### Engine metadata registration

`ExternalIrMetadata` parses bounded extensions beside unchanged `SchemaIr`.
`from_extensions_json` takes the extensions object; `from_envelope_json` extracts it from an
accepted envelope and detects duplicate containers. The CLI validates and snapshots the full input;
metadata parsing applies a separate byte cap to extensions. Bare roots give extensions no
meaning. Unknown extensions are ignored, and
absent/recognized/invalid/mismatched states remain distinct. Metadata retains no Python
handles and cannot enable options.

Attach `Codegen::with_external_ir_metadata(metadata) -> PyBindgenResult<Self>` before registering an
external source. Late or repeated attachment and mixing with live acquisition fail. The complete
schema is checked regardless of registration batching. Direct callers need no transport identity;
`ExternalIrSourceContext` records acquired bytes. Disabled mappings diagnose malformed metadata, but
requesting an invalid or mismatched family fails. Enabled canonical facts affect operation identity;
disabled metadata leaves default bytes and policy seed unchanged. Stub, opted-in live, and replay
inputs share this path.

### Awaited-return metadata

`extensions["pyo3_bindgen.async"]` binds to compact-schema identity and contains sorted `callables`
records: `path`, `role` (`callable` or `getter`), `kind: "coroutine"`, and nullable `awaited_return`
(null means undeclared); see `schemas/async.json`. When adapters are requested, reject duplicate
sites, dangling owners, contradictory roles, and mismatched identity. Async
generators have no record. Live acquisition requires pre-registration opt-in; capture can retain the
same facts. Metadata neither executes code nor enables a type family.

With adapters, a coroutine's immediate result is a raw Python handle; only the task result uses
`awaited_return`. IR and its identity are unchanged. Capture records the immediate handle in IR and
awaited type in the extension. Records address emitted callables: omitted trait-backed child members
use the proven declaring member, while copied static/class methods retain each bound site. Same-site
observations coalesce; conflicts omit the record and count as representation loss, so strict capture
fails. Async status is not inherited without a child's own record. Inherited class methods bind the
accessed child; awaited annotations resolve in their declaring module.

### Enum-value metadata

`extensions["pyo3_bindgen.enum_values"]` binds to schema identity and a sorted `enums` array
([`schemas/enum_values.json`](../schemas/enum_values.json)). Each entry has `path`, `family`
(`flag_bits`, `open_integer`, `open_string`), `storage` (`u64`, `i64`, `string`), and ordered
`members` (`name`, exact decimal-string integer or string `value`, nullable `alias_of`). Aliases
target an earlier canonical member with the same value; named combinations are independent. Flags
also carry `class_kind` (`Flag` or `IntFlag`) and `boundary` (`legacy`, `strict`, `conform`, `eject`,
`keep`); open entries omit those fields.

Validate owner, member order/aliases, storage domain, and association with unchanged `EnumIr`. Flag
values are `u64`; invalid values never truncate. Open strings require string-backed IR; open integers
remain class-backed. Contradictory metadata is invalid. Live acquisition retains opted-in flag and
open-integer primitive facts without executing constructors. Open-string mapping requires external
string-backed IR; Python string enums, including `StrEnum`, stay class-backed. Rich validation needs
both supported metadata and the matching enabled family; otherwise existing refusal/fallback rules
remain. Closed and rich flag wrappers support `|`, `&`, `^` and `|=`, `&=`, `^=` with Python boundary
checks; complement and open-value flag operators are unsupported. Capture keeps `flag_enum` loss for
unrepresented flags. Missing portable open values add a definition-level `missing_observation` loss
and family status without changing source completeness or capture reason codes.

### Nested-class metadata

`extensions["pyo3_bindgen.nested_classes"]` binds to schema identity and sorted `owners` records
(`class_path`, `owner_class_path`; see `schemas/nested_classes.json`). Each nested class has one
record; module classes have none. Both must occur once in one module, match the immediate Python
parent, and form a complete owner chain. Duplicate, dangling, contradictory, or mismatched records
cannot enable lowering. Programmatic IR may derive ownership from its in-module registry when opted
in. Aliases remain `ImportIr` paths to canonical classes; no synthetic modules are added.

## Type lowering

`T_owned` is the getter/owned type; `T_param` is the parameter/setter-input type.

These are default mappings; independent opt-ins are in the
[type-family policy](CONFIG_CLI_POLICY_MATRIX.md#optional-type-families). Explicit `None` uses
existing annotation fields and leaves IR unchanged. Rewriting is quote-aware in `Literal[...]`:
quoted identifiers, including escaped quotes and triple-quoted values, stay literal. Quoted forward
references outside `Literal`, such as `Optional["Color"]`, resolve locally in both source modes.

| IR annotation | `T_owned` | `T_param` |
|---|---|---|
| `int` | `i64` | `i64` |
| `float` | `f64` | `f64` |
| `str` | `String` | `&str` |
| `bool` | `bool` | `bool` |
| `bytes` | `Vec<u8>` | `&[u8]` |
| `bytearray` | `Bound<'py, PyByteArray>` | `&Bound<'py, PyByteArray>` |
| `Optional[T]` | `Option<T_owned>` | `Option<T_owned>` |
| `list[T]` | `Vec<T_owned>` | `&[T_owned]` |
| `set[T]` where `T` is hashable, including `bytes` and a **mirror enum** | `HashSet<T>` | `&HashSet<T>` |
| `set[T]` where `T` is a class / non-hashable | `Bound<'py, PySet>` | `&Bound<'py, PySet>` |
| `dict[K, V]`, `K` hashable (including `bytes`) or a **mirror enum**, & `V` typed | `HashMap<K, V>` | `&HashMap<K, V>` |
| `dict[K, V]` otherwise (non-hashable/class key, or `V` untyped) | `Bound<'py, PyDict>` | `impl ::pyo3::IntoPyObject<'py, Target = ::pyo3::types::PyDict>` |
| `tuple[...]` (2–12 fixed elements) | `(T0, T1, …)` | ditto |
| other tuples (empty, singleton, variadic, containing an unpacked PEP 646 element, or more than 12 fixed elements) | `Bound<'py, PyTuple>` | `&Bound<'py, PyTuple>` |
| `Collection[T]` (IR-only) | lazy opaque `PyCollection<T>` view | `&PyCollection<T>` |
| `Array[T; d1, d2, …]` (IR-only) | `[T; d1]` / nested `[[T; d2]; d1]` | ditto |
| a **mirror-enum** reference | the mirror `enum` type | `&` the mirror `enum` type |
| a **class** reference (in the IR) | that class newtype | `&` that class newtype |
| a reference to a type **omitted from the IR** | `Bound<'py, PyAny>` | `impl IntoPyObject<'py>` |
| `Union[...]`, `Any`, unresolved | `Bound<'py, PyAny>` | `impl IntoPyObject<'py>` |

`Annotated[T, ...]` maps as `T`; its metadata does not become a container. Postponed module-bound
names resolve without evaluating annotation text. Standard-library names stay qualified unless the
parser recognizes an exact supported alias.

**Omitted types degrade, never dangle:** absent types lower to `Bound<'py, PyAny>`, not
`Py<PyAny>`, so producers may prune declarations without breaking the build.

**Container elements never borrow.** Only the outer parameter borrows; elements use `T_owned`:
`Optional[str]` is `Option<String>`, `list[str]` is `&[String]`, `dict[str, int]` is
`&HashMap<String, i64>`. Byte keys/items use owned `Vec<u8>`. Direct class and mirror-enum parameters
borrow; returns are owned. `bytearray` is unhashable in typed containers.

A dict handle parameter passes the same `Bound<PyDict>` to Python, preserving visible mutations.
`HashMap`/`BTreeMap` convert to a new dictionary; pair sequences are rejected. Dict setters follow
the same rule. Optional handles pass `None` through or preserve the supplied dict; typed dicts use
`&HashMap<K, V>` (or `Option<HashMap<K, V>>`). Synthetic `**kwargs` copies its optional dict into a
fresh keyword dictionary, empty for `None`.

Any tuple containing an unpacked PEP 646 element uses the opaque tuple handle, even when nested in a
fixed tuple, preserving runtime identity instead of extracting an incorrect Rust tuple.

Tuples above PyO3 0.30.1's native conversion arity keep the Python tuple handle with opaque elements;
the fallback does not validate length or element types. Nested containers use the same owned handle.
Native arities 2–12 retain checked length and element conversion.

The generated scalar mappings and the affected standard-library paths use fully qualified names,
including `::core::primitive::i64`, `::std::vec::Vec<T>`, and `::core::option::Option::Some`.
Python definitions named `i64`, `Vec`, or `Some` therefore cannot capture these generated Rust
references. This changes Rust token output only; Python identities and naming remain unchanged.

`PyCollection<T>` extraction only retains the Python object handle, with no protocol or element
validation. `len`, `get`, `get_by_key`, and `iter` invoke the matching Python operations when called.
`get(index)` maps only `IndexError` to `None`, and `get_by_key(key)` maps only `KeyError` to `None`;
every other Python error propagates.

`get_item(py, key)` is additive and invokes Python's `obj[key]` operation for any key that
implements PyO3 `IntoPyObject`. It returns `PyResult<T>`; lookup and extraction errors propagate,
and Python's normal indexing rules apply, including negative sequence indexes. `try_iter(py)` is
also additive: it returns `PyResult<impl Iterator<Item = PyResult<T>> + use<'py, T>>`, owns the
Python iterator, and converts items lazily. The iterator can outlive the `PyCollection` wrapper,
but remains tied to the Python attachment. Existing eager `iter`, `get`, and `get_by_key` behavior
is preserved.

## Structural lowering

| IR shape | Lowering |
|---|---|
| read-only property (`readonly: true`) | getter only, **no** `set_*` |
| mutable property | getter **and** `set_<name>` setter |
| instance method | `fn <name>(&self, py, …) -> PyResult<Ret>` (with inheritance deduplication: a `*Methods` trait default method) |
| constructor (`__init__`) | inherent `pub fn new(…)` on the newtype |
| static / class method | inherent `pub fn` on the newtype |
| class with in-IR bases | `#[repr(transparent)]` newtype + `<Base>Methods` supertraits + zero-cost upcasts |
| class wrapper methods | Call `from_py_any` and `into_py_any` directly. Import `PyObjectBase` for `bind` and `as_any`, and `PyTypeMarker` for `clone_ref`. Every generated Python class newtype implements both public root traits. Auxiliary wrappers such as `PyCollection` do not. |
| **base class not in the IR** | **hard error**, the one non-degradable rule (include the base, or drop the `base_classes` entry) |

Static-stub method classification, C3 inheritance, annotation scope, and field
qualifiers are defined in the [producer contract](PRODUCER_SUPPORT.md#static-stubs).
Authored external IR uses its supplied method kind and members; live capture follows
runtime descriptor binding. `__init__` remains the constructor entry point.

`PyObjectBase::try_downcast` and `downcast` require a sized receiver (`Self: Sized`). Generated
method-trait members with an argument-position `impl Trait` also require sized receivers; their
bounds keep the trait usable as `dyn`. Other methods, including typed arguments and lifetime-only
generics, remain callable through `dyn`. Rust 1.85 does not support trait upcasting, so one generated
`dyn` subtrait cannot coerce to another. Existing `?Sized` callers of the sized methods need a sized
receiver. This API change has no blanket source-compatibility guarantee. To keep checked conversion
in a `?Sized` generic caller, convert the bound Python object through the concrete target wrapper;
`from_py_any` checks `isinstance`:

```rust
fn checked<T: PyObjectBase + ?Sized>(
    value: &T,
    py: Python<'_>,
) -> PyResult<TargetWrapper> {
    TargetWrapper::from_py_any(value.bind(py).clone())
}
```

Alternatively, `::pyo3::types::PyAnyMethods::extract::<TargetWrapper>(value.as_any(py))` uses the
generated `FromPyObject` implementation, which performs the same checked conversion and accepts a
`?Sized` source.

> If a base lies outside the generated modules, generation warns with `base_class_out_of_scope`
> and omits that base's supertrait and upcast. This can happen with a sibling submodule when
> `traverse_submodules` is off. The nearest generated ancestors still provide their traits.

With live inheritance deduplication, emitted classes keep their ancestor traits even in small
hierarchies. For example, a `Circle` wrapper implements `ShapeMethods` when Python `Circle` derives
from `Shape`; importing that trait allows calls through the base interface, and `T: ShapeMethods`
accepts `Circle`. Inherent forwarders allow concrete calls without trait imports. Python still looks
up methods at runtime, so subclass overrides work. Base traits do not expose subclass-only methods;
generic calls with colliding trait names need explicit qualification. Disabling deduplication keeps
the legacy flat interface, which requires the concrete class's method trait. Symbol selection may
retain an ancestor for structure but omit shadowed declarations; its trait then exposes only retained
members.

For live annotations, signature source and dispatch target are separate. Inherited
callables resolve strings in their declaring signature scope while calls still
bind to the accessed wrapper. Property getter and setter annotations may use
different scopes. This applies to both full and selected generation and does not
evaluate annotation strings.

### Generated attributes and lifetimes

Generated modules and support items allow lints for preserved Python names, missing Python
docstrings, docstring text, and generated paths, so consumers can deny those lints. `#[automatically_derived]`
marks trait implementations only. A callable names `'py` when a parameter or return type borrows from
the Python token; otherwise it takes `py: Python<'_>`. Both declare the same late-bound lifetime.

With docs enabled, the first docstring paragraph becomes Rust documentation: lines are trimmed and
runs of whitespace, backticks, and tildes collapse, preventing a code block. The remaining body is
preserved in a `text` fence after shared indentation (tabs advance to the next eight-column stop, as
in `inspect.cleandoc`) and trailing whitespace are removed. The fence exceeds the body's longest
backtick run and is at least three backticks long. Examples, argument lists, and tables keep their
layout; rustdoc does not run them as doctests. A docstring without a body emits only its summary.

## Enum semantics

`Config::generate_enums = false` omits every `EnumIr`, including any `enum_ir_class_fallback`
wrapper; authored `ClassIr` entries follow `generate_classes`. Live introspection follows the same
rule. Disabled enums cannot fail on unsupported flag/open semantics, but their identities, ownership,
and duplicate-definition rules are still validated.

| IR shape | Default (strict) | `--lenient-ir` |
|---|---|---|
| ordinary enum | mirror `enum` | mirror `enum` |
| `IntEnum` with full, unique values fitting one `i64`/`u64` repr | explicit discriminants + derived `Ord` | same |
| `is_flag` or `is_open` enum, no `plain_mirror` | **hard error** | plain mirror `enum`; its `set[...]` properties lower to `HashSet<MirrorEnum>` |
| `is_flag` or `is_open` enum with `plain_mirror: true` | plain mirror `enum` (identical to the lenient lowering); its `set[...]` properties lower to `HashSet<MirrorEnum>` | same |
| enum with unrepresentable/colliding member idents, a dangling alias target, or no members | **hard error** | still a **hard error** — this is `--enum-class-fallback`'s job, not `--lenient-ir`'s (see below) |

A flag enum's mirror represents individual members; a bitwise combination outside the member set is
not representable through `HashSet<MirrorEnum>`. For the lossy combined value, see "Raw-fallback" below.

### Per-enum string-backing (`EnumIr.string_backed`)

Optional `bool`, default `false`. When effective, the mirror round-trips through the member name string
(`as_py_name`/`from_py_name`) instead of importing a Python `enum` class. Effective string-backing is
`cfg.enum_ir_string_backed || enum_ir.string_backed` (`--enum-string-backed` sets the former).

### Per-enum flag/open opt-in (`EnumIr.plain_mirror`)

Optional `bool`, default `false`. `true` on an `is_flag`/`is_open` enum lets strict validation accept
that enum with the same plain mirror `--lenient-ir` emits; other flag/open enums stay rejected.

The document-wide `--lenient-ir` and `--enum-string-backed` flags remain supported and OR with these
per-enum fields: `--lenient-ir --enum-string-backed` equals stamping `plain_mirror: true` on each
accepted flag/open enum and `string_backed: true` on each enum represented by member-name strings.

### Non-representable enum fallback (`--enum-class-fallback`)

By default, an enum that cannot become a Rust mirror (unrepresentable or colliding member/alias idents
such as `red` and `RED`, a dangling alias target, or no members) aborts generation. With
`--enum-class-fallback` (`Config::enum_ir_class_fallback`) it becomes an owning class newtype, reported
as `enum_ir_mirror_fallback`: every reference names that newtype, and `set[E]` degrades to
`Bound<'py, PySet>` (the newtype derives only `Debug`). This changes public signatures, so it is
opt-in and separate from `--lenient-ir`. It does not cover `is_flag`/`is_open` (use `--lenient-ir` or
`plain_mirror`) or an unrepresentable enum name (a class would fail identically).

## Parameter grammar

| IR shape | Lowering |
|---|---|
| required positional after a defaulted one | lowered unchanged in strict and `--lenient-ir` modes; `has_default` is emission metadata only, so order is irrelevant |
| multiple `*args` / `**kwargs`; a variadic with a default; duplicate/colliding names | **hard error** in strict and `--lenient-ir` modes |

## Determinism

`generate(sameIR)` is byte-stable across runs. Name sets are sorted before emission, so hash-map
iteration order cannot change output.

## Flags (the consumer interface)

Flag semantics and defaults: CFG-007, CFG-008, CFG-017, CFG-018, and CLI-013 to CLI-016 in the
[option reference](CONFIG_CLI_POLICY_MATRIX.md#indexed-policy-rows).

These flags, plus the **`SchemaIr` JSON field names and semantics**, are a public interface: they are
not renamed, removed, or repurposed without a major version bump and a release-notes entry.

<a id="raw-fallback-escape-hatch-ir-path"></a>

## Representing lossy live types in IR

`Config::enum_raw_fallback_paths` applies only to live introspection. For `--ir`, omit a type that
cannot be represented precisely; references lower to `Bound<'py, PyAny>`. Use `ClassIr` when callers
need a named wrapper around the Python object.

## Consumer revalidation

- **Byte-identical refactor:** consumers need only re-run their output drift check.
- **Emission change:** if any rule above or output bytes change, consumers must rerun behavioral tests;
  method and enum bodies may change as well as types.

Each release states which it is. The flags and the `SchemaIr` schema follow semver: a breaking change to
either is a major bump, recorded in the corresponding release notes.
