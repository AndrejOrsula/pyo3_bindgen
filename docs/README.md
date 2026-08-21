# Documentation

Only active source-of-truth documents live here:

- [`EXTERNAL_IR_LOWERING_CONTRACT.md`](EXTERNAL_IR_LOWERING_CONTRACT.md): authoritative `SchemaIr` validation and lowering contract.
- [`CONFIG_CLI_POLICY_MATRIX.md`](CONFIG_CLI_POLICY_MATRIX.md): indexed policy for public configuration, CLI flags, macro behavior, and generated consumer dependencies.
- [`RESOURCE_BUDGETS.md`](RESOURCE_BUDGETS.md): programmatic generation limits, measurement semantics, and scale evidence commands.
- [`OBSERVABILITY_CONTRACT.md`](OBSERVABILITY_CONTRACT.md): correlation identity, stable event fields, redaction/cardinality, and CLI color policy.
- [`PRODUCER_SUPPORT.md`](PRODUCER_SUPPORT.md): supported enum-name planning and typed report/provenance utilities for downstream producers.
- [`release_notes_0.6.md`](release_notes_0.6.md): compatibility history for the current workspace version.

Compatibility pointer:

- [External IR schema additions](EXTERNAL_IR_SCHEMA_ADDITIONS.md): schema evolution history for external IR.

For implementation behavior, precedence is code and tests, then the external-IR contract, then overview or release prose. Update the lowering contract and its compile oracles together when external-IR behavior changes. Run `scripts/check-docs.sh` after changing the active index, local Markdown links, or the set of
root-level Markdown documents; every root document except `README.md` and `SECURITY.md` must be
