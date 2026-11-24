# Documentation

Generate your first bindings from the [quick start](../README.md). To use them in a
Rust project, follow the [usage guide](USAGE.md).

## Use the generator

- Choose flags, features, or generated Rust types in the [configuration matrix](CONFIG_CLI_POLICY_MATRIX.md).
- Supply a Python interface using the [external-IR contract](EXTERNAL_IR_LOWERING_CONTRACT.md) or [static stub and producer guide](PRODUCER_SUPPORT.md).
- Try the [browser playground](../examples/playground/README.md) or run the [local external-IR service](../examples/ir_service/README.md).
- Migrate an existing consumer using the [0.6 release notes](release_notes_0.6.md).

## Work on the project

- Check , [resource budgets](RESOURCE_BUDGETS.md), and [observability](OBSERVABILITY_CONTRACT.md) when changing engine behavior.
- Build the playground compiler with the [VM recipe](../examples/playground/compiler/VM_BUILD.md).
- Report a vulnerability through the [security policy](../SECURITY.md).

Run `scripts/check-docs.sh` after changing a document or link.
