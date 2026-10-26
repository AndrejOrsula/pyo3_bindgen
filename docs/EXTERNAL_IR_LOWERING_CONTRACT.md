# External-IR (`--ir`) lowering contract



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

The public `SchemaIr` DTO alone ignores unknown serde fields; the CLI envelope and the checked schema
reject them, and bare CLI input accepts them with path-qualified warnings.

Both CLI shapes check the document's structure before decoding: modules, classes, functions,
methods, properties, imports, enums, and submodules must be JSON objects and their lists JSON
arrays, as the schema requires. A function `kind` is the string `Function` or `Closure` or the
object form `{"Method": ...}`, and an enum `kind` is a string. A struct spelled as an array, an
externally tagged object where a string is required, or `[[]]` fails as `ir_invalid_envelope`
instead of decoding through serde's sequence forms.

The CLI rejects a repeated object key at any depth of a bare root or the envelope's `schema` as an
`ir_parse_failed` input-parse failure whose message names the key's JSON Pointer; decoding would
otherwise keep only the last value. Nesting beyond the JSON parser's 128-level limit is an
`ir_parse_failed` failure before any key check. Repeated envelope `schema` keys
remain `ir_invalid_envelope`. Extension payloads belong to their namespaces: a repeated `extensions` key, or a
repeated key inside `pyo3_bindgen.capture`, marks that metadata invalid, and other extension payloads
are not inspected.

The CLI accepts at most 64 MiB (`--max-ir-bytes <BYTES>` overrides) and rejects an oversized input
before UTF-8/JSON decoding by reading one byte past the limit. One accepted-byte snapshot is parsed and
stays authoritative even if the path is rewritten later. Reports keep two identities:

- `external_ir_input` diagnostic path and module `source_hash`: SHA-256 of the raw snapshot,
  `sha256:<64 lowercase hex>`;
- module `input_hash` and generated provenance constants: deterministic FNV-1a fingerprint of the
  normalized per-module IR.

`module_from_ir`/`modules_from_ir` accumulate raw schemas; source-mode and transport failures are
registration-time errors. Schema-semantic validation and lowering run once, when `generate`,
`generate_with_report`, or `build` consumes the complete graph, so those errors are terminal. Batch and
incremental registration of the same ordered modules produce identical bytes. Graph limits:
[`RESOURCE_BUDGETS.md`](RESOURCE_BUDGETS.md).

The built-in external-IR path never initializes, attaches to, imports from, or executes Python and
does not populate Python runtime metadata; PyO3/libpython may still be a build or link requirement. A
custom `BindingSource` adapter's acquisition is outside this guarantee until it returns its schema.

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

`GenerationReport` completeness describes actual IR generation; its diagnostics expose the producer
assessment separately, including on generation failure and in analysis. Interpretation never changes
lowering, identities, or generation options. Transport identity covers the whole envelope, including
extensions. Warning policy can reject replay warnings.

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

The process `capture` command accepts independent `--typed-numpy`,
`--literal-unions`, `--overloads`, `--async-adapters`, `--flag-enum-values`,
`--open-enum-values`, `--enum-alias-identity`, and `--nested-classes` acquisition
flags. They enable the same
bounded retained facts before imports; capture still emits portable source
metadata, not Rust bindings. Replay selects its generation options separately.
Typed NumPy normalization requires the generator's `numpy` Cargo feature in
capture too. Without it, unsupported NumPy annotations retain the existing
dynamic fallback and explicit representation loss.
With all flags omitted, capture retains its existing default bytes and policy.
For callables on interpreters without `typing.get_overloads`, capture retains
the existing `overloads_unavailable` completeness loss. Opted-in groups supplied
by `typing_extensions` remain usable in explicit partial captures; they do not
establish that all overload facts were available.

### Engine metadata registration

`ExternalIrMetadata` parses bounded extensions beside unchanged `SchemaIr`.
`from_extensions_json` takes the extensions object; `from_envelope_json` extracts it from an
accepted envelope and detects duplicate containers. The CLI validates and snapshots the full input;
metadata parsing applies a separate byte cap to extensions. Bare roots give extensions no
meaning. Unknown extensions are ignored, and
absent/recognized/invalid/mismatched states remain distinct. Metadata retains no Python
handles and cannot enable options.

`Codegen::with_external_ir_metadata(metadata) -> PyBindgenResult<Self>` attaches
these facts before external source registration. A late or repeated attachment is
an error; mixing attached external metadata with live acquisition is an error.
Terminal normalization checks their association with the complete
registered schema, so ordered batch and incremental registration agree. Direct
callers need no fabricated transport identity; `ExternalIrSourceContext` remains
the separate receipt for acquired bytes. Disabled mappings leave malformed family
metadata as a diagnostic; requesting an invalid or mismatched family is a terminal
error. Canonical facts for enabled mappings participate in operation identity;
disabled facts do not alter default generated bytes or the generation-policy seed.
Direct stub input and opted-in live acquisition feed the same private facts used
by external replay. Recognized, unconsumed overload groups report generation loss.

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

`T_owned` is the getter-return / owned type; `T_param` is the parameter / setter-input type. Both are
produced from one Python annotation string.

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

`Annotated[T, ...]` is transparent for type lowering and uses the mapping for `T`; its metadata
does not become a nested container type. This applies to live annotations and parsed annotation
strings. Postponed names bound in the module namespace are resolved from those bindings without
evaluating annotation text. Standard-library names retain their qualified identity unless the
annotation parser recognizes the exact spelling as a supported alias.

**Omitted types degrade, never dangle:** an annotation naming a type absent from the IR lowers to
`Bound<'py, PyAny>` (not `Py<PyAny>`), so producers may prune types freely without breaking the build.

**Container elements never borrow.** Only the outermost parameter type borrows; elements use
`T_owned`. So `Optional[str]` is `Option<String>`, `list[str]` is `&[String]`, and `dict[str, int]` is
`&HashMap<String, i64>`; byte keys and set items are owned `Vec<u8>`. Direct class and mirror-enum
parameters borrow their generated type (`&Class` or `&Enum`); returned values remain owned.
`bytearray` stays unhashable for typed containers.

A dict handle parameter (`Bound<'py, PyDict>` when owned) takes
`impl ::pyo3::IntoPyObject<'py, Target = ::pyo3::types::PyDict>` and is passed to Python without a
copy: a `Bound<PyDict>` or `&Bound<PyDict>` argument reaches the callee as the same object, so its
mutations remain visible to the caller. `HashMap` and `BTreeMap` arguments convert to a new
dictionary; sequences of pairs are not accepted. Ordinary dict property setters use the same
input. An optional dict handle stays `Option<Bound<'py, PyDict>>`: `None` reaches Python as
`None`, and `Some` passes the caller's dictionary through. Typed dicts keep `&HashMap<K, V>` (or
`Option<HashMap<K, V>>`). The synthetic `**kwargs` parameter keeps
`Option<Bound<'py, PyDict>>` and copies it into a fresh keyword dictionary, empty for `None`.

Any tuple annotation containing a PEP 646 unpacked element uses the opaque tuple handle mapping,
even when its unpacked tail is nested inside an otherwise fixed tuple. This preserves runtime tuple
identity and avoids an incorrect fixed Rust tuple extraction.

Fixed tuples above PyO3 0.30.1's supported native conversion arity retain their
Python tuple identity through the existing tuple-handle mapping. Their elements
are opaque, just as for the existing empty, singleton, and variadic mappings;
the fallback does not validate the annotated length or element types. Nested
containers use that same owned handle mapping. Native tuples at arities 2–12
retain PyO3's checked length and element conversions.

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
| instance method | `fn <name>(&self, py, …) -> PyResult<Ret>` (dedup: a `*Methods` trait default method) |
| constructor (`__init__`) | inherent `pub fn new(…)` on the newtype |
| static / class method | inherent `pub fn` on the newtype |
| class with in-IR bases | `#[repr(transparent)]` newtype + `<Base>Methods` supertraits + zero-cost upcasts |
| wrapper boilerplate | inherent `from_py_any` and `into_py_any`; `bind`/`as_any` are `PyObjectBase` default methods and `clone_ref` is a `PyTypeMarker` default method (both traits `pub` at the generated root, implemented by every generated Python class newtype, not auxiliary wrappers such as `PyCollection`); bring them into scope to call them |
| **base class not in the IR** | **hard error**, the one non-degradable rule (include the base, or drop the `base_classes` entry) |

For static-stub input, the stub lowerer classifies `__new__` as static even when the source omits
`@staticmethod`; its explicit `cls` remains part of the callable signature. It classifies
`__init_subclass__` and `__class_getitem__` as class methods and removes their bound `cls`. An
explicit decorator controls their classification and receiver handling. Authored external IR
uses its supplied method kind, while live capture follows runtime descriptor binding. `__init__`
remains the constructor entry point. See the Python
[data model for `__new__`](https://docs.python.org/3.10/reference/datamodel.html#object.__new__),
[`__init_subclass__`](https://docs.python.org/3.10/reference/datamodel.html#object.__init_subclass__),
and [`__class_getitem__`](https://docs.python.org/3.10/reference/datamodel.html#object.__class_getitem__).

Static-stub production also supplies inherited constructors and static/class
methods at each child owner according to Python C3 lookup. A nearer declaration
blocks the same inherited name regardless of callable kind. Their annotations
retain the declaring module's resolution, while class methods bind the accessed
child. Ordinary instance methods stay on ancestor traits. This is producer
finalization; authored external IR still determines its own supplied members.

Ordinary annotated stub fields are mutable properties. Explicit `Final` and
`ClassVar` declarations expose a getter-only view of their underlying type,
using instance attribute lookup. This does not enforce Python runtime
immutability or add class-level setters. The
[producer contract](PRODUCER_SUPPORT.md#static-stubs) defines supported qualifiers
and incomplete-input handling.

The shared `PyObjectBase` checked `try_downcast` and `downcast` methods remain generic and
therefore require a sized receiver (`Self: Sized`). Generated method-trait members whose
signatures contain an argument-position `impl Trait` also require a sized receiver and cannot be
dispatched through `dyn`. Their `Self: Sized` bounds keep the containing trait dyn-compatible.
Other methods, including those with typed arguments and lifetime-only generics, remain callable
through a `dyn` method-trait object. Rust 1.85 does not support trait
upcasting, so callers cannot rely on coercing one generated `dyn` subtrait to another. Existing
`?Sized` generic callers of the sized methods must use sized receivers. These bounds are an API
change; this contract makes no blanket source-compatibility claim. A `?Sized` generic caller can
retain checked conversion by converting the bound Python object through the concrete target
wrapper, whose `from_py_any` checks `isinstance`:

```rust
fn checked<T: PyObjectBase + ?Sized>(
    value: &T,
    py: Python<'_>,
) -> PyResult<TargetWrapper> {
    TargetWrapper::from_py_any(value.bind(py).clone())
}
```

The equivalent `::pyo3::types::PyAnyMethods::extract::<TargetWrapper>(value.as_any(py))` uses the
generated `FromPyObject` implementation, which delegates to the same checked conversion and also
accepts a `?Sized` source.

> **Emission-scope caveat.** A base that is in the IR but outside the emission scope (e.g. in a sibling
> submodule with `traverse_submodules` off) is not an error: its supertrait and upcast are dropped with
> a `base_class_out_of_scope` warning. Keep named bases inside the emitted set (the default
> `traverse_submodules = true` does) to retain inherited surface.

Live generation with inheritance deduplication enabled preserves the same
ancestor-trait relationship for emitted classes, even for small hierarchies. A
`Circle` wrapper implements `ShapeMethods` when its emitted Python base is `Shape`.
Importing only `ShapeMethods` permits calls through that base interface, and
`T: ShapeMethods` accepts `Circle`. Default inherent forwarders also allow concrete
calls without trait imports. Python performs the runtime attribute lookup, so
subclass overrides remain active. A base trait does not acquire subclass-only
methods; generic calls with colliding trait names require explicit trait
qualification. Disabling live inheritance deduplication explicitly retains the
legacy flat interface, which requires the concrete class's method trait.
Symbol selection can retain an ancestor only as a structural dependency and omit
its shadowed declarations. In that case its method trait exposes the retained
members, not the ancestor's entire unselected interface.

For live annotations, signature source and dispatch target are separate. Inherited
callables resolve strings in their declaring signature scope while calls still
bind to the accessed wrapper. Property getter and setter annotations may use
different scopes. This applies to both full and selected generation and does not
evaluate annotation strings.

### Generated attributes and lifetimes

Each generated top-level module allows the lints that preserved Python spellings, absent
Python docstrings, docstring text, and generated paths would otherwise raise in a consumer, so
crates that warn on or deny those lints can include generated bindings unchanged. Each
generation-global support item emitted beside those modules, such as the deduplicated
model's `PyObjectBase`, `PyTypeMarker`, and `PyCollection`, carries the same allowance.
`#[automatically_derived]` marks only trait implementations. A generated callable names
`'py` only when a parameter type or its return type borrows from the interpreter token;
otherwise it takes `py: Python<'_>`. Both forms declare the same late-bound lifetime.

When documentation is enabled, a docstring's summary paragraph, its lines up to the first
blank line, becomes Rust documentation text: each line is trimmed, and runs of whitespace,
backticks, and tildes collapse, so it cannot open a code block. Any body after that blank
line is emitted verbatim in a `text` code fence, after removing the indentation its non-blank
lines share (a tab advances to the next multiple of eight columns, as in Python's
`inspect.cleandoc`) and trailing whitespace. The fence is one backtick longer than the
longest backtick run in the body and at least three long, so the body cannot close it.
Python examples, argument lists, and tables keep their layout, and rustdoc compiles none of
them as doctests. A docstring without such a body renders as summary text only.

## Enum semantics

`Config::generate_enums = false` omits every `EnumIr`, including any `enum_ir_class_fallback`
wrapper; authored `ClassIr` entries follow `generate_classes`. Live introspection follows the same
rule. Disabled enums cannot fail on unsupported flag/open semantics, but their identities, ownership,
and duplicate-definition rules are still validated.

| IR shape | Default (strict) | `--lenient-ir` |
|---|---|---|
| ordinary enum | mirror `enum` | mirror `enum` |
| `IntEnum` with full, unique values fitting one `i64`/`u64` repr | explicit discriminants + derived `Ord` | same |
| `is_flag` or `is_open` enum, no `plain_mirror` | **hard error** (honest refusal) | plain mirror `enum`; its `set[...]` properties lower to `HashSet<MirrorEnum>` |
| `is_flag` or `is_open` enum with `plain_mirror: true` | plain mirror `enum` (identical to the lenient lowering); its `set[...]` properties lower to `HashSet<MirrorEnum>` | same |
| enum with unrepresentable/colliding member idents, a dangling alias target, or no members | **hard error** (honest refusal) | still a **hard error** — this is `--enum-class-fallback`'s job, not `--lenient-ir`'s (see below) |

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

`generate(sameIR)` is byte-stable across runs; name sets are sorted before emission, so no
`HashMap`/`HashSet` order leaks. Guarded by `external_ir_contract_shapes_lower_as_documented` and
`ir_input_hash_is_stable_across_regenerations`, this keeps downstream drift checks stable.

## Flags (the consumer interface)

Flag semantics and defaults: CFG-007, CFG-008, CFG-017, CFG-018, and CLI-013 to CLI-016 in the
[policy matrix](CONFIG_CLI_POLICY_MATRIX.md#indexed-policy-rows).

These flags, plus the **`SchemaIr` JSON field names and semantics**, are a public interface: they are
not renamed, removed, or repurposed without a major version bump and a release-notes entry.

## Raw-fallback escape hatch (IR path)

`Config::enum_raw_fallback_paths` applies only to live introspection, not `--ir`. In IR, keep a lossy
type opaque by omitting it (references degrade to `Bound<'py, PyAny>`) or modeling it as a class.

## Consumer revalidation

- **Byte-identical refactor** of `--ir` output → a consumer's drift check alone re-validates (cheap).
- **Emission-changing** release (any row above changes, or output bytes move) → a consumer must re-run
  its behavioral suite, since method/enum *bodies* — not just types — may have changed.

Each release states which it is. The flags and the `SchemaIr` schema follow semver: a breaking change to
either is a major bump, recorded in the corresponding release notes.
