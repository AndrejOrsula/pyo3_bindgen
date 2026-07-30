# External-IR schema additions: `string_backed` and `plain_mirror`



This note is a migration guide layered on top of
[`EXTERNAL_IR_LOWERING_CONTRACT.md`](EXTERNAL_IR_LOWERING_CONTRACT.md), which remains the
authoritative lowering contract. Read that document for the full picture; this page only summarizes
the two per-enum fields and the parameter-order relaxation, and gives the exact before/after CLI
invocations for a producer migrating off `--lenient-ir` / `--enum-string-backed`.

## Compatibility statement

Both fields below are **additive** with `#[serde(default)]`. Every pre-existing IR document —
whether or not it sets either field — parses and lowers **exactly as it did before** these fields
existed: absence (or an explicit `false`) preserves prior behavior byte-for-byte. Every existing CLI
flag (`--lenient-ir`, `--enum-string-backed`, `--no-inherent-forwarders`, `--enum-class-fallback`)
keeps working unchanged; nothing here removes, renames, or repurposes a flag.

"Byte-for-byte" includes the emitted provenance constants. The generator derives
`PYO3_BINDGEN_INPUT_HASH` from the *re-serialized* IR document, so both fields are skipped on
serialization when `false`: an absent (or explicitly `false`) field produces the exact input hash the
same document produced before these fields existed. Setting either field to `true` does change that
hash — correctly, since it changes the lowering.

## The two per-enum fields

Both fields live on `EnumIr`, alongside `is_flag`/`is_open`:

| Field | Type | JSON default | Effect when `true` |
|---|---|---|---|
| `string_backed` | `bool` | `false` | That enum's mirror round-trips through its member **name string** (`as_py_name`/`from_py_name`) instead of importing a backing Python `enum` class. Per-enum equivalent of the whole-document `--enum-string-backed` flag; effective string-backing is `cfg.enum_ir_string_backed \|\| enum_ir.string_backed` (logical OR). See "Per-enum string-backing" in the lowering contract. |
| `plain_mirror` | `bool` | `false` | Explicit producer sign-off to accept `is_flag`/`is_open` under **strict** (non-lenient) validation and lower the enum as a plain mirror `enum` with the flag/open semantics deliberately dropped — the same lowering `--lenient-ir` already produces for a flag/open enum. Without it, strict validation still rejects `is_flag`/`is_open`; `--lenient-ir` is unaffected either way. See "Per-enum flag/open opt-in" in the lowering contract. |

Both fields are per-enum, so a single document can mix enums that need them with enums that don't —
unlike the whole-document `--enum-string-backed` / `--lenient-ir` flags, which apply uniformly.

## Parameter-order relaxation

A required positional parameter following a defaulted one (Python-invalid signature order, but
`has_default` is emission-metadata only — it never reaches the emitted Rust signature, so lowering is
order-independent) is now accepted **unconditionally**, by both strict and lenient external IR. This
was previously a strict-mode hard error that only `--lenient-ir` relaxed; there is no field or flag to
set for this — it is simply no longer rejected. It is not a compatibility risk: any document that
previously needed `--lenient-ir` for this reason keeps working with or without that flag.



## Migration: exact CLI invocations

**Before** (today, both issues still routed through the document-wide `--lenient-ir` /
`--enum-string-backed` flags):

```sh
pyo3_bindgen --ir schema.json --lenient-ir --enum-string-backed
```



```sh
pyo3_bindgen --ir schema.json
```

No flags are required — the per-document flags are superseded by per-enum fields carrying the same
decision the producer already has to make per enum (which enums are flag/open, which enums lack an
importable backing class). The parameter-order relaxation needs no flag on either side of the
migration, since it is now unconditional.

`--lenient-ir` and `--enum-string-backed` remain available and fully supported for documents that
prefer a document-wide switch, or during an incremental migration where only some enums have been
updated to carry the new fields yet.

## Still lenient-only

Every other `lenient_external_ir` branch in the validator is unchanged by this work; nothing else was
promoted. The audit (grep `lenient` across `crates/pyo3_bindgen_engine/src/schema_validation.rs`)
found exactly the two branches promoted above and their call-site plumbing — no other
`lenient_external_ir`-gated behavior exists in the validator today. If a future change discovers or
adds another lenient-only branch, it belongs in this section, named with its file:line.

## See also

- [`EXTERNAL_IR_LOWERING_CONTRACT.md`](EXTERNAL_IR_LOWERING_CONTRACT.md): the full lowering contract,
  including the "Per-enum string-backing" and "Per-enum flag/open opt-in" sections these fields
  belong to, and the "Parameter grammar" table.
  these fields are additive under.
