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

## Type lowering

`T_owned` is the getter-return / owned type; `T_param` is the parameter / setter-input type. Both are
produced from one Python annotation string.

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
| `dict[K, V]` otherwise (non-hashable/class key, or `V` untyped) | `Bound<'py, PyDict>` | `impl IntoPyDict<'py>` |
| `tuple[...]` (≥2 non-`...`) | `(T0, T1, …)` | ditto |
| `Collection[T]` (IR-only) | lazy opaque `PyCollection<T>` view | `&PyCollection<T>` |
| `Array[T; d1, d2, …]` (IR-only) | `[T; d1]` / nested `[[T; d2]; d1]` | ditto |
| a **mirror-enum** reference | the mirror `enum` type | the mirror `enum` type |
| a **class** reference (in the IR) | that class newtype | that class newtype |
| a reference to a type **omitted from the IR** | `Bound<'py, PyAny>` | `impl IntoPyObject<'py>` |
| `Union[...]`, `Any`, unresolved | `Bound<'py, PyAny>` | `impl IntoPyObject<'py>` |

**Omitted types degrade, never dangle:** an annotation naming a type absent from the IR lowers to
`Bound<'py, PyAny>` (not `Py<PyAny>`), so producers may prune types freely without breaking the build.

**Container elements never borrow.** Only the outermost parameter type borrows; elements use
`T_owned`. So `Optional[str]` is `Option<String>`, `list[str]` is `&[String]`, and `dict[str, int]` is
`&HashMap<String, i64>`; byte keys and set items are owned `Vec<u8>`. `bytearray` stays unhashable for
typed containers.

`PyCollection<T>` extraction only retains the Python object handle, with no protocol or element
validation. `len`, `get`, `get_by_key`, and `iter` invoke the matching Python operations when called.
`get(index)` maps only `IndexError` to `None`, and `get_by_key(key)` maps only `KeyError` to `None`;
every other Python error propagates.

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

> **Emission-scope caveat.** A base that is in the IR but outside the emission scope (e.g. in a sibling
> submodule with `traverse_submodules` off) is not an error: its supertrait and upcast are dropped with
> a `base_class_out_of_scope` warning. Keep named bases inside the emitted set (the default
> `traverse_submodules = true` does) to retain inherited surface.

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
