# Producer naming and provenance support

Use these helpers for naming, hashing, and reports. Consumers set downstream policy.

## Static stubs

The optional `stubs` feature parses the subset below without running Python. It rejects tree-sitter
error recovery and uses MIT-licensed `tree-sitter` 0.26.13, `tree-sitter-python` 0.25.0, and
`tree-sitter-language` 0.1.7, which compile on Rust 1.85. Newer `tree-sitter-language` releases
require a higher MSRV. See the [Python grammar](https://docs.rs/crate/tree-sitter-python/0.25.0/source/grammar.js).

`StubOptions` takes a Python major/minor and `sys.platform` profile, source roots, and dotted module
names. `produce_stubs` returns the schema, diagnostics, provenance, and overload facts. Generation
still needs PyO3's usual link dependencies.

Stubs support module functions; top-level classes and bases; methods, constructors, properties,
annotated attributes, imports, aliases, literal `__all__`, parameter kinds, and annotations.
`has_default` records a default's presence; expressions and bodies never execute or serialize.
Missing annotations stay dynamic.
`typing.Any` differs from declared `None`. Quoted forward annotations are decoded, not evaluated.
Undecorated `__new__` is static and keeps its class parameter. Undecorated `__init_subclass__` and
`__class_getitem__` are class methods and omit the bound class parameter. Explicit supported
decorators take precedence. `__init__` remains a constructor. These map to existing IR method kinds.

In annotations, docstrings, and literal `__all__`, `\N{...}` accepts formal printable-ASCII names
case-insensitively; aliases and other names are diagnosed. Module annotations and aliases resolve in
the selected module. Class-scoped `TypeAlias` is diagnosed and omitted.

Annotated instance attributes have getters and setters. Resolved `typing.Final[T]` and
`typing.ClassVar[T]`, including `typing_extensions` and either nesting order, keep `T` but expose
only an instance getter. Lookup remains normal: values are not frozen and class mutation is not
added. Malformed or missing qualifier arguments and unsupported class decorators (including frozen
dataclasses) are diagnosed and omitted, never made writable.
See the typing specifications for [class variables](https://typing.python.org/en/latest/spec/class-compat.html)
and [final declarations](https://typing.python.org/en/latest/spec/qualifiers.html).

Imports resolve only under supplied roots; roots have no priority. When `.pyi` and implementation
files coexist, only the stub is read. `__init__.pyi` and relative paths define package identity.
Duplicate locations (including `name.pyi` and `name/__init__.pyi`) fail as `DuplicateModule`, even
in partial mode. Ambiguous aliases, unresolved references, and alias cycles are diagnosed. Requested
non-ASCII module names fail as `InvalidModuleName`; imported ones produce `unsupported_import_name`.
Symlinks in roots or path components are rejected. Missing relative candidates may be imported
symbols; unsafe or ambiguous candidates fail. Dotted imports acquire existing parent
`__init__.pyi` files for annotation lookup; missing namespace-package parents are allowed, but unsafe,
ambiguous, or unreadable parents fail. Output identity and order use relative paths and file contents,
not root location or filesystem order. Resource limits apply.

Imported-annotation rewriting changes only a dotted name's leading bound identifier; suffixes and
quoted literals such as `Literal["torch.Tensor"]` stay unchanged.

Bases must be nominal names or dotted nominal paths. Parameterized bases (`Base[int]`), dynamic
expressions, and unsupported class-header arguments diagnose and fail strict mode. Partial mode clears
the whole `base_classes` list, including supported bases from that header, and keeps descendant
references only when the base remains in the schema. The result is incomplete, with no dangling base.

After acquisition, C3 lookup copies inherited constructors, static methods, and class methods to
each child; instance methods stay on ancestor traits. A nearer declaration blocks an inherited
name, even when unsupported. Unknown class suites do not justify guessed dispatch. Copied
annotations resolve in the declaring module, with child declarations taking precedence. Builtin
identities (`builtins.range`, profile-specific classes, and Windows-only `WindowsError`) use the
target profile. Class methods bind the accessed child. Overload groups follow copied callable sites
and share aggregate limits. Serialized bases remain direct; authored IR is unchanged. See the
[independent traversal and inherited-output bounds](RESOURCE_BUDGETS.md#static-stub-acquisition).

A missing or duplicate base, cycle, or inconsistent C3 order reports `inheritance_resolution`.
Strict mode refuses the result; partial mode removes all base edges and inherited callables, keeping
acquired declarations without guessing a repair.

Guards support static booleans, `typing.TYPE_CHECKING`, `sys.version_info` and `sys.platform`
comparisons, and combinations of supported guards. The target profile selects a branch; unknown
conditions diagnose, and neither branch runs. Version comparisons use Python tuple ordering against
integer tuples. Profiles know only major/minor: on 3.10, `sys.version_info > (3, 10)` is true and
`== (3, 10)` false; a matching tuple extending past the minor depends on the unknown micro version.
Other right operands are unknown. Guard strings use the checked annotation decoder, and unsupported
literals diagnose so escape spelling cannot change branch selection.

Module attributes use owner-qualified IR paths. Conflicts among module definitions and class methods,
properties, and attributes are detected before completeness checks. Partial mode omits ambiguous
declarations and returns a valid graph with unique definition paths; it never guesses dispatch.
Unannotated simple module assignments take part in conflict checks without producing typed
declarations. Unsupported standalone assignments diagnose. Aliases and `__all__` are handled
separately.

Annotations follow the IR grammar. Unsupported typing, decorators, dynamic exports, nested classes,
and other syntax produce stable diagnostics. The producer does not represent the whole module.

Overloads retain correlated signatures and callable kind in metadata; the callable stays
out of `SchemaIr`. Finalization enforces reader path, signature, parameter, annotation, and aggregate
limits. Invalid or over-limit groups diagnose and are omitted, so the reader cannot mistake them for
complete metadata. Output and diagnostics ignore input order. Consumers must enable overload lowering
or report generation loss. Contradictory kinds are diagnosed, never guessed. Strict mode (default)
refuses incomplete output; partial mode returns its representable subset and diagnostics. Malformed
syntax, ambiguous source identities, and resource-limit failures remain errors in both.

`StubOutput::to_json` emits the IR envelope with `extensions["pyo3_bindgen.stub"]`
(`schemas/stub.json`). It records producer
version, target profile, sorted relative source paths and SHA-256/byte counts, schema identity,
completeness, source-located diagnostics, and overload signatures. It asserts no runtime discovery
and does not reuse capture metadata. See [replay and warning rules](EXTERNAL_IR_LOWERING_CONTRACT.md#stub-manifest).
Serialization also enforces reader source-record, diagnostic, schema-depth, and encoded-byte limits.
Oversized output errors, even when all source is represented.

## Enum naming producers

Use `enum_variant_ident(&str) -> Option<String>` for one Rust variant. For batches,
`plan_enum_variants(&[String]) -> Vec<EnumVariantPlan>` preserves input order, drops names Rust
cannot represent, and keeps the first Python member per Rust name. IR lowering still validates
schemas strictly.

Other languages can use the CLI protocol.

```text
pyo3_bindgen name-plan
```

stdin:

```json
{"python_names":["AL_PHA","al_pha","3GAMMA","!!!"]}
```

stdout:

```json
{"variants":[{"python_name":"AL_PHA","rust_name":"AlPha"},{"python_name":"3GAMMA","rust_name":"V3gamma"}]}
```

Requests allow 8 MiB and 100,000 names. Unknown fields, malformed JSON, and extra arguments
fail without partial stdout. Producers choose ownership conventions.

Invalid requests exit 2 with `ERROR[invalid_arguments]`; input I/O failures exit 1 with
`ERROR[input_read_failed]` and no response. Response write or flush failures exit 3 with
`ERROR[output_publication_uncertain]`. Discard stdout on exit 3 because some bytes may have been
written. Success is one JSON document and a newline. The legacy `run_name_plan() -> Result<(), String>`
remains; `run_name_plan_detailed` exposes typed failure categories.

## Report/provenance consumers

Use `stable_hash(bytes)` for the canonical `fnv1a64:<16 lowercase hex>` provenance digest.

`GenerationReportDocument` flattens typed `GenerationReport` fields and an ordered map of
consumer-owned root extensions. Consumers can deserialize diagnostics with
`GenerationDiagnostic`/`DiagnosticSeverity`, retain unknown extensions, and add a package version
without raw JSON splicing. The CLI still serializes `GenerationReport` directly; this changes neither
the report schema nor generated Rust. Serialization rejects every key reserved by `GenerationReport`,
including omitted optional fields, to prevent overwrites, duplicates, or data loss.

`schemas/generation_report.json` permits non-reserved root fields and closes typed nested objects.
A misspelled root key therefore looks like an extension.
