# Producer naming and provenance support

Pure naming and report utilities let producers share generator rules without importing
downstream package policy into the engine.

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
flush failures return exit 3 with `ERROR[output_publication_uncertain]`; discard
any partial response. Successful output remains one JSON document followed by a
newline. The legacy `run_name_plan() -> Result<(), String>` library entry point
is retained; `run_name_plan_detailed` exposes the typed failure categories.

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
