use pyo3::Python;
use pyo3::exceptions::PyAttributeError;
use pyo3::types::PyAnyMethods;
use pyo3_bindgen_engine::{
    Codegen, Config, ExternalIrMetadata, GenerationOptions, MetadataFamily, SchemaIr,
};
use sha2::Digest;

fn live_overload_provider_available() -> bool {
    Python::initialize();
    Python::attach(|py| {
        let Ok(typing) = py.import("typing") else {
            return false;
        };
        match typing.getattr("get_overloads") {
            Ok(provider) => provider.is_callable(),
            Err(error) if error.is_instance_of::<PyAttributeError>(py) => py
                .import("typing_extensions")
                .ok()
                .and_then(|extensions| extensions.getattr("get_overloads").ok())
                .is_some_and(|provider| provider.is_callable()),
            Err(_) => false,
        }
    })
}

fn enabled_codegen() -> Codegen {
    Codegen::new(Config {
        generate_provenance: false,
        ..Config::default()
    })
    .with_generation_options(GenerationOptions::new().with_overloads(true))
}

fn pretty(tokens: proc_macro2::TokenStream) -> String {
    prettyplease::unparse(&syn::parse2(tokens).expect("generated Rust parses"))
}

#[test]
fn live_overloads_emit_correlated_entries_in_source_order() {
    let provider_available = live_overload_provider_available();
    let generated = enabled_codegen()
        .module_from_str(
            indoc::indoc! { "
                import typing as _typing
                try:
                    _provider = _typing.get_overloads
                    overload = _typing.overload
                except AttributeError:
                    try:
                        import typing_extensions as _typing_extensions
                        _provider = _typing_extensions.get_overloads
                        overload = _typing_extensions.overload
                    except (ImportError, AttributeError):
                        _provider = None
                        overload = _typing.overload

                @overload
                def choose(value: int) -> int: ...

                @overload
                def choose(value: str) -> str: ...

                def choose(value):
                    return value
            " },
            "overload_live_order",
        )
        .expect("register live module")
        .generate_with_report()
        .expect("generate bindings");
    let code = pretty(generated.tokens);
    if !provider_available {
        assert!(
            !code.contains("fn choose_overload_"),
            "no provider means no fabricated signatures:\n{code}"
        );
        assert!(
            code.contains("fn choose<"),
            "ordinary callable remains available:\n{code}"
        );
        return;
    }
    let first = code
        .find("fn choose_overload_1")
        .unwrap_or_else(|| panic!("first overload missing:\n{code}"));
    let second = code
        .find("fn choose_overload_2")
        .unwrap_or_else(|| panic!("second overload missing:\n{code}"));
    assert!(first < second, "overloads retain source order:\n{code}");
    assert!(
        code.contains("fn choose<"),
        "ordinary callable retained:\n{code}"
    );
}

#[test]
fn classmethod_overloads_bind_receivers_and_keep_self_named_arguments() {
    let provider_available = live_overload_provider_available();
    let generated = enabled_codegen()
        .module_from_str(
            indoc::indoc! { "
                import typing as _typing
                try:
                    _provider = _typing.get_overloads
                    overload = _typing.overload
                except AttributeError:
                    try:
                        import typing_extensions as _typing_extensions
                        _provider = _typing_extensions.get_overloads
                        overload = _typing_extensions.overload
                    except (ImportError, AttributeError):
                        _provider = None
                        overload = _typing.overload

                class Widget:
                    @overload
                    @classmethod
                    def build(cls, self: int) -> int: ...

                    @overload
                    @classmethod
                    def build(cls, self: str) -> str: ...

                    @classmethod
                    def build(cls, self):
                        return self

                    @classmethod
                    @overload
                    def parse(klass, cls: int) -> int: ...

                    @classmethod
                    @overload
                    def parse(klass, cls: str) -> str: ...

                    @classmethod
                    def parse(klass, cls):
                        return cls
            " },
            "overload_classmethod_binding",
        )
        .expect("register live module")
        .generate_with_report()
        .expect("generate bindings");
    let code = pretty(generated.tokens);
    if !provider_available {
        assert!(
            !code.contains("build_overload_"),
            "no provider means no fabricated signatures:\n{code}"
        );
        assert!(
            !code.contains("parse_overload_"),
            "no provider means no fabricated signatures:\n{code}"
        );
        assert!(
            code.contains("pub fn build"),
            "ordinary classmethod remains available:\n{code}"
        );
        assert!(
            code.contains("pub fn parse"),
            "ordinary classmethod remains available:\n{code}"
        );
        return;
    }
    assert!(
        code.contains("build_overload_1"),
        "first overload emitted:\n{code}"
    );
    assert!(
        code.contains("build_overload_2"),
        "second overload emitted:\n{code}"
    );
    assert!(
        code.contains("parse_overload_1"),
        "reverse-order class overload emitted:\n{code}"
    );
    assert!(
        code.contains("parse_overload_2"),
        "reverse-order class overload emitted:\n{code}"
    );
    assert!(
        code.contains("p_self"),
        "caller argument named self retained:\n{code}"
    );
    assert!(
        code.contains("p_cls"),
        "caller argument named cls retained:\n{code}"
    );
}

#[test]
fn external_metadata_is_bound_to_schema_and_emits_signature_entries() {
    let schema: SchemaIr = serde_json::from_value(serde_json::json!({
        "modules": [{
            "name": "external_overload_pkg",
            "is_package": false,
            "functions": [{
                "name": "external_overload_pkg.choose",
                "kind": "Function",
                "params": [{
                    "name": "value",
                    "kind": "PositionalOrKeyword",
                    "annotation": "",
                    "has_default": false
                }],
                "return_type": "",
                "docstring": null
            }]
        }]
    }))
    .expect("schema fixture");
    let schema_bytes = serde_json::to_vec(&schema).expect("canonical SchemaIr serialization");
    let digest = format!("{:x}", sha2::Sha256::digest(&schema_bytes));
    let extensions = serde_json::json!({
        "pyo3_bindgen.overloads": {
            "schema_identity": {
                "algorithm": "pyo3_bindgen.schema_ir.serde_json",
                "sha256": digest,
                "bytes": schema_bytes.len()
            },
            "groups": [{
                "path": "external_overload_pkg.choose",
                "kind": "Function",
                "signatures": [
                    {"parameters": [{"name":"value","kind":"positional_or_keyword","annotation":"int","has_default":false}],"return_type":"int"},
                    {"parameters": [{"name":"value","kind":"positional_or_keyword","annotation":"str","has_default":false}],"return_type":"str"}
                ]
            }]
        }
    });
    let metadata = ExternalIrMetadata::from_extensions_json(
        &schema,
        &serde_json::to_vec(&extensions).expect("metadata JSON"),
    )
    .expect("parse associated metadata");
    assert_eq!(
        metadata.status(MetadataFamily::Overloads),
        pyo3_bindgen_engine::MetadataStatus::Recognized
    );

    let generated = enabled_codegen()
        .with_external_ir_metadata(metadata)
        .expect("attach metadata before registration")
        .modules_from_ir(schema)
        .expect("register external schema")
        .generate()
        .expect("generate external bindings");
    let code = pretty(generated);
    assert!(
        code.contains("fn choose_overload_1"),
        "first signature emitted:\n{code}"
    );
    assert!(
        code.contains("fn choose_overload_2"),
        "second signature emitted:\n{code}"
    );
}

#[test]
fn external_method_binding_kind_changes_overload_operation_identity() {
    let schema: SchemaIr = serde_json::from_value(serde_json::json!({
        "modules": [{
            "name": "overload_kind_pkg",
            "is_package": false,
            "classes": [{
                "name": "overload_kind_pkg.Widget",
                "methods": []
            }]
        }]
    }))
    .expect("schema fixture");
    let schema_bytes = serde_json::to_vec(&schema).expect("canonical SchemaIr serialization");
    let digest = format!("{:x}", sha2::Sha256::digest(&schema_bytes));
    let operation_id = |method_type: &str| {
        let extensions = serde_json::json!({
            "pyo3_bindgen.overloads": {
                "schema_identity": {
                    "algorithm": "pyo3_bindgen.schema_ir.serde_json",
                    "sha256": digest,
                    "bytes": schema_bytes.len()
                },
                "groups": [{
                    "path": "overload_kind_pkg.Widget.make",
                    "kind": {"Method": {"method_type": method_type}},
                    "signatures": [{
                        "parameters": [{
                            "name": "value",
                            "kind": "positional_or_keyword",
                            "annotation": "int",
                            "has_default": false
                        }],
                        "return_type": "int"
                    }, {
                        "parameters": [{
                            "name": "value",
                            "kind": "positional_or_keyword",
                            "annotation": "str",
                            "has_default": false
                        }],
                        "return_type": "str"
                    }]
                }]
            }
        });
        let metadata = ExternalIrMetadata::from_extensions_json(
            &schema,
            &serde_json::to_vec(&extensions).expect("metadata JSON"),
        )
        .expect("parse schema-associated metadata");
        assert_eq!(
            metadata.status(MetadataFamily::Overloads),
            pyo3_bindgen_engine::MetadataStatus::Recognized
        );
        enabled_codegen()
            .with_external_ir_metadata(metadata)
            .expect("attach metadata before registration")
            .modules_from_ir(schema.clone())
            .expect("register schema")
            .generate_artifact_with_analysis()
            .expect("generate overload group")
            .analysis()
            .operation_id()
            .to_owned()
    };

    assert_ne!(operation_id("Class"), operation_id("Static"));
}

#[test]
fn external_metadata_unions_disjoint_families_for_emission_and_identity() {
    let functions = ["alpha", "beta"].map(|name| {
        serde_json::json!({
            "name": format!("overload_union_pkg.{name}"),
            "kind": "Function",
            "params": [],
            "return_type": "",
            "docstring": null
        })
    });
    let schema: SchemaIr = serde_json::from_value(serde_json::json!({
        "modules": [{
            "name": "overload_union_pkg",
            "is_package": false,
            "functions": functions
        }]
    }))
    .expect("schema fixture");
    let schema_bytes = serde_json::to_vec(&schema).expect("canonical SchemaIr serialization");
    let digest = format!("{:x}", sha2::Sha256::digest(&schema_bytes));
    let signature = |annotation: &str| {
        serde_json::json!({
            "parameters": [{
                "name": "value",
                "kind": "positional_or_keyword",
                "annotation": annotation,
                "has_default": false
            }],
            "return_type": annotation
        })
    };
    let group = |path: &str, kind: &str, annotation: &str| {
        serde_json::json!({
            "path": path,
            "kind": kind,
            "signatures": [signature("int"), signature(annotation)]
        })
    };
    let alpha = group("overload_union_pkg.alpha", "Function", "str");
    let beta = group("overload_union_pkg.beta", "Function", "bytes");
    let stub_manifest = serde_json::json!({
        "producer_version": "0.6.0",
        "target": {"python_major": 3, "python_minor": 14, "platform": "linux"},
        "schema_identity": {
            "algorithm": "pyo3_bindgen.schema_ir.serde_json",
            "sha256": digest,
            "bytes": schema_bytes.len()
        },
        "sources": [],
        "complete": true,
        "diagnostics": [],
        "overloads": [beta]
    });
    let universal_manifest = serde_json::json!({
        "schema_identity": {
            "algorithm": "pyo3_bindgen.schema_ir.serde_json",
            "sha256": digest,
            "bytes": schema_bytes.len()
        },
        "groups": [alpha]
    });
    let extensions = serde_json::json!({
        "pyo3_bindgen.stub": stub_manifest,
        "pyo3_bindgen.overloads": universal_manifest
    });
    let metadata = ExternalIrMetadata::from_extensions_json(
        &schema,
        &serde_json::to_vec(&extensions).expect("metadata JSON"),
    )
    .expect("parse co-located metadata");
    assert_eq!(
        metadata.status(MetadataFamily::Overloads),
        pyo3_bindgen_engine::MetadataStatus::Recognized
    );

    let generated = enabled_codegen()
        .with_external_ir_metadata(metadata)
        .expect("attach metadata before registration")
        .modules_from_ir(schema.clone())
        .expect("register schema")
        .generate_artifact_with_analysis()
        .expect("generate merged metadata");
    let code = String::from_utf8_lossy(generated.generated().artifact.bytes());
    assert!(
        code.contains("alpha_overload_1"),
        "missing first source:\n{code}"
    );
    assert!(
        code.contains("beta_overload_1"),
        "missing second source:\n{code}"
    );

    let operation_id = generated.analysis().operation_id();
    for only in [alpha, beta] {
        let extensions = serde_json::json!({
            "pyo3_bindgen.overloads": {
                "schema_identity": {
                    "algorithm": "pyo3_bindgen.schema_ir.serde_json",
                    "sha256": digest,
                    "bytes": schema_bytes.len()
                },
                "groups": [only]
            }
        });
        let metadata = ExternalIrMetadata::from_extensions_json(
            &schema,
            &serde_json::to_vec(&extensions).expect("single-family metadata JSON"),
        )
        .expect("parse single-family metadata");
        let single = enabled_codegen()
            .with_external_ir_metadata(metadata)
            .expect("attach metadata")
            .modules_from_ir(schema.clone())
            .expect("register schema")
            .generate_artifact_with_analysis()
            .expect("generate single family");
        assert_ne!(operation_id, single.analysis().operation_id());
    }
}

#[test]
fn external_overload_annotation_shape_obeys_terminal_budgets() {
    let schema: SchemaIr = serde_json::from_value(serde_json::json!({
        "modules": [{
            "name": "budget_overload_pkg",
            "is_package": false,
            "functions": [{
                "name": "budget_overload_pkg.choose",
                "kind": "Function",
                "params": [],
                "return_type": "",
                "docstring": null
            }]
        }]
    }))
    .expect("schema fixture");
    let schema_bytes = serde_json::to_vec(&schema).expect("canonical SchemaIr serialization");
    let digest = format!("{:x}", sha2::Sha256::digest(&schema_bytes));
    let nested = "list[list[list[list[list[int]]]]]";
    let extensions = serde_json::json!({
        "pyo3_bindgen.overloads": {
            "schema_identity": {
                "algorithm": "pyo3_bindgen.schema_ir.serde_json",
                "sha256": digest,
                "bytes": schema_bytes.len()
            },
            "groups": [{
                "path": "budget_overload_pkg.choose",
                "kind": "Function",
                "signatures": [
                    {"parameters": [{"name":"value","kind":"positional_or_keyword","annotation":nested,"has_default":false}],"return_type":"int"},
                    {"parameters": [{"name":"value","kind":"positional_or_keyword","annotation":"str","has_default":false}],"return_type":"str"}
                ]
            }]
        }
    });
    let metadata = ExternalIrMetadata::from_extensions_json(
        &schema,
        &serde_json::to_vec(&extensions).expect("metadata JSON"),
    )
    .expect("parse associated metadata");
    let model_error = Codegen::new(Config::default())
        .with_generation_options(GenerationOptions::new().with_overloads(true))
        .with_budget(pyo3_bindgen_engine::GenerationBudget {
            max_model_nodes: 20,
            ..pyo3_bindgen_engine::GenerationBudget::default()
        })
        .with_external_ir_metadata(metadata.clone())
        .expect("attach metadata before registration")
        .modules_from_ir(schema.clone())
        .expect("register external schema")
        .generate()
        .expect_err("metadata annotation trees exceed the model-node budget");
    assert!(matches!(
        model_error,
        pyo3_bindgen_engine::PyBindgenError::ResourceLimitExceeded(failure)
            if failure.kind == pyo3_bindgen_engine::ResourceKind::ModelNodes
                && failure.phase == pyo3_bindgen_engine::ResourcePhase::Validation
    ));
    let error = Codegen::new(Config::default())
        .with_generation_options(GenerationOptions::new().with_overloads(true))
        .with_budget(pyo3_bindgen_engine::GenerationBudget {
            max_recursion_depth: 4,
            ..pyo3_bindgen_engine::GenerationBudget::default()
        })
        .with_external_ir_metadata(metadata)
        .expect("attach metadata before registration")
        .modules_from_ir(schema)
        .expect("register external schema")
        .generate()
        .expect_err("nested metadata annotations exceed the depth budget");
    assert!(matches!(
        error,
        pyo3_bindgen_engine::PyBindgenError::ResourceLimitExceeded(failure)
            if failure.kind == pyo3_bindgen_engine::ResourceKind::RecursionDepth
                && failure.phase == pyo3_bindgen_engine::ResourcePhase::Validation
    ));
}

fn recognized_overload_fixture(group_path: &str) -> (SchemaIr, ExternalIrMetadata) {
    let schema: SchemaIr = serde_json::from_value(serde_json::json!({
        "modules": [{
            "name": "unconsumed_overload_pkg",
            "is_package": false,
            "functions": [{
                "name": "unconsumed_overload_pkg.choose",
                "kind": "Function",
                "params": [{
                    "name": "value",
                    "kind": "PositionalOrKeyword",
                    "annotation": "",
                    "has_default": false
                }],
                "return_type": "",
                "docstring": null
            }]
        }]
    }))
    .expect("schema fixture");
    let schema_bytes = serde_json::to_vec(&schema).expect("canonical SchemaIr serialization");
    let digest = format!("{:x}", sha2::Sha256::digest(&schema_bytes));
    let extensions = serde_json::json!({
        "pyo3_bindgen.overloads": {
            "schema_identity": {
                "algorithm": "pyo3_bindgen.schema_ir.serde_json",
                "sha256": digest,
                "bytes": schema_bytes.len()
            },
            "groups": [{
                "path": group_path,
                "kind": "Function",
                "signatures": [
                    {"parameters": [{"name":"value","kind":"positional_or_keyword","annotation":"int","has_default":false}],"return_type":"int"},
                    {"parameters": [{"name":"value","kind":"positional_or_keyword","annotation":"str","has_default":false}],"return_type":"str"}
                ]
            }]
        }
    });
    let metadata = ExternalIrMetadata::from_extensions_json(
        &schema,
        &serde_json::to_vec(&extensions).expect("metadata JSON"),
    )
    .expect("parse associated metadata");
    assert_eq!(
        metadata.status(MetadataFamily::Overloads),
        pyo3_bindgen_engine::MetadataStatus::Recognized
    );
    (schema, metadata)
}

fn overload_diagnostics(report: &pyo3_bindgen_engine::GenerationReport) -> Vec<String> {
    report
        .diagnostics
        .iter()
        .filter(|diagnostic| diagnostic.code == "overload_unconsumed")
        .map(|diagnostic| diagnostic.message.clone())
        .collect()
}

#[test]
fn recognized_overload_metadata_is_reported_unconsumed_when_disabled() {
    let (schema, metadata) = recognized_overload_fixture("unconsumed_overload_pkg.choose");
    let disabled = Codegen::new(Config::default())
        .with_external_ir_metadata(metadata)
        .expect("attach metadata")
        .modules_from_ir(schema)
        .expect("register schema")
        .generate_with_report()
        .expect("disabled recognized overload metadata remains a warning");
    assert_eq!(
        overload_diagnostics(&disabled.report),
        ["1 recognized overload group(s) were not emitted because overload generation is disabled"]
    );
    let code = pretty(disabled.tokens);
    assert!(
        !code.contains("fn choose_overload_1"),
        "disabled overloads must not emit signature entries:\n{code}"
    );
}

#[test]
fn recognized_overload_metadata_without_a_schema_owner_fails_only_when_enabled() {
    let (schema, metadata) = recognized_overload_fixture("unconsumed_overload_absent.choose");
    let enabled = enabled_codegen()
        .with_external_ir_metadata(metadata.clone())
        .expect("attach metadata")
        .modules_from_ir(schema.clone())
        .expect("register schema")
        .generate()
        .expect_err("enabled overload metadata must match the terminal schema");
    assert!(
        enabled
            .to_string()
            .contains("requested overload metadata is invalid for the terminal SchemaIr"),
        "{enabled}"
    );
    let disabled = Codegen::new(Config::default())
        .with_external_ir_metadata(metadata)
        .expect("attach metadata")
        .modules_from_ir(schema)
        .expect("register schema")
        .generate_with_report()
        .expect("disabled mismatched overload metadata remains a warning");
    let messages = overload_diagnostics(&disabled.report);
    assert_eq!(messages.len(), 1, "{messages:?}");
    assert!(
        messages[0].starts_with(
            "recognized overload metadata was not emitted because it does not match the terminal SchemaIr: "
        ),
        "{messages:?}"
    );
}
