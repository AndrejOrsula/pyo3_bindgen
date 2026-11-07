# Producer naming and provenance support

Pure naming and report utilities let producers share generator rules without importing
downstream package policy into the engine.

## Static stubs

The optional `stubs` feature adds a producer for `.pyi` files. The selected parser
is `tree-sitter` 0.26.13 with `tree-sitter-python` 0.25.0 and
`tree-sitter-language` 0.1.7. This exact combination compiles on Rust 1.85;
the newer language support crate requires a higher MSRV. All three are MIT
licensed. The [Python grammar](https://docs.rs/crate/tree-sitter-python/0.25.0/source/grammar.js)
owns syntax parsing; producer code interprets only the subset below. Tree-sitter
error recovery is never accepted as a valid stub.

`StubOptions` requires a `StubTargetProfile` (Python major/minor and `sys.platform`),
explicit source roots, and requested dotted module names. Options, limits, profile,
output, and diagnostic types have private fields with accessors and builders.
`produce_stubs` returns `StubOutput`; callers can inspect its schema, diagnostics,
provenance, and overload facts before generation. No Python interpreter or command
is invoked. The existing generator still has its normal PyO3 link requirements.

The accepted subset includes module functions, top-level classes and inheritance,
instance/class/static methods, constructors, callable methods, properties and
setters, annotated attributes, imports and aliases, literal `__all__`, parameter
kinds, default presence, and annotations. Function bodies are never executed.
Undecorated `__new__` follows Python's implicit static-method rule and retains
its explicit class parameter. Undecorated `__init_subclass__` and
`__class_getitem__` follow Python's implicit class-method rule and omit their
bound class parameter from IR. Explicit supported decorators take precedence;
ordinary `__init__` remains a constructor. These rules use the existing method
kinds and never require Python execution during stub production.
Default values are not evaluated or serialized. Missing annotations remain empty
strings in IR and overload metadata; generation keeps them dynamic. Explicit
`typing.Any` and declared `None` stay distinct. Quoted forward annotations
are decoded as strings, never evaluated. In quoted annotations, docstrings, and literal
`__all__` entries, `\N{...}` escapes decode only formal printable-ASCII character names,
matched case-insensitively as Python does; other names, including aliases, are diagnosed
instead of decoded. Module-level annotations and aliases resolve
against the selected module namespace. Class-scoped `TypeAlias` declarations are
unsupported and diagnosed; they are omitted rather than emitted as properties.

Ordinary annotated instance attributes emit both a getter and a setter. Resolved
`typing.Final[T]` and `typing.ClassVar[T]` qualifiers (including their
`typing_extensions` equivalents and either nesting order) retain the underlying
type but expose only an instance getter. This read-only view uses normal Python
attribute lookup; it neither freezes the object or referenced value nor provides
class-level mutation. Qualifiers are interpreted statically, without evaluating
runtime annotation expressions. Missing or malformed qualifier arguments are
diagnosed and omitted instead of becoming writable fields. Unsupported class
decorators, including frozen dataclasses, remain diagnosed and omitted. See the
typing specification for [class variables](https://typing.python.org/en/latest/spec/class-compat.html)
and [final declarations](https://typing.python.org/en/latest/spec/qualifiers.html).

Imports resolve only within the supplied roots; `.pyi` files take precedence over
implementation files, which are never read or imported. Package identities come
from `__init__.pyi` and relative paths. Source roots are not a priority list: a
module found under more than one root, or as both `name.pyi` and
`name/__init__.pyi`, is an ambiguous source identity and fails with
`DuplicateModule`, even in partial mode. Ambiguous aliases, unresolved declaration
references, and alias cycles produce diagnostics. Module names use the ASCII
identifier subset: a requested non-ASCII (PEP 3131) name fails with
`InvalidModuleName`, and an imported one is not acquired and produces an
`unsupported_import_name` diagnostic on the importing file. Symlinks are rejected,
including roots and path components. Relative
import probes preserve filesystem and source-identity errors: an absent module
candidate can name an imported symbol, but an
unsafe or ambiguous candidate remains an error, including in partial mode. Output
order and source identities depend on relative module paths and source content,
never root location or filesystem enumeration order.
Dotted imports acquire existing parent `__init__.pyi` files as well as the named
module, including imports made under an alias. This retains parent-package
definitions that annotations can reference. A missing parent package stub is
allowed for namespace packages; unsafe, ambiguous, or unreadable parent sources
remain errors. Parent acquisition uses the same source and resource limits.

When resolving imported annotation names, the producer rewrites only the leading identifier
segment of a dotted name bound by an import. For example, `torch.Tensor` can resolve through
`import torch` alongside `from torch import Tensor`, without rewriting the suffix as another
module name. Quoted string literals remain literal values during this rewrite: an annotation
`Literal["torch.Tensor"]` keeps its string unchanged. Rewriting is token-aware: only whole
identifiers match, so names that merely contain the alias stay unchanged.

Class bases must be nominal names or dotted nominal paths in the supported
subset. Parameterized bases such as `Base[int]`, dynamic base expressions, and
unsupported class-header arguments produce diagnostics. Strict production refuses
them. In partial mode, any such diagnostic clears the affected class's entire
`base_classes` list, including otherwise nominal bases in the same header. The
producer remains incomplete, and it retains nominal descendant references only
when their base class remains present in the schema. This avoids unresolved base
identities while preserving valid parts of the graph.

After acquisition, the producer computes C3 member winners and materializes
inherited constructors, static methods, and class methods on each child. Instance
methods continue to use ancestor traits. A nearer declaration of any kind blocks
the same name, including an unsupported declaration retained as a shadow fact;
an unknown class suite cannot justify guessing inherited dispatch. Copied
annotations retain their declaring module's resolution, including builtin type
identities such as `builtins.range`; a local declaration of the same name takes
precedence. Builtin classes introduced in later Python versions and the
Windows-only `WindowsError` use the declared target profile. Classmethod calls
bind the accessed child class. Correlated overload groups are copied to the same
child sites and revalidated under their existing aggregate limits. Serialized
bases remain direct and authored external IR is unchanged. Graph traversal and
inherited output obey the independent bounds in the
[resource contract](RESOURCE_BUDGETS.md#static-stub-acquisition).
If the remaining nominal graph has a missing base, duplicate base, cycle, or
inconsistent C3 order, production records `inheritance_resolution`. Strict mode
refuses that incomplete result. Partial mode conservatively removes all base
edges and performs no inherited-callable expansion, retaining only the acquired
own declarations. It must not serialize an invalid graph or guess a repair order.

Supported conditional guards are static booleans, `typing.TYPE_CHECKING`,
`sys.version_info` comparisons, `sys.platform` comparisons, and Boolean combinations
of supported guards. Selection uses the required target profile. Unknown
conditions produce diagnostics; neither branch is guessed or executed.
`sys.version_info` comparisons follow Python tuple ordering against a tuple literal of
integers. The runtime value has five components and the profile supplies only major and
minor, so at an equal prefix `sys.version_info > (3, 10)` is true and `== (3, 10)` is false
on a 3.10 target. A tuple that matches the target through its second component and continues
depends on the micro version, and is an unknown condition, as is any other right operand.
String literals in supported guards use the same checked Python string decoding
as retained annotation strings. Unsupported literal forms produce a diagnostic;
raw escape spelling must not silently select a different branch.
Module attributes use owner-qualified IR paths. Conflicting module definitions,
and conflicting class declarations across method and property/attribute categories,
must be diagnosed before completeness is decided. Partial production omits
ambiguous definitions and must still return a valid IR graph with no duplicate
definition path; it must not invent dispatch for an ambiguous name.
An unannotated assignment to a simple module name participates in this ambiguity
check even though it cannot itself produce a typed declaration. Standalone
unsupported assignments remain diagnosed; supported aliases and `__all__` retain
their specialized handling.
Annotations may use the existing IR grammar. Unsupported typing, decorators,
dynamic exports, nested classes, and syntax outside this subset remain visible
as stable diagnostics rather than silently pretending full representation.

Overloaded declarations retain their separate correlated signatures in producer metadata, including a shared explicit callable kind. A representable
group is complete producer metadata; its callable remains absent from ordinary IR.
Producer finalization enforces the same path, signature, parameter, annotation,
and aggregate limits as the overload reader. An invalid or over-limit group is
diagnosed and omitted; it cannot be serialized as complete metadata that replay
rejects. Retention and diagnostics remain deterministic across input order.
Consumers must explicitly enable overload lowering, or report the unconsumed
signatures as generation loss. Contradictory callable kinds are diagnosed rather
than guessed. Strict production (the default) refuses incomplete output; explicit
partial mode returns the representable subset and its diagnostics. Malformed
syntax, ambiguous source identities, and resource limit failures remain errors
even in partial mode.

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

Rust callers use `enum_variant_ident(&str) -> Option<String>` for one canonical Rust variant name or
`plan_enum_variants(&[String]) -> Vec<EnumVariantPlan>` for the complete producer preflight policy.
The batch planner preserves input order, drops unrepresentable names, and keeps the first Python
member when canonical Rust names collide. The ordinary IR lowerer remains strict; this helper does
not silently change submitted schemas.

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

Invalid requests return exit 2 with `ERROR[invalid_arguments]`. Input I/O failures
return exit 1 with `ERROR[input_read_failed]` and no response. Response write or
flush failures return exit 3 with `ERROR[output_publication_uncertain]`; consumers
must discard stdout on exit 3 because some or all response bytes may already have
been written. Successful output remains one JSON document followed by a newline.
The legacy `run_name_plan() -> Result<(), String>` library entry point is retained;
`run_name_plan_detailed` exposes the typed failure categories.

## Report/provenance consumers

`stable_hash(bytes)` is the canonical `fnv1a64:<16 lowercase hex>` digest already used by generated
provenance. Consumers can hash their own revision metadata using the same digest spelling.

`GenerationReportDocument` flattens typed `GenerationReport` fields and an ordered map of
consumer-owned root extensions. Consumers can deserialize diagnostics with
`GenerationDiagnostic`/`DiagnosticSeverity`, retain unknown extensions, and add a package version
without raw JSON splicing. The CLI still serializes `GenerationReport` directly; this changes neither
the report schema nor generated Rust. Serialization rejects every key reserved by `GenerationReport`,
including omitted optional fields, to prevent overwrites, duplicates, or data loss.

`schemas/generation_report.json` permits non-reserved root fields and closes typed nested objects.
A misspelled root key therefore looks like an extension.
