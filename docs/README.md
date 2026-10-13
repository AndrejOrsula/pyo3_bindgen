# Documentation

- [External-IR contract](EXTERNAL_IR_LOWERING_CONTRACT.md): wire validation and generated mappings.
- [Configuration matrix](CONFIG_CLI_POLICY_MATRIX.md): Config, CLI, macro, type families, symbol selection, semantic manifests, delivery/comparison, and consumer dependencies.
- [Resource budgets](RESOURCE_BUDGETS.md): limits and measurement semantics.
- [Observability contract](OBSERVABILITY_CONTRACT.md): events, correlation, and output policy.
- [Producer support](PRODUCER_SUPPORT.md): naming protocol and report/provenance utilities.
- [0.6 release notes](release_notes_0.6.md): consumer migration and release announcement source.
- [Schema migration pointer](EXTERNAL_IR_SCHEMA_ADDITIONS.md): retained downstream link; definitions live in the IR contract.

Repository entry points: [README](../README.md), ,
[security policy](../SECURITY.md),
[browser playground](../examples/playground/README.md),
[browser compiler VM recipe](../examples/playground/compiler/VM_BUILD.md),
[local external-IR service](../examples/ir_service/README.md).
Code/tests govern behavior. Update contracts with implementation. Run `scripts/check-docs.sh` after documentation changes.
