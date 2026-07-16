//! Tests for the external schema-source (IR) seam.

use pyo3_bindgen_engine::{
    ClassIr, Codegen, Config, EnumAliasIr, EnumIr, EnumKindIr, EnumVariantIr, FunctionIr,
    FunctionKindIr, ImportIr, MethodKindIr, ModuleIr, ParameterIr, ParameterKindIr, PropertyIr,
    SchemaIr,
};

/// A `ModuleIr` with every collection empty; individual tests fill in what they need.
fn empty_module(name: &str, is_package: bool) -> ModuleIr {
    ModuleIr {
        name: name.to_owned(),
        docstring: None,
        is_package,
        classes: vec![],
        enums: vec![],
        functions: vec![],
        properties: vec![],
        submodules: vec![],
        prelude: vec![],
        imports: vec![],
        type_vars: vec![],
    }
}

/// A base-less `ClassIr` with no members.
fn class(name: &str, base_classes: Vec<String>) -> ClassIr {
    ClassIr {
        name: name.to_owned(),
        base_classes,
        docstring: None,
        methods: vec![],
        properties: vec![],
    }
}

fn generate_authored_parent_with_dotted_child(
    child_first: bool,
    parent_docstring: &str,
    child_return_type: &str,
) -> pyo3_bindgen_engine::GeneratedBindings {
    let mut parent = empty_module("pkg", false);
    parent.docstring = Some(parent_docstring.to_owned());
    parent.functions.push(FunctionIr {
        name: "pkg.root_value".to_owned(),
        kind: FunctionKindIr::Function,
        params: vec![ParameterIr {
            name: "self".to_owned(),
            kind: ParameterKindIr::PositionalOrKeyword,
            annotation: "int".to_owned(),
            has_default: false,
        }],
        return_type: "int".to_owned(),
        docstring: None,
    });

    let mut child = empty_module("pkg.child", false);
    child.functions.push(FunctionIr {
        name: "pkg.child.child_value".to_owned(),
        kind: FunctionKindIr::Function,
        params: vec![],
        return_type: child_return_type.to_owned(),
        docstring: None,
    });

    let modules = if child_first {
        vec![child, parent]
    } else {
        vec![parent, child]
    };
    Codegen::default()
        .modules_from_ir(SchemaIr { modules })
        .unwrap()
        .generate_with_report()
        .unwrap()
}

fn cstr(value: &str) -> std::ffi::CString {
    std::ffi::CString::new(value).unwrap()
}

#[test]
fn module_function_named_obj_is_generated() {
    let mut module = empty_module("pkg", false);
    module.functions.push(FunctionIr {
        name: "pkg.obj".to_owned(),
        kind: FunctionKindIr::Function,
        params: vec![],
        return_type: "int".to_owned(),
        docstring: None,
    });

    let tokens = Codegen::default()
        .modules_from_ir(SchemaIr {
            modules: vec![module],
        })
        .unwrap()
        .generate()
        .unwrap()
        .to_string();

    assert!(
        tokens.contains("fn obj"),
        "a valid Python module function must not be silently dropped: {tokens}"
    );
}

#[test]
fn live_module_function_named_obj_is_generated() {
    pyo3::Python::initialize();
    let tokens = pyo3::Python::attach(|py| {
        let module = pyo3::types::PyModule::from_code(
            py,
            cstr("def obj() -> int:\n    return 1\n").as_c_str(),
            cstr("reserved_name.py").as_c_str(),
            cstr("reserved_name").as_c_str(),
        )
        .unwrap();
        Codegen::default()
            .module(&module)
            .unwrap()
            .generate()
            .unwrap()
            .to_string()
    });

    assert!(
        tokens.contains("fn obj"),
        "live introspection must not silently drop a valid Python function: {tokens}"
    );
}

/// (a) A hand-built `SchemaIr` for a tiny module emits byte-identical tokens to the
/// equivalent live-introspected module.
#[test]
fn ir_emits_byte_identical_tokens_to_live_module() {
    // Compare the actual generated bindings; the provenance hash is intentionally
    // content-derived (and therefore differs by design between the two paths), and
    // the prelude adds an orthogonal re-export module, so both are disabled here.
    let cfg = Config::builder()
        .generate_provenance(false)
        .generate_preludes(false)
        .build();

    // Live introspection of a tiny module.
    pyo3::Python::initialize();
    let live_codegen = pyo3::Python::attach(|py| {
        let module = pyo3::types::PyModule::from_code(
            py,
            cstr("\"\"\"Tiny module.\"\"\"\n\ndef foo(x: int) -> int:\n    return x\n").as_c_str(),
            cstr("tinymod/__init__.py").as_c_str(),
            cstr("tinymod").as_c_str(),
        )
        .unwrap();
        Codegen::new(cfg.clone()).module(&module).unwrap()
    });
    let live_tokens = live_codegen.generate().unwrap().to_string();

    // Equivalent hand-built IR (no live introspection).
    let ir = SchemaIr {
        modules: vec![ModuleIr {
            name: "tinymod".to_owned(),
            docstring: Some("Tiny module.".to_owned()),
            is_package: false,
            classes: vec![],
            enums: vec![],
            functions: vec![FunctionIr {
                name: "tinymod.foo".to_owned(),
                kind: FunctionKindIr::Function,
                params: vec![ParameterIr {
                    name: "x".to_owned(),
                    kind: ParameterKindIr::PositionalOrKeyword,
                    annotation: "int".to_owned(),
                    has_default: false,
                }],
                return_type: "int".to_owned(),
                docstring: None,
            }],
            properties: vec![],
            submodules: vec![],
            prelude: vec![],
            imports: vec![],
            type_vars: vec![],
        }],
    };
    let ir_tokens = Codegen::new(cfg)
        .modules_from_ir(ir)
        .unwrap()
        .generate()
        .unwrap()
        .to_string();

    assert_eq!(
        live_tokens, ir_tokens,
        "IR-generated tokens must be byte-identical to the live path"
    );
}

/// Build a small but representative IR: a package with a typed-pointer getter that
/// resolves to another class newtype, plus a mirrored enum.
fn sample_schema() -> SchemaIr {
    SchemaIr {
        modules: vec![ModuleIr {
            name: "pkg".to_owned(),
            docstring: Some("Package.".to_owned()),
            is_package: true,
            classes: vec![],
            enums: vec![],
            functions: vec![],
            properties: vec![],
            submodules: vec![ModuleIr {
                name: "pkg.types".to_owned(),
                docstring: None,
                is_package: true,
                enums: vec![EnumIr {
                    name: "pkg.types.Color".to_owned(),
                    kind: EnumKindIr::Enum,
                    variants: vec![
                        EnumVariantIr {
                            py_name: "RED".to_owned(),
                            value_repr: "1".to_owned(),
                        },
                        EnumVariantIr {
                            py_name: "GREEN".to_owned(),
                            value_repr: "2".to_owned(),
                        },
                    ],
                    aliases: vec![],
                    docstring: None,
                    is_flag: false,
                    is_open: false,
                }],
                classes: vec![
                    ClassIr {
                        name: "pkg.types.Inner".to_owned(),
                        base_classes: vec![],
                        docstring: None,
                        methods: vec![],
                        properties: vec![],
                    },
                    ClassIr {
                        name: "pkg.types.Outer".to_owned(),
                        base_classes: vec![],
                        docstring: None,
                        methods: vec![],
                        properties: vec![
                            PropertyIr {
                                name: "inner".to_owned(),
                                py_type: "pkg.types.Inner".to_owned(),
                                setter_type: None,
                                readonly: true,
                                docstring: None,
                                setter_docstring: None,
                            },
                            PropertyIr {
                                name: "color".to_owned(),
                                py_type: "pkg.types.Color".to_owned(),
                                setter_type: None,
                                readonly: true,
                                docstring: None,
                                setter_docstring: None,
                            },
                        ],
                    },
                ],
                functions: vec![],
                properties: vec![],
                submodules: vec![],
                prelude: vec![],
                imports: vec![],
                type_vars: vec![],
            }],
            prelude: vec![],
            imports: vec![],
            type_vars: vec![],
        }],
    }
}

/// (b) The IR path produces bindings without reaching any `pyo3` interpreter: it
/// never imports Python, and the report carries no Python metadata.
#[test]
fn ir_path_is_python_free() {
    // NOTE: deliberately do NOT call `pyo3::Python::initialize()`.
    let generated = Codegen::new(Config::default())
        .modules_from_ir(sample_schema())
        .unwrap()
        .generate_with_report()
        .unwrap();

    // The report must not attach to a Python interpreter for the IR path.
    assert!(
        generated.report.python.is_none(),
        "IR path must not populate Python metadata"
    );
    assert!(
        generated
            .report
            .modules
            .iter()
            .all(|module| module.input_kind == "external_ir"),
        "IR modules should be reported as `external_ir`"
    );

    // Sanity: the expected emitted shapes are present.
    let tokens = generated.tokens.to_string();
    assert!(tokens.contains("pub struct Outer"), "missing Outer newtype");
    assert!(tokens.contains("pub struct Inner"), "missing Inner newtype");
    assert!(tokens.contains("pub enum Color"), "missing Color enum");
    // The typed pointer getter resolves to the `Inner` newtype, not a bare PyAny.
    assert!(
        tokens.contains("PyResult < Inner >"),
        "typed getter should resolve to the Inner newtype: {tokens}"
    );
}

#[test]
fn external_ir_enum_value_repr_remains_caller_controlled() {
    let mut module = empty_module("pkg", false);
    module.enums.push(EnumIr {
        name: "pkg.Value".to_owned(),
        kind: EnumKindIr::Enum,
        variants: vec![EnumVariantIr {
            py_name: "PRIMARY".to_owned(),
            value_repr: "<CallerValue object at 0xCAFE>".to_owned(),
        }],
        aliases: vec![EnumAliasIr {
            py_name: "ALIAS".to_owned(),
            target_py_name: "PRIMARY".to_owned(),
            value_repr: "caller-supplied alias repr".to_owned(),
        }],
        docstring: None,
        is_flag: false,
        is_open: false,
    });

    let generated = Codegen::default()
        .modules_from_ir(SchemaIr {
            modules: vec![module],
        })
        .unwrap()
        .generate_with_report()
        .unwrap();
    let enumeration = &generated.report.modules[0].enums[0];

    assert_eq!(
        enumeration.variants[0].value_repr,
        "<CallerValue object at 0xCAFE>"
    );
    assert_eq!(
        enumeration.aliases[0].value_repr,
        "caller-supplied alias repr"
    );
}

#[test]
fn external_ir_enum_alias_requires_exact_python_target() {
    let mut module = empty_module("pkg", false);
    module.enums = vec![EnumIr {
        name: "pkg.Mode".to_owned(),
        kind: EnumKindIr::Enum,
        variants: vec![EnumVariantIr {
            py_name: "foo-bar".to_owned(),
            value_repr: "1".to_owned(),
        }],
        aliases: vec![EnumAliasIr {
            py_name: "ALIAS".to_owned(),
            target_py_name: "foo_bar".to_owned(),
            value_repr: "1".to_owned(),
        }],
        docstring: None,
        is_flag: false,
        is_open: false,
    }];

    let error = Codegen::default()
        .modules_from_ir(SchemaIr {
            modules: vec![module],
        })
        .expect_err("an alias target must match a canonical Python member exactly");

    assert!(
        error
            .to_string()
            .contains("alias 'ALIAS' targets missing canonical member 'foo_bar'"),
        "unexpected error: {error}"
    );
}

/// (b') The same IR regenerated twice yields a stable, content-derived drift hash.
#[test]
fn ir_input_hash_is_stable_across_regenerations() {
    let first = Codegen::new(Config::default())
        .modules_from_ir(sample_schema())
        .unwrap()
        .generate_with_report()
        .unwrap();
    let second = Codegen::new(Config::default())
        .modules_from_ir(sample_schema())
        .unwrap()
        .generate_with_report()
        .unwrap();

    let hashes = |report: &pyo3_bindgen_engine::GenerationReport| {
        report
            .modules
            .iter()
            .map(|module| module.input_hash.clone())
            .collect::<Vec<_>>()
    };
    assert_eq!(hashes(&first.report), hashes(&second.report));
    assert_eq!(first.tokens.to_string(), second.tokens.to_string());
}

/// (c) `SchemaIr` round-trips losslessly through JSON.
#[test]
fn schema_ir_serde_round_trip() {
    let schema = sample_schema();
    let json = serde_json::to_string(&schema).unwrap();
    let restored: SchemaIr = serde_json::from_str(&json).unwrap();
    assert_eq!(schema, restored);
}

/// Malformed root module paths must be rejected at the external-IR seam. They must
/// never reach generation, where an empty path segment can trigger a panic.
#[test]
fn malformed_root_module_paths_are_rejected_without_panicking() {
    let mut failures = Vec::new();

    for malformed in ["", ".", ".pkg", "pkg.", "pkg..child"] {
        let outcome = std::panic::catch_unwind(|| {
            Codegen::new(Config::default()).modules_from_ir(SchemaIr {
                modules: vec![empty_module(malformed, false)],
            })
        });

        match outcome {
            Ok(Err(_)) => {}
            Ok(Ok(_)) => failures.push(format!("{malformed:?}: accepted")),
            Err(_) => failures.push(format!("{malformed:?}: panicked")),
        }
    }

    assert!(
        failures.is_empty(),
        "malformed root module paths must return Err: {}",
        failures.join(", ")
    );
}

#[test]
fn duplicate_external_ir_module_paths_are_rejected() {
    let error = Codegen::default()
        .modules_from_ir(SchemaIr {
            modules: vec![empty_module("pkg", true), empty_module("pkg", true)],
        })
        .expect_err("duplicate source modules must not be silently merged");

    assert!(
        error.to_string().contains("duplicate module path 'pkg'"),
        "unexpected error: {error}",
    );
}

#[test]
fn duplicate_external_ir_definition_paths_are_rejected() {
    let mut module = empty_module("pkg", true);
    module.classes = vec![class("pkg.Widget", vec![]), class("pkg.Widget", vec![])];

    let error = Codegen::default()
        .modules_from_ir(SchemaIr {
            modules: vec![module],
        })
        .expect_err("duplicate definitions must not reach Rust code generation");

    assert!(
        error
            .to_string()
            .contains("duplicate definition path 'pkg.Widget'"),
        "unexpected error: {error}",
    );
}

#[test]
fn external_ir_class_must_belong_to_its_owning_module() {
    let mut module = empty_module("pkg", true);
    module.classes = vec![class("other.Widget", vec![])];

    let error = Codegen::default()
        .modules_from_ir(SchemaIr {
            modules: vec![module],
        })
        .expect_err("a class outside its owning module must be rejected");

    assert!(
        error
            .to_string()
            .contains("class path 'other.Widget' must be owned by module 'pkg'"),
        "unexpected error: {error}",
    );
}

#[test]
fn external_ir_enum_must_belong_to_its_owning_module() {
    let mut module = empty_module("pkg", true);
    module.enums.push(EnumIr {
        name: "other.Color".to_owned(),
        kind: EnumKindIr::Enum,
        variants: vec![EnumVariantIr {
            py_name: "RED".to_owned(),
            value_repr: "1".to_owned(),
        }],
        aliases: vec![],
        docstring: None,
        is_flag: false,
        is_open: false,
    });

    let error = Codegen::default()
        .modules_from_ir(SchemaIr {
            modules: vec![module],
        })
        .expect_err("an enum outside its owning module must be rejected");

    assert!(
        error
            .to_string()
            .contains("enum path 'other.Color' must be owned by module 'pkg'"),
        "unexpected error: {error}",
    );
}

#[test]
fn external_ir_function_must_belong_to_its_owning_module() {
    let mut module = empty_module("pkg", true);
    module.functions.push(FunctionIr {
        name: "other.run".to_owned(),
        kind: FunctionKindIr::Function,
        params: vec![],
        return_type: String::new(),
        docstring: None,
    });

    let error = Codegen::default()
        .modules_from_ir(SchemaIr {
            modules: vec![module],
        })
        .expect_err("a function outside its owning module must be rejected");

    assert!(
        error
            .to_string()
            .contains("function path 'other.run' must be owned by module 'pkg'"),
        "unexpected error: {error}",
    );
}

#[test]
fn external_ir_property_must_belong_to_its_owning_module() {
    let mut module = empty_module("pkg", true);
    module.properties.push(PropertyIr {
        name: "other.value".to_owned(),
        py_type: "int".to_owned(),
        setter_type: None,
        readonly: true,
        docstring: None,
        setter_docstring: None,
    });

    let error = Codegen::default()
        .modules_from_ir(SchemaIr {
            modules: vec![module],
        })
        .expect_err("a property outside its owning module must be rejected");

    assert!(
        error
            .to_string()
            .contains("property path 'other.value' must be owned by module 'pkg'"),
        "unexpected error: {error}",
    );
}

#[test]
fn external_ir_nested_module_must_belong_to_its_parent_module() {
    let mut module = empty_module("pkg", true);
    module.submodules = vec![empty_module("other.child", false)];

    let error = Codegen::default()
        .modules_from_ir(SchemaIr {
            modules: vec![module],
        })
        .expect_err("a nested module outside its declared parent must be rejected");

    assert!(
        error
            .to_string()
            .contains("module path 'other.child' must be owned by module 'pkg'"),
        "unexpected error: {error}",
    );
}

#[test]
fn external_ir_method_must_belong_to_its_owning_class() {
    let mut widget = class("pkg.Widget", vec![]);
    widget.methods.push(FunctionIr {
        name: "other.Widget.run".to_owned(),
        kind: FunctionKindIr::Method {
            method_type: MethodKindIr::Static,
        },
        params: vec![],
        return_type: String::new(),
        docstring: None,
    });
    let mut module = empty_module("pkg", true);
    module.classes = vec![widget];

    let error = Codegen::default()
        .modules_from_ir(SchemaIr {
            modules: vec![module],
        })
        .expect_err("a method outside its owning class must be rejected");

    assert!(
        error
            .to_string()
            .contains("method path 'other.Widget.run' must be owned by class 'pkg.Widget'"),
        "unexpected error: {error}",
    );
}

#[test]
fn external_ir_method_can_use_owner_relative_name() {
    let mut widget = class("pkg.Widget", vec![]);
    widget.methods.push(FunctionIr {
        name: "make".to_owned(),
        kind: FunctionKindIr::Method {
            method_type: MethodKindIr::Static,
        },
        params: vec![],
        return_type: String::new(),
        docstring: None,
    });
    let mut module = empty_module("pkg", true);
    module.classes = vec![widget];

    let tokens = Codegen::default()
        .modules_from_ir(SchemaIr {
            modules: vec![module],
        })
        .expect("ClassIr permits owner-relative method names")
        .generate()
        .unwrap()
        .to_string();

    assert!(
        tokens.contains("fn make"),
        "missing relative method: {tokens}"
    );
}

#[test]
fn external_ir_method_property_name_collision_is_rejected() {
    let mut widget = class("pkg.Widget", vec![]);
    widget.methods.push(FunctionIr {
        name: "pkg.Widget.value".to_owned(),
        kind: FunctionKindIr::Method {
            method_type: MethodKindIr::Static,
        },
        params: vec![],
        return_type: String::new(),
        docstring: None,
    });
    widget.properties.push(PropertyIr {
        name: "value".to_owned(),
        py_type: "int".to_owned(),
        setter_type: None,
        readonly: true,
        docstring: None,
        setter_docstring: None,
    });
    let mut module = empty_module("pkg", true);
    module.classes = vec![widget];

    let error = Codegen::default()
        .modules_from_ir(SchemaIr {
            modules: vec![module],
        })
        .expect_err("method/property Rust symbol collisions must be rejected");

    assert!(
        error
            .to_string()
            .contains("duplicate definition path 'pkg.Widget.value'"),
        "unexpected error: {error}",
    );
}

#[test]
fn external_ir_property_setter_method_collision_is_rejected() {
    let mut widget = class("pkg.Widget", vec![]);
    widget.methods.push(FunctionIr {
        name: "pkg.Widget.set_value".to_owned(),
        kind: FunctionKindIr::Method {
            method_type: MethodKindIr::Static,
        },
        params: vec![],
        return_type: String::new(),
        docstring: None,
    });
    widget.properties.push(PropertyIr {
        name: "value".to_owned(),
        py_type: "int".to_owned(),
        setter_type: None,
        readonly: false,
        docstring: None,
        setter_docstring: None,
    });
    let mut module = empty_module("pkg", true);
    module.classes = vec![widget];

    let error = Codegen::default()
        .modules_from_ir(SchemaIr {
            modules: vec![module],
        })
        .expect_err("generated setter/method collisions must be rejected");

    assert!(
        error
            .to_string()
            .contains("Rust value symbol collision 'set_value'"),
        "unexpected error: {error}",
    );
}

#[test]
fn external_ir_module_property_setter_function_name_collision_is_rejected() {
    let mut module = empty_module("pkg", true);
    module.functions.push(FunctionIr {
        name: "pkg.set_value".to_owned(),
        kind: FunctionKindIr::Function,
        params: vec![],
        return_type: String::new(),
        docstring: None,
    });
    module.properties.push(PropertyIr {
        name: "pkg.value".to_owned(),
        py_type: "int".to_owned(),
        setter_type: None,
        readonly: false,
        docstring: None,
        setter_docstring: None,
    });

    let error = Codegen::default()
        .modules_from_ir(SchemaIr {
            modules: vec![module],
        })
        .expect_err(
            "a module-level property setter colliding with a module-level function must be rejected",
        );

    assert!(
        error
            .to_string()
            .contains("Rust value symbol collision 'set_value'"),
        "unexpected error: {error}",
    );
}

#[test]
fn sanitized_external_ir_type_name_collisions_are_rejected() {
    let mut module = empty_module("pkg", true);
    module.classes = vec![class("pkg.Self", vec![]), class("pkg.s_Self", vec![])];

    let error = Codegen::default()
        .modules_from_ir(SchemaIr {
            modules: vec![module],
        })
        .expect_err("distinct Python names must not emit one Rust type symbol");

    assert!(
        error
            .to_string()
            .contains("Rust type symbol collision 's_Self'"),
        "unexpected error: {error}",
    );
}

#[test]
fn sanitized_external_ir_class_submodule_collisions_are_rejected() {
    let mut module = empty_module("pkg", true);
    module.classes = vec![class("pkg.Self", vec![])];
    module.submodules = vec![empty_module("pkg.s_Self", false)];

    let error = Codegen::default()
        .modules_from_ir(SchemaIr {
            modules: vec![module],
        })
        .expect_err("sanitized class/submodule symbols must not collide");

    assert!(
        error
            .to_string()
            .contains("Rust type symbol collision 's_Self'"),
        "unexpected error: {error}",
    );
}

/// Two dotted-named top-level modules sharing a root must collapse into a single
/// `pub mod` for that root, not emit it twice (which would be `E0428`).
#[test]
fn dotted_sibling_modules_merge_into_one_root() {
    let mut a = empty_module("pkg.a", true);
    a.functions.push(FunctionIr {
        name: "pkg.a.foo".to_owned(),
        kind: FunctionKindIr::Function,
        params: vec![],
        return_type: "int".to_owned(),
        docstring: None,
    });
    let mut b = empty_module("pkg.b", true);
    b.functions.push(FunctionIr {
        name: "pkg.b.bar".to_owned(),
        kind: FunctionKindIr::Function,
        params: vec![],
        return_type: "int".to_owned(),
        docstring: None,
    });
    let ir = SchemaIr {
        modules: vec![a, b],
    };

    let generated = Codegen::new(Config::default())
        .modules_from_ir(ir)
        .unwrap()
        .generate_with_report()
        .unwrap();
    let tokens = generated.tokens.to_string();

    assert_eq!(
        tokens.matches("mod pkg ").count(),
        1,
        "the shared `pkg` root must be emitted exactly once: {tokens}"
    );
    // Both siblings survived the merge.
    assert!(tokens.contains("mod a "), "missing merged submodule `a`");
    assert!(tokens.contains("mod b "), "missing merged submodule `b`");
    assert!(
        generated
            .report
            .modules
            .iter()
            .filter(|module| ["pkg", "pkg.a", "pkg.b"].contains(&module.name.as_str()))
            .all(|module| module.input_kind == "external_ir"),
        "synthetic and authored modules must retain external-IR provenance: {:?}",
        generated.report.modules
    );
}

#[test]
fn authored_parent_metadata_survives_dotted_child_in_either_order() {
    let child_first =
        generate_authored_parent_with_dotted_child(true, "Authored package documentation.", "int");
    let parent_first =
        generate_authored_parent_with_dotted_child(false, "Authored package documentation.", "int");
    let root_hash = |generated: &pyo3_bindgen_engine::GeneratedBindings| {
        let root = generated
            .report
            .modules
            .iter()
            .find(|module| module.name == "pkg")
            .unwrap();
        assert_eq!(root.input_kind, "external_ir");
        assert!(generated
            .tokens
            .to_string()
            .contains("Authored package documentation."));
        assert!(generated.report.diagnostics.iter().any(|diagnostic| {
            diagnostic.code == "function_self_parameter_renamed"
                && diagnostic.path.as_deref() == Some("pkg.root_value")
        }));
        root.input_hash.clone()
    };

    assert_eq!(root_hash(&child_first), root_hash(&parent_first));
}

#[test]
fn merged_parent_hash_tracks_authored_and_dotted_child_input() {
    let root_hash = |child_first, parent_docstring, child_return_type| {
        generate_authored_parent_with_dotted_child(child_first, parent_docstring, child_return_type)
            .report
            .modules
            .into_iter()
            .find(|module| module.name == "pkg")
            .unwrap()
            .input_hash
    };

    for child_first in [false, true] {
        let baseline = root_hash(child_first, "Authored package documentation.", "int");
        assert_ne!(
            baseline,
            root_hash(child_first, "Changed authored documentation.", "int"),
            "merged root hash must track authored-parent input"
        );
        assert_ne!(
            baseline,
            root_hash(child_first, "Authored package documentation.", "str"),
            "merged root hash must track separately supplied child input"
        );
    }

    assert_eq!(
        root_hash(false, "Authored package documentation.", "int"),
        root_hash(true, "Authored package documentation.", "int"),
        "semantically identical merged trees must hash identically in either registration order"
    );
}

#[test]
fn merged_parent_hash_tracks_dotted_child_order() {
    let root_hash = |child_names: [&str; 2]| {
        let modules = child_names
            .into_iter()
            .map(|name| empty_module(&format!("pkg.{name}"), false))
            .collect();
        Codegen::default()
            .modules_from_ir(SchemaIr { modules })
            .unwrap()
            .generate_with_report()
            .unwrap()
            .report
            .modules
            .into_iter()
            .find(|module| module.name == "pkg")
            .unwrap()
            .input_hash
    };

    assert_ne!(
        root_hash(["alpha", "beta"]),
        root_hash(["beta", "alpha"]),
        "merged root hash must preserve caller-supplied sibling order"
    );
}

/// A class supplying only its direct base must still receive an empty impl for every
/// transitive ancestor's `Methods` trait (otherwise the supertrait bound is
/// unsatisfied — `E0277`).
#[test]
fn direct_bases_expand_to_full_ancestor_impls() {
    let mut module = empty_module("pkg", true);
    module.classes = vec![
        class("pkg.A", vec![]),
        class("pkg.B", vec!["pkg.A".to_owned()]),
        // Only the direct base is listed; the engine must complete the closure.
        class("pkg.C", vec!["pkg.B".to_owned()]),
    ];
    let ir = SchemaIr {
        modules: vec![module],
    };

    let tokens = Codegen::new(Config::default())
        .modules_from_ir(ir)
        .unwrap()
        .generate()
        .unwrap()
        .to_string();

    assert!(
        tokens.contains("BMethods for C"),
        "missing direct-base impl for C: {tokens}"
    );
    assert!(
        tokens.contains("AMethods for C"),
        "transitive ancestor impl (A) was not emitted for C: {tokens}"
    );
}

#[test]
fn multiple_inheritance_exposes_every_direct_base_trait() {
    let mut module = empty_module("pkg", true);
    module.classes = vec![
        class("pkg.Left", vec![]),
        class("pkg.Right", vec![]),
        class(
            "pkg.Child",
            vec!["pkg.Left".to_owned(), "pkg.Right".to_owned()],
        ),
    ];

    let tokens = Codegen::default()
        .modules_from_ir(SchemaIr {
            modules: vec![module],
        })
        .unwrap()
        .generate()
        .unwrap()
        .to_string();

    assert!(
        tokens.contains("trait ChildMethods : LeftMethods + RightMethods"),
        "ChildMethods must expose both direct base interfaces: {tokens}",
    );
}

/// A base that resolves to an enum is not a class newtype: no `<Enum>Methods` trait
/// exists and no `#[repr(transparent)]` upcast is sound, so malformed ancestry must be
/// rejected rather than silently weakened.
#[test]
fn enum_base_is_rejected_at_ir_validation() {
    let mut module = empty_module("pkg", true);
    module.enums = vec![EnumIr {
        name: "pkg.Color".to_owned(),
        kind: EnumKindIr::Enum,
        variants: vec![EnumVariantIr {
            py_name: "RED".to_owned(),
            value_repr: "1".to_owned(),
        }],
        aliases: vec![],
        docstring: None,
        is_flag: false,
        is_open: false,
    }];
    module.classes = vec![class("pkg.Widget", vec!["pkg.Color".to_owned()])];
    let ir = SchemaIr {
        modules: vec![module],
    };

    let error = Codegen::new(Config::default())
        .modules_from_ir(ir)
        .expect_err("an enum cannot satisfy a generated class-trait base");

    assert!(
        error
            .to_string()
            .contains("base 'pkg.Color' of class 'pkg.Widget' does not resolve to a class"),
        "unexpected error: {error}"
    );
}

#[test]
fn unsupported_flag_and_open_enums_are_rejected_in_external_ir() {
    for (is_flag, is_open) in [(true, false), (false, true), (true, true)] {
        let mut module = empty_module("pkg", true);
        module.enums.push(EnumIr {
            name: "pkg.Permission".to_owned(),
            kind: EnumKindIr::Enum,
            variants: vec![EnumVariantIr {
                py_name: "READ".to_owned(),
                value_repr: "1".to_owned(),
            }],
            aliases: vec![],
            docstring: None,
            is_flag,
            is_open,
        });

        let error = Codegen::default()
            .modules_from_ir(SchemaIr {
                modules: vec![module],
            })
            .expect_err("unsupported enum semantics must not be silently ignored");
        assert!(
            error.to_string().contains("unsupported enum semantics"),
            "unexpected error: {error}",
        );
    }
}

#[test]
fn cyclic_external_ir_inheritance_is_rejected() {
    let cases = [
        vec![class("pkg.A", vec!["pkg.A".to_owned()])],
        vec![
            class("pkg.A", vec!["pkg.B".to_owned()]),
            class("pkg.B", vec!["pkg.A".to_owned()]),
        ],
        vec![
            class("pkg.A", vec!["pkg.B".to_owned()]),
            class("pkg.B", vec!["pkg.C".to_owned()]),
            class("pkg.C", vec!["pkg.A".to_owned()]),
        ],
    ];

    for classes in cases {
        let mut module = empty_module("pkg", true);
        module.classes = classes;
        let error = Codegen::default()
            .modules_from_ir(SchemaIr {
                modules: vec![module],
            })
            .expect_err("inheritance cycles must be rejected before trait generation");
        assert!(
            error.to_string().contains("inheritance cycle"),
            "unexpected error: {error}",
        );
    }
}

/// A constructor declared with no parameters is malformed IR: the live path always
/// includes the receiver, and the downstream generator strips exactly one parameter as
/// the receiver. It must be rejected at the ingestion boundary with a clear error rather
/// than silently no-op'ing the strip and emitting a subtly wrong binding (and it must not
/// panic on `Vec::remove(0)` over an empty parameter list).
#[test]
fn empty_constructor_is_rejected() {
    let mut widget = class("pkg.Widget", vec![]);
    widget.methods = vec![FunctionIr {
        name: "pkg.Widget.__init__".to_owned(),
        kind: FunctionKindIr::Method {
            method_type: MethodKindIr::Constructor,
        },
        params: vec![],
        return_type: String::new(),
        docstring: None,
    }];
    let mut module = empty_module("pkg", true);
    module.classes = vec![widget];
    let ir = SchemaIr {
        modules: vec![module],
    };

    let result = Codegen::new(Config::default()).modules_from_ir(ir);
    assert!(
        result.is_err(),
        "a receiver-binding constructor with no parameters must be rejected, not silently accepted"
    );
}

/// An instance method declared with no parameters (missing its leading `self`) is the
/// same class of malformed IR as the empty constructor: the live path never produces it,
/// so it must be surfaced as an error rather than quietly rewritten to a static method.
#[test]
fn empty_instance_method_is_rejected() {
    let mut widget = class("pkg.Widget", vec![]);
    widget.methods = vec![FunctionIr {
        name: "pkg.Widget.do_thing".to_owned(),
        kind: FunctionKindIr::Method {
            method_type: MethodKindIr::Instance,
        },
        params: vec![],
        return_type: "int".to_owned(),
        docstring: None,
    }];
    let mut module = empty_module("pkg", true);
    module.classes = vec![widget];
    let ir = SchemaIr {
        modules: vec![module],
    };

    let result = Codegen::new(Config::default()).modules_from_ir(ir);
    assert!(
        result.is_err(),
        "an instance method with no `self` parameter must be rejected, not silently accepted"
    );
}

#[test]
fn receiver_binding_methods_reject_a_non_receiver_leading_name() {
    for (method_type, method_name) in [
        (MethodKindIr::Instance, "run"),
        (MethodKindIr::Constructor, "__init__"),
        (MethodKindIr::Callable, "__call__"),
    ] {
        let mut widget = class("pkg.Widget", vec![]);
        widget.methods = vec![FunctionIr {
            name: format!("pkg.Widget.{method_name}"),
            kind: FunctionKindIr::Method { method_type },
            params: vec![ParameterIr {
                name: "value".to_owned(),
                kind: ParameterKindIr::PositionalOrKeyword,
                annotation: "int".to_owned(),
                has_default: false,
            }],
            return_type: "int".to_owned(),
            docstring: None,
        }];
        let mut module = empty_module("pkg", true);
        module.classes = vec![widget];

        let error = Codegen::default()
            .modules_from_ir(SchemaIr {
                modules: vec![module],
            })
            .expect_err("receiver-binding methods must not strip an ordinary argument");

        assert!(
            error
                .to_string()
                .contains("leading receiver named 'self' or 'cls'"),
            "unexpected error for {method_type:?}: {error}",
        );
    }
}

#[test]
fn receiver_binding_methods_reject_a_non_positional_receiver() {
    for (method_type, method_name, parameter_kind) in [
        (
            MethodKindIr::Instance,
            "run",
            ParameterKindIr::VarPositional,
        ),
        (
            MethodKindIr::Constructor,
            "__init__",
            ParameterKindIr::KeywordOnly,
        ),
        (
            MethodKindIr::Callable,
            "__call__",
            ParameterKindIr::VarKeyword,
        ),
    ] {
        let mut widget = class("pkg.Widget", vec![]);
        widget.methods = vec![FunctionIr {
            name: format!("pkg.Widget.{method_name}"),
            kind: FunctionKindIr::Method { method_type },
            params: vec![ParameterIr {
                name: "self".to_owned(),
                kind: parameter_kind,
                annotation: String::new(),
                has_default: false,
            }],
            return_type: "int".to_owned(),
            docstring: None,
        }];
        let mut module = empty_module("pkg", true);
        module.classes = vec![widget];

        let error = Codegen::default()
            .modules_from_ir(SchemaIr {
                modules: vec![module],
            })
            .expect_err("receiver-binding methods require a positional receiver");

        assert!(
            error
                .to_string()
                .contains("receiver must be positional-only or positional-or-keyword"),
            "unexpected error for {method_type:?}/{parameter_kind:?}: {error}",
        );
    }
}

/// A static method legitimately has no receiver, so an empty parameter list is valid and
/// must still generate. This pins the boundary of the empty-receiver rejection so it does
/// not over-reach into non-receiver-binding kinds.
#[test]
fn empty_static_method_is_accepted() {
    let mut widget = class("pkg.Widget", vec![]);
    widget.methods = vec![FunctionIr {
        name: "pkg.Widget.make".to_owned(),
        kind: FunctionKindIr::Method {
            method_type: MethodKindIr::Static,
        },
        params: vec![],
        return_type: "int".to_owned(),
        docstring: None,
    }];
    let mut module = empty_module("pkg", true);
    module.classes = vec![widget];
    let ir = SchemaIr {
        modules: vec![module],
    };

    let generated = Codegen::new(Config::default())
        .modules_from_ir(ir)
        .unwrap()
        .generate();
    assert!(
        generated.is_ok(),
        "a parameterless static method is valid and must still generate"
    );
}

#[test]
fn explicit_static_method_keeps_parameter_named_self() {
    let mut widget = class("pkg.Widget", vec![]);
    widget.methods = vec![FunctionIr {
        name: "pkg.Widget.make".to_owned(),
        kind: FunctionKindIr::Method {
            method_type: MethodKindIr::Static,
        },
        params: vec![ParameterIr {
            name: "self".to_owned(),
            kind: ParameterKindIr::PositionalOrKeyword,
            annotation: "int".to_owned(),
            has_default: false,
        }],
        return_type: "int".to_owned(),
        docstring: None,
    }];
    let mut module = empty_module("pkg", true);
    module.classes = vec![widget];

    let tokens = Codegen::default()
        .modules_from_ir(SchemaIr {
            modules: vec![module],
        })
        .unwrap()
        .generate()
        .unwrap()
        .to_string();

    assert!(
        tokens.contains("pub fn make < 'py > (py : :: pyo3 :: marker :: Python < 'py > , p_self"),
        "an explicit static method must keep its legal 'self' parameter: {tokens}"
    );
    assert!(
        !tokens.contains("fn make < 'py > (& self"),
        "an explicit static method must not become an instance method: {tokens}"
    );
}

#[test]
fn class_method_ir_uses_the_bound_signature_without_a_receiver() {
    let mut widget = class("pkg.Widget", vec![]);
    widget.methods = vec![FunctionIr {
        name: "pkg.Widget.build".to_owned(),
        kind: FunctionKindIr::Method {
            method_type: MethodKindIr::Class,
        },
        params: vec![ParameterIr {
            name: "value".to_owned(),
            kind: ParameterKindIr::PositionalOrKeyword,
            annotation: "int".to_owned(),
            has_default: false,
        }],
        return_type: "int".to_owned(),
        docstring: None,
    }];
    let mut module = empty_module("pkg", true);
    module.classes = vec![widget];

    let tokens = Codegen::default()
        .modules_from_ir(SchemaIr {
            modules: vec![module],
        })
        .unwrap()
        .generate()
        .unwrap()
        .to_string();

    assert!(
        tokens.contains("pub fn build < 'py > (py : :: pyo3 :: marker :: Python < 'py > , p_value"),
        "the first declared class-method argument must remain explicit: {tokens}",
    );
    assert!(
        !tokens.contains("fn build < 'py > (& self"),
        "class methods are associated functions over an already-bound Python class: {tokens}",
    );
}

#[test]
fn class_method_ir_preserves_receiver_shaped_bound_parameters() {
    for parameter_name in ["cls", "self"] {
        let mut widget = class("pkg.Widget", vec![]);
        widget.methods = vec![FunctionIr {
            name: "pkg.Widget.build".to_owned(),
            kind: FunctionKindIr::Method {
                method_type: MethodKindIr::Class,
            },
            params: vec![ParameterIr {
                name: parameter_name.to_owned(),
                kind: ParameterKindIr::PositionalOrKeyword,
                annotation: String::new(),
                has_default: false,
            }],
            return_type: "int".to_owned(),
            docstring: None,
        }];
        let mut module = empty_module("pkg", true);
        module.classes = vec![widget];

        let tokens = Codegen::default()
            .modules_from_ir(SchemaIr {
                modules: vec![module],
            })
            .unwrap()
            .generate()
            .unwrap()
            .to_string();

        assert!(
            tokens.contains(&format!("p_{parameter_name}")),
            "bound class-method parameter '{parameter_name}' must remain explicit: {tokens}",
        );
        assert!(
            !tokens.contains("fn build < 'py > (& self"),
            "a receiver-shaped bound argument must not turn the class method into an instance method: {tokens}",
        );
    }
}

#[test]
fn empty_external_ir_parameter_name_is_rejected() {
    let mut module = empty_module("pkg", false);
    module.functions = vec![FunctionIr {
        name: "pkg.run".to_owned(),
        kind: FunctionKindIr::Function,
        params: vec![ParameterIr {
            name: String::new(),
            kind: ParameterKindIr::PositionalOrKeyword,
            annotation: "int".to_owned(),
            has_default: false,
        }],
        return_type: String::new(),
        docstring: None,
    }];

    let error = Codegen::default()
        .modules_from_ir(SchemaIr {
            modules: vec![module],
        })
        .expect_err("empty parameter names must fail before identifier lowering");

    assert!(error
        .to_string()
        .contains("parameter name must be non-empty"));
}

#[test]
fn duplicate_external_ir_parameters_are_rejected() {
    let mut module = empty_module("pkg", false);
    module.functions = vec![FunctionIr {
        name: "pkg.run".to_owned(),
        kind: FunctionKindIr::Function,
        params: [
            ParameterKindIr::PositionalOnly,
            ParameterKindIr::PositionalOrKeyword,
        ]
        .into_iter()
        .map(|kind| ParameterIr {
            name: "value".to_owned(),
            kind,
            annotation: "int".to_owned(),
            has_default: false,
        })
        .collect(),
        return_type: String::new(),
        docstring: None,
    }];

    let error = Codegen::default()
        .modules_from_ir(SchemaIr {
            modules: vec![module],
        })
        .expect_err("duplicate parameter names must not reach Rust generation");

    assert!(error.to_string().contains("duplicate parameter 'value'"));
}

#[test]
fn canonically_equivalent_parameter_names_are_rejected() {
    let mut module = empty_module("pkg", false);
    module.functions = vec![FunctionIr {
        name: "pkg.run".to_owned(),
        kind: FunctionKindIr::Function,
        params: ["é", "e\u{301}"]
            .into_iter()
            .map(|name| ParameterIr {
                name: name.to_owned(),
                kind: ParameterKindIr::PositionalOrKeyword,
                annotation: "int".to_owned(),
                has_default: false,
            })
            .collect(),
        return_type: "int".to_owned(),
        docstring: None,
    }];

    let error = Codegen::default()
        .modules_from_ir(SchemaIr {
            modules: vec![module],
        })
        .expect_err("Rust normalizes identifiers to NFC before binding parameters");

    assert!(
        error.to_string().contains("colliding Rust parameter name"),
        "unexpected error: {error}"
    );
}

#[test]
fn invalid_external_ir_parameter_kind_order_is_rejected() {
    let mut module = empty_module("pkg", false);
    module.functions = vec![FunctionIr {
        name: "pkg.run".to_owned(),
        kind: FunctionKindIr::Function,
        params: [
            ("kwargs", ParameterKindIr::VarKeyword),
            ("value", ParameterKindIr::PositionalOrKeyword),
        ]
        .into_iter()
        .map(|(name, kind)| ParameterIr {
            name: name.to_owned(),
            kind,
            annotation: String::new(),
            has_default: false,
        })
        .collect(),
        return_type: String::new(),
        docstring: None,
    }];

    let error = Codegen::default()
        .modules_from_ir(SchemaIr {
            modules: vec![module],
        })
        .expect_err("parameter kinds must follow Python signature ordering");

    assert!(error.to_string().contains("invalid parameter kind order"));
}

#[test]
fn duplicate_external_ir_variadic_kinds_are_rejected() {
    let mut module = empty_module("pkg", false);
    module.functions = vec![FunctionIr {
        name: "pkg.run".to_owned(),
        kind: FunctionKindIr::Function,
        params: ["args", "more"]
            .into_iter()
            .map(|name| ParameterIr {
                name: name.to_owned(),
                kind: ParameterKindIr::VarPositional,
                annotation: String::new(),
                has_default: false,
            })
            .collect(),
        return_type: String::new(),
        docstring: None,
    }];

    let error = Codegen::default()
        .modules_from_ir(SchemaIr {
            modules: vec![module],
        })
        .expect_err("multiple variadic positional parameters must be rejected");

    assert!(error
        .to_string()
        .contains("multiple variadic positional parameters"));
}

#[test]
fn remaining_external_ir_parameter_grammar_errors_are_rejected() {
    let parameter = |name: &str, kind, has_default| ParameterIr {
        name: name.to_owned(),
        kind,
        annotation: String::new(),
        has_default,
    };
    let cases = [
        (
            vec![
                parameter("kwargs", ParameterKindIr::VarKeyword, false),
                parameter("more", ParameterKindIr::VarKeyword, false),
            ],
            "multiple variadic keyword parameters",
        ),
        (
            vec![parameter("args", ParameterKindIr::VarPositional, true)],
            "variadic parameter 'args' cannot have a default",
        ),
        (
            vec![parameter("kwargs", ParameterKindIr::VarKeyword, true)],
            "variadic parameter 'kwargs' cannot have a default",
        ),
        (
            vec![
                parameter("first", ParameterKindIr::PositionalOrKeyword, true),
                parameter("second", ParameterKindIr::PositionalOrKeyword, false),
            ],
            "required positional parameter 'second' follows a defaulted parameter",
        ),
        (
            vec![parameter(
                "not-valid",
                ParameterKindIr::PositionalOrKeyword,
                false,
            )],
            "parameter 'not-valid' cannot be represented as a Rust identifier",
        ),
    ];

    for (params, expected) in cases {
        let mut module = empty_module("pkg", false);
        module.functions = vec![FunctionIr {
            name: "pkg.run".to_owned(),
            kind: FunctionKindIr::Function,
            params,
            return_type: String::new(),
            docstring: None,
        }];

        let error = Codegen::default()
            .modules_from_ir(SchemaIr {
                modules: vec![module],
            })
            .expect_err("malformed parameter grammar must be rejected");
        assert!(
            error.to_string().contains(expected),
            "expected '{expected}', got: {error}"
        );
    }
}

#[test]
fn empty_and_duplicate_external_ir_prelude_names_are_rejected() {
    for prelude in [vec![String::new()], vec!["Widget".to_owned(); 2]] {
        let mut module = empty_module("pkg", false);
        module.prelude = prelude;
        let error = Codegen::default()
            .modules_from_ir(SchemaIr {
                modules: vec![module],
            })
            .expect_err("malformed prelude names must fail before identifier lowering");
        assert!(error.to_string().contains("prelude"), "{error}");
    }
}

#[test]
fn unresolved_external_ir_prelude_target_is_rejected() {
    let mut module = empty_module("pkg", false);
    module.prelude = vec!["Missing".to_owned()];

    let error = Codegen::default()
        .modules_from_ir(SchemaIr {
            modules: vec![module],
        })
        .expect_err("unknown prelude targets must not be silently omitted");

    assert!(
        error
            .to_string()
            .contains("prelude target 'pkg.Missing' does not resolve"),
        "unexpected error: {error}"
    );
}

#[test]
fn disabled_external_ir_prelude_target_is_rejected() {
    let mut module = empty_module("pkg", false);
    module.classes = vec![class("pkg.Widget", vec![])];
    module.prelude = vec!["Widget".to_owned()];

    let error = Codegen::new(Config::builder().generate_classes(false).build())
        .modules_from_ir(SchemaIr {
            modules: vec![module],
        })
        .expect_err("disabled prelude targets must not be silently omitted");

    assert!(
        error
            .to_string()
            .contains("prelude target 'pkg.Widget' is a class disabled"),
        "unexpected error: {error}"
    );
}

#[test]
fn non_traversed_submodule_preludes_do_not_reject_ignored_descendants() {
    let grandchild = empty_module("pkg.child.grand", false);
    let mut child = empty_module("pkg.child", true);
    child.prelude = vec!["grand".to_owned()];
    child.submodules = vec![grandchild];
    let mut root = empty_module("pkg", true);
    root.submodules = vec![child];

    let generated = Codegen::new(Config::builder().traverse_submodules(false).build())
        .modules_from_ir(SchemaIr {
            modules: vec![root],
        })
        .expect("ignored submodule preludes must not reject an otherwise valid schema")
        .generate()
        .unwrap()
        .to_string();

    assert!(!generated.contains("mod child"), "{generated}");
}

#[test]
fn external_ir_finalize_diagnostics_reach_generation_report() {
    let mut module = empty_module("pkg", false);
    module.functions = vec![FunctionIr {
        name: "pkg.run".to_owned(),
        kind: FunctionKindIr::Function,
        params: vec![ParameterIr {
            name: "self".to_owned(),
            kind: ParameterKindIr::PositionalOrKeyword,
            annotation: String::new(),
            has_default: false,
        }],
        return_type: String::new(),
        docstring: None,
    }];

    let generated = Codegen::default()
        .modules_from_ir(SchemaIr {
            modules: vec![module],
        })
        .unwrap()
        .generate_with_report()
        .unwrap();

    assert!(generated.report.diagnostics.iter().any(|diagnostic| {
        diagnostic.code == "function_self_parameter_renamed"
            && diagnostic.path.as_deref() == Some("pkg.run")
    }));
}

/// An empty item name (here an empty class name) would panic inside `Path::name()`
/// (`segments.last().unwrap()`) during generation. It must instead be rejected at the
/// ingestion boundary with a clear error.
#[test]
fn empty_class_name_is_rejected() {
    let mut module = empty_module("pkg", true);
    module.classes = vec![class("", vec![])];
    let ir = SchemaIr {
        modules: vec![module],
    };

    let result = Codegen::new(Config::default()).modules_from_ir(ir);
    assert!(
        result.is_err(),
        "an empty class name must be rejected at ingestion, not panic in generation"
    );
}

/// An empty enum name is the same panic class as an empty class name and must likewise be
/// rejected at ingestion.
#[test]
fn empty_enum_name_is_rejected() {
    let mut module = empty_module("pkg", true);
    module.enums = vec![EnumIr {
        name: String::new(),
        kind: EnumKindIr::Enum,
        variants: vec![EnumVariantIr {
            py_name: "RED".to_owned(),
            value_repr: "1".to_owned(),
        }],
        aliases: vec![],
        docstring: None,
        is_flag: false,
        is_open: false,
    }];
    let ir = SchemaIr {
        modules: vec![module],
    };

    let result = Codegen::new(Config::default()).modules_from_ir(ir);
    assert!(
        result.is_err(),
        "an empty enum name must be rejected at ingestion, not panic in generation"
    );
}

/// A property with a distinct `setter_type` must type the generated setter's parameter
/// from that type, not from the getter type.
#[test]
fn setter_type_is_honored() {
    let mut widget = class("pkg.Widget", vec![]);
    widget.properties = vec![PropertyIr {
        name: "label".to_owned(),
        py_type: "int".to_owned(),
        setter_type: Some("str".to_owned()),
        readonly: false,
        docstring: None,
        setter_docstring: None,
    }];
    let mut module = empty_module("pkg", true);
    module.classes = vec![widget];
    let ir = SchemaIr {
        modules: vec![module],
    };

    let tokens = Codegen::new(Config::default())
        .modules_from_ir(ir)
        .unwrap()
        .generate()
        .unwrap()
        .to_string();

    assert!(
        tokens.contains("p_value : & str"),
        "the setter parameter must use `setter_type` (`str`), not the getter type: {tokens}"
    );
}

/// A `*args`/`**kwargs` IR parameter must lower to the same synthetic tuple/dict type
/// the live path forces by kind, regardless of the supplied annotation string.
#[test]
fn var_args_ir_matches_live_forced_types() {
    let cfg = Config::builder()
        .generate_provenance(false)
        .generate_preludes(false)
        .build();

    pyo3::Python::initialize();
    let live_codegen = pyo3::Python::attach(|py| {
        let module = pyo3::types::PyModule::from_code(
            py,
            cstr("def f(*args, **kwargs):\n    return None\n").as_c_str(),
            cstr("vmod/__init__.py").as_c_str(),
            cstr("vmod").as_c_str(),
        )
        .unwrap();
        Codegen::new(cfg.clone()).module(&module).unwrap()
    });
    let live_tokens = live_codegen.generate().unwrap().to_string();

    // The IR omits the variadic annotations entirely; the kind alone must drive the
    // type, matching the live path.
    let ir = SchemaIr {
        modules: vec![ModuleIr {
            functions: vec![FunctionIr {
                name: "vmod.f".to_owned(),
                kind: FunctionKindIr::Function,
                params: vec![
                    ParameterIr {
                        name: "args".to_owned(),
                        kind: ParameterKindIr::VarPositional,
                        annotation: String::new(),
                        has_default: false,
                    },
                    ParameterIr {
                        name: "kwargs".to_owned(),
                        kind: ParameterKindIr::VarKeyword,
                        annotation: String::new(),
                        has_default: false,
                    },
                ],
                return_type: "None".to_owned(),
                docstring: None,
            }],
            ..empty_module("vmod", false)
        }],
    };
    let ir_tokens = Codegen::new(cfg)
        .modules_from_ir(ir)
        .unwrap()
        .generate()
        .unwrap()
        .to_string();

    // The synthetic `**kwargs` param must still MATERIALIZE to a real dict
    // (`PyDict::new(py)`), NOT receive the Optional-preserving `.transpose()` treatment
    // that genuine `Optional[dict]` params now get — its call path forwards a plain dict.
    assert!(
        ir_tokens.contains("PyDict :: new (py)"),
        "**kwargs must still materialize to a PyDict, got: {ir_tokens}"
    );

    assert_eq!(
        live_tokens, ir_tokens,
        "variadic IR params must produce the same forced tuple/dict types as the live path"
    );
}

/// A class-free module that uses a `Collection[...]` type must still emit the
/// `PyCollection` wrapper it lowers to (otherwise the reference is undefined).
#[test]
fn collection_without_class_emits_wrapper() {
    let mut module = empty_module("m", false);
    module.functions.push(FunctionIr {
        name: "m.f".to_owned(),
        kind: FunctionKindIr::Function,
        params: vec![],
        return_type: "Collection[int]".to_owned(),
        docstring: None,
    });
    let ir = SchemaIr {
        modules: vec![module],
    };

    let tokens = Codegen::new(Config::default())
        .modules_from_ir(ir)
        .unwrap()
        .generate()
        .unwrap()
        .to_string();

    assert!(
        tokens.contains("struct PyCollection"),
        "the `PyCollection` wrapper must be defined when a collection type is used \
         even without any class: {tokens}"
    );
}

/// A bare (non-dotted) module-level function name must be rejected with an error
/// rather than panicking at generation on the missing parent module.
#[test]
fn bare_module_function_name_is_rejected() {
    let mut module = empty_module("m", false);
    module.functions.push(FunctionIr {
        // Missing the `m.` prefix — a contract violation that used to panic.
        name: "justfoo".to_owned(),
        kind: FunctionKindIr::Function,
        params: vec![],
        return_type: "int".to_owned(),
        docstring: None,
    });
    let ir = SchemaIr {
        modules: vec![module],
    };

    let result = Codegen::new(Config::default()).modules_from_ir(ir);
    assert!(
        result.is_err(),
        "a bare module-level function name must be rejected, not panic"
    );
}

/// FREEZE GUARD — a representative external-IR schema (a module with a class that has a
/// base class, an instance method, and a property; a standalone enum; and a free
/// function) must generate all of the load-bearing binding shapes callers
/// depend on. This locks the external-IR → Rust codegen contract so accidental drift is
/// caught here before a downstream regeneration inherits it. It is intentionally
/// deterministic (no live introspection, no interpreter) and asserts on the emitted
/// token text rather than exact formatting.
#[test]
fn external_ir_codegen_contract_is_frozen() {
    // Base class (root) so the derived class exercises the supertrait/ancestor path.
    let base = class("pkg.Base", vec![]);

    // Derived class with a base, one instance method, and one property.
    let mut widget = class("pkg.Widget", vec!["pkg.Base".to_owned()]);
    widget.methods = vec![FunctionIr {
        name: "pkg.Widget.compute".to_owned(),
        kind: FunctionKindIr::Method {
            method_type: MethodKindIr::Instance,
        },
        params: vec![
            // Leading receiver, stripped by the same logic as the live path.
            ParameterIr {
                name: "self".to_owned(),
                kind: ParameterKindIr::PositionalOrKeyword,
                annotation: String::new(),
                has_default: false,
            },
            ParameterIr {
                name: "factor".to_owned(),
                kind: ParameterKindIr::PositionalOrKeyword,
                annotation: "int".to_owned(),
                has_default: false,
            },
        ],
        return_type: "int".to_owned(),
        docstring: None,
    }];
    widget.properties = vec![PropertyIr {
        name: "label".to_owned(),
        py_type: "str".to_owned(),
        setter_type: None,
        readonly: true,
        docstring: None,
        setter_docstring: None,
    }];

    let mut module = empty_module("pkg", true);
    module.classes = vec![base, widget];
    module.enums = vec![EnumIr {
        name: "pkg.Mode".to_owned(),
        kind: EnumKindIr::Enum,
        variants: vec![
            EnumVariantIr {
                py_name: "FAST".to_owned(),
                value_repr: "1".to_owned(),
            },
            EnumVariantIr {
                py_name: "SLOW".to_owned(),
                value_repr: "2".to_owned(),
            },
        ],
        aliases: vec![],
        docstring: None,
        is_flag: false,
        is_open: false,
    }];
    module.functions = vec![FunctionIr {
        name: "pkg.helper".to_owned(),
        kind: FunctionKindIr::Function,
        params: vec![ParameterIr {
            name: "value".to_owned(),
            kind: ParameterKindIr::PositionalOrKeyword,
            annotation: "int".to_owned(),
            has_default: false,
        }],
        return_type: "int".to_owned(),
        docstring: None,
    }];

    let ir = SchemaIr {
        modules: vec![module],
    };

    let tokens = Codegen::new(Config::default())
        .modules_from_ir(ir)
        .unwrap()
        .generate()
        .unwrap()
        .to_string();

    // Class newtypes.
    assert!(
        tokens.contains("pub struct Base"),
        "missing base class newtype `Base`: {tokens}"
    );
    assert!(
        tokens.contains("pub struct Widget"),
        "missing derived class newtype `Widget`: {tokens}"
    );
    // The derived class carries its base's methods-trait bound / impl.
    assert!(
        tokens.contains("BaseMethods for Widget"),
        "missing base-class methods impl (`BaseMethods for Widget`): {tokens}"
    );
    // The instance method survives as a trait method on the class.
    assert!(
        tokens.contains("fn compute"),
        "missing instance method `compute`: {tokens}"
    );
    // The read-only property surfaces as a getter.
    assert!(
        tokens.contains("fn label") || tokens.contains("fn get_label"),
        "missing property getter for `label`: {tokens}"
    );
    // The enum is mirrored.
    assert!(
        tokens.contains("pub enum Mode"),
        "missing enum `Mode`: {tokens}"
    );
    assert!(
        tokens.contains("FAST") && tokens.contains("SLOW"),
        "missing enum variants: {tokens}"
    );
    // The free function is emitted.
    assert!(
        tokens.contains("fn helper"),
        "missing free function `helper`: {tokens}"
    );
    // The synthetic universal-base machinery (emitted once when any class exists) carries
    // the generic `PyCollection` wrapper the external-IR path lowers collection types to.
    assert!(
        tokens.contains("struct PyCollection"),
        "missing generic `PyCollection` wrapper emitted with the root trait: {tokens}"
    );
}

/// IP-address annotations lower to Rust std-net types, not to the catch-all PyAny.
/// Pinned because `ipaddress.IPv4Address` / `ipaddress.IPv6Address` used to fall through
/// to `Other(...)` → `Bound<PyAny>` before the IpV4Addr / IpV6Addr variants were wired.
///
/// Return position (owned/extraction direction) lowers to the shared `::std::net::IpAddr`,
/// not the family-specific `Ipv4Addr`/`Ipv6Addr` structs: pyo3 0.29 only implements
/// `FromPyObject` for the combined `IpAddr` enum, so a bare `Ipv4Addr`/`Ipv6Addr` return
/// type would fail to compile. Parameter position (borrowed/into-python direction) keeps
/// the precise `Ipv4Addr`/`Ipv6Addr` type, since `IntoPyObject` IS implemented for both.
#[test]
fn ip_address_annotations_lower_to_std_net_types() {
    let mut module = empty_module("m", false);
    module.functions.push(FunctionIr {
        name: "m.get_v4".to_owned(),
        kind: FunctionKindIr::Function,
        params: vec![],
        return_type: "ipaddress.IPv4Address".to_owned(),
        docstring: None,
    });
    module.functions.push(FunctionIr {
        name: "m.get_v6".to_owned(),
        kind: FunctionKindIr::Function,
        params: vec![],
        return_type: "ipaddress.IPv6Address".to_owned(),
        docstring: None,
    });
    module.functions.push(FunctionIr {
        name: "m.take_v4".to_owned(),
        kind: FunctionKindIr::Function,
        params: vec![ParameterIr {
            name: "addr".to_owned(),
            kind: ParameterKindIr::PositionalOrKeyword,
            annotation: "ipaddress.IPv4Address".to_owned(),
            has_default: false,
        }],
        return_type: "None".to_owned(),
        docstring: None,
    });
    module.functions.push(FunctionIr {
        name: "m.take_v6".to_owned(),
        kind: FunctionKindIr::Function,
        params: vec![ParameterIr {
            name: "addr".to_owned(),
            kind: ParameterKindIr::PositionalOrKeyword,
            annotation: "ipaddress.IPv6Address".to_owned(),
            has_default: false,
        }],
        return_type: "None".to_owned(),
        docstring: None,
    });
    let ir = SchemaIr {
        modules: vec![module],
    };

    let tokens = Codegen::new(Config::default())
        .modules_from_ir(ir)
        .unwrap()
        .generate()
        .unwrap()
        .to_string();

    assert!(
        tokens.contains("IpAddr"),
        "ipaddress.IPv4Address / IPv6Address return position must lower to \
         ::std::net::IpAddr (FromPyObject only exists for the combined enum), not PyAny: {tokens}"
    );
    assert!(
        tokens.contains("Ipv4Addr"),
        "ipaddress.IPv4Address parameter position must lower to ::std::net::Ipv4Addr: {tokens}"
    );
    assert!(
        tokens.contains("Ipv6Addr"),
        "ipaddress.IPv6Address parameter position must lower to ::std::net::Ipv6Addr: {tokens}"
    );
}

/// A `dict` annotation whose key type is not Rust-Hashable (e.g. `frozenset`)
/// must NOT emit a `HashMap` — that would fail to compile because `frozenset` /
/// `PyFrozenSet` does not implement `Hash` + `Eq`. It must fall back to the untyped
/// `Bound<PyDict>` form instead.
#[test]
fn dict_with_unhashable_key_falls_back_to_untyped_py_dict() {
    let mut module = empty_module("m", false);
    module.functions.push(FunctionIr {
        name: "m.get_dict".to_owned(),
        kind: FunctionKindIr::Function,
        params: vec![],
        return_type: "dict[frozenset, int]".to_owned(),
        docstring: None,
    });
    let ir = SchemaIr {
        modules: vec![module],
    };

    let tokens = Codegen::new(Config::default())
        .modules_from_ir(ir)
        .unwrap()
        .generate()
        .unwrap()
        .to_string();

    assert!(
        !tokens.contains("HashMap"),
        "dict[frozenset, int] must not emit HashMap (frozenset is not Hash): {tokens}"
    );
    assert!(
        tokens.contains("PyDict"),
        "dict[frozenset, int] must fall back to Bound<PyDict>, not disappear: {tokens}"
    );
}

/// Positive control: a `dict` whose key type IS Rust-Hashable (`str` -> `String`)
/// must emit the typed `HashMap` form. Pairs with the negative case above so a
/// regression that over-restricts `is_hashable` (dropping a genuinely hashable key)
/// would be caught too.
#[test]
fn dict_with_hashable_key_emits_typed_hash_map() {
    let mut module = empty_module("m", false);
    module.functions.push(FunctionIr {
        name: "m.get_dict".to_owned(),
        kind: FunctionKindIr::Function,
        params: vec![],
        return_type: "dict[str, int]".to_owned(),
        docstring: None,
    });
    let ir = SchemaIr {
        modules: vec![module],
    };

    let tokens = Codegen::new(Config::default())
        .modules_from_ir(ir)
        .unwrap()
        .generate()
        .unwrap()
        .to_string();

    assert!(
        tokens.contains("HashMap"),
        "dict[str, int] must emit a typed HashMap (str/int are Hash+Eq): {tokens}"
    );
}

/// A malformed `dict[int]` annotation (one type argument instead of two) must
/// return an `Err` from the generation pipeline rather than silently emitting a binding
/// with unknown key/value types (or panicking on an out-of-bounds index). This pins the
/// boundary: valid two-argument dict annotations continue to work; a one-argument dict
/// is structurally malformed and must be rejected.
#[test]
fn malformed_dict_annotation_with_one_arg_returns_err() {
    let mut module = empty_module("m", false);
    module.functions.push(FunctionIr {
        name: "m.bad".to_owned(),
        kind: FunctionKindIr::Function,
        params: vec![],
        return_type: "dict[int]".to_owned(),
        docstring: None,
    });
    let ir = SchemaIr {
        modules: vec![module],
    };

    // The malformed annotation must surface as Err somewhere in the pipeline (it is
    // caught while building the model from IR) rather than silently emitting a binding
    // with unknown types.
    let result = Codegen::new(Config::default())
        .modules_from_ir(ir)
        .and_then(|codegen| codegen.generate());
    assert!(
        result.is_err(),
        "a malformed dict[int] annotation (missing value type) must surface as Err, \
         not silently emit a binding with unknown types"
    );
}

/// Generate a single free function `m.f(x: <annotation>)` and return its token string.
fn tokens_for_param_annotation(annotation: &str) -> String {
    let mut module = empty_module("m", false);
    module.functions.push(FunctionIr {
        name: "m.f".to_owned(),
        kind: FunctionKindIr::Function,
        params: vec![ParameterIr {
            name: "x".to_owned(),
            kind: ParameterKindIr::PositionalOrKeyword,
            annotation: annotation.to_owned(),
            has_default: false,
        }],
        return_type: "None".to_owned(),
        docstring: None,
    });
    Codegen::new(Config::default())
        .modules_from_ir(SchemaIr {
            modules: vec![module],
        })
        .unwrap()
        .generate()
        .unwrap()
        .to_string()
}

/// An `Optional[dict[str, Any]]` parameter must forward a caller `None` as Python
/// `None`, not materialize it into an empty `{}`. The generated preprocessing must keep
/// the `Option` wrapper (`.transpose()`) rather than the old `if let Some .. else
/// PyDict::new(py)` collapse that turned every `None` into an empty dict.
#[test]
fn optional_dict_param_preserves_none() {
    let tokens = tokens_for_param_annotation("dict[str, Any] | None");
    assert!(
        tokens.contains("transpose"),
        "Optional[dict] must keep the Option (via `.transpose()`), got: {tokens}"
    );
    assert!(
        !tokens.contains("PyDict :: new (py)"),
        "Optional[dict] must NOT collapse a caller `None` into an empty `{{}}`: {tokens}"
    );
}

/// A variadic `tuple[X, ...]` parameter is forwarded to a tuple-strict Python
/// callee, so it must be preconverted into a `PyTuple` (not passed as a list, which would
/// raise `TypeError`).
#[test]
fn variadic_tuple_param_is_preconverted_to_py_tuple() {
    let tokens = tokens_for_param_annotation("tuple[int, ...]");
    assert!(
        tokens.contains("PyTuple :: new (py , p_x)"),
        "tuple[X, ...] must be preconverted into a PyTuple: {tokens}"
    );
}

/// A class and sibling submodule cannot occupy the same Python/Rust symbol. External IR
/// is authoritative input, so silently dropping either definition would corrupt it.
#[test]
fn class_vs_submodule_name_clash_is_rejected() {
    let mut root = empty_module("pkg", true);
    root.classes = vec![class("pkg.Foo", vec![])];
    let mut sub = empty_module("pkg.Foo", true);
    sub.functions.push(FunctionIr {
        name: "pkg.Foo.bar".to_owned(),
        kind: FunctionKindIr::Function,
        params: vec![],
        return_type: "int".to_owned(),
        docstring: None,
    });
    root.submodules = vec![sub];
    let ir = SchemaIr {
        modules: vec![root],
    };

    let error = Codegen::new(Config::default())
        .modules_from_ir(ir)
        .expect_err("class/submodule collisions must fail IR validation");

    assert!(
        error.to_string().contains("collision") && error.to_string().contains("pkg.Foo"),
        "unexpected error: {error}",
    );
}

/// A class whose Python name requires sanitization (`Self` -> `s_Self`) that is used
/// as a base class must have its `<Base>Methods` supertrait and upcast references resolve
/// to the SANITIZED name, not the raw Python name (which would be a dangling reference,
/// E0405/E0412). Definition and reference sites must stay in lock-step.
#[test]
fn sanitized_class_name_is_applied_at_reference_sites() {
    let mut module = empty_module("pkg", true);
    module.classes = vec![
        class("pkg.Self", vec![]),
        class("pkg.Child", vec!["pkg.Self".to_owned()]),
    ];
    let ir = SchemaIr {
        modules: vec![module],
    };

    let tokens = Codegen::new(Config::default())
        .modules_from_ir(ir)
        .unwrap()
        .generate()
        .unwrap()
        .to_string();

    // The trait defined for the sanitized base is `s_SelfMethods`; the child's supertrait
    // and ancestor impl must reference that exact name.
    assert!(
        tokens.contains("ChildMethods : s_SelfMethods"),
        "the child's supertrait must reference the sanitized `s_SelfMethods`: {tokens}"
    );
    assert!(
        tokens.contains("impl s_SelfMethods for Child"),
        "the ancestor impl must reference the sanitized `s_SelfMethods`: {tokens}"
    );
    // No dangling reference to a bare `SelfMethods` / `Self` newtype must survive.
    assert!(
        !tokens.contains("AsRef < Self >"),
        "the upcast must target the sanitized newtype `s_Self`, not a dangling `Self`: {tokens}"
    );
}

/// A parameter literally named `_` must be RETAINED (under a synthetic name) so it
/// occupies its real positional slot; dropping it shifts every following parameter's index
/// and breaks positional call arity.
#[test]
fn underscore_param_is_retained_to_preserve_arity() {
    let mut module = empty_module("m", false);
    module.functions.push(FunctionIr {
        name: "m.f".to_owned(),
        kind: FunctionKindIr::Function,
        params: vec![
            ParameterIr {
                name: "_".to_owned(),
                kind: ParameterKindIr::PositionalOrKeyword,
                annotation: "int".to_owned(),
                has_default: false,
            },
            ParameterIr {
                name: "real".to_owned(),
                kind: ParameterKindIr::PositionalOrKeyword,
                annotation: "int".to_owned(),
                has_default: false,
            },
        ],
        return_type: "None".to_owned(),
        docstring: None,
    });
    let ir = SchemaIr {
        modules: vec![module],
    };

    let tokens = Codegen::new(Config::default())
        .modules_from_ir(ir)
        .unwrap()
        .generate()
        .unwrap()
        .to_string();

    // Both parameters must survive, in order: the `_` param under a synthetic name and the
    // real one after it (two positional arguments forwarded to Python).
    assert!(
        tokens.contains("p__arg0") && tokens.contains("p_real"),
        "the `_` param must be retained (synthetic name) alongside `real`: {tokens}"
    );
    // The forwarded positional argument tuple must carry both values.
    assert!(
        tokens.contains("into_bound_py_any (p__arg0")
            && tokens.contains("into_bound_py_any (p_real"),
        "both parameters must be forwarded as positional arguments: {tokens}"
    );
}

/// A `_` parameter's synthetic name must not collide with a real parameter literally
/// named like the synthetic (`_arg0`). Without the collision guard both would lower to
/// `p__arg0` in the same signature → E0415; the synthetic must be bumped instead.
#[test]
fn underscore_param_synthetic_name_avoids_real_param_collision() {
    let mut module = empty_module("m", false);
    module.functions.push(FunctionIr {
        name: "m.f".to_owned(),
        kind: FunctionKindIr::Function,
        params: vec![
            ParameterIr {
                name: "_".to_owned(),
                kind: ParameterKindIr::PositionalOrKeyword,
                annotation: "int".to_owned(),
                has_default: false,
            },
            ParameterIr {
                name: "_arg0".to_owned(),
                kind: ParameterKindIr::PositionalOrKeyword,
                annotation: "int".to_owned(),
                has_default: false,
            },
        ],
        return_type: "None".to_owned(),
        docstring: None,
    });
    let ir = SchemaIr {
        modules: vec![module],
    };

    let tokens = Codegen::new(Config::default())
        .modules_from_ir(ir)
        .unwrap()
        .generate()
        .unwrap()
        .to_string();

    // The real `_arg0` keeps `p__arg0`; the `_` param's synthetic name is bumped to
    // `_arg0_` (→ `p__arg0_`) so the two never share a binding. Without the guard the
    // synthetic would also be `p__arg0` and this bumped form would never appear.
    assert!(
        tokens.contains("p__arg0_"),
        "the `_` synthetic name must be bumped away from the real `_arg0`: {tokens}"
    );
}

/// A Python static method whose name collides with the generated inherent class API must
/// remain callable under a deterministic Rust alias instead of disappearing.
#[test]
fn static_method_colliding_with_inherent_api_is_renamed() {
    let mut widget = class("pkg.Widget", vec![]);
    widget.methods = vec![FunctionIr {
        name: "pkg.Widget.bind".to_owned(),
        kind: FunctionKindIr::Method {
            method_type: MethodKindIr::Static,
        },
        params: vec![ParameterIr {
            name: "x".to_owned(),
            kind: ParameterKindIr::PositionalOrKeyword,
            annotation: "int".to_owned(),
            has_default: false,
        }],
        return_type: "int".to_owned(),
        docstring: None,
    }];
    let mut module = empty_module("pkg", true);
    module.classes = vec![widget];
    let ir = SchemaIr {
        modules: vec![module],
    };

    let tokens = Codegen::new(Config::default())
        .modules_from_ir(ir)
        .unwrap()
        .generate()
        .unwrap()
        .to_string();

    assert!(
        tokens.contains("pub fn py_bind") && tokens.contains("intern ! (py , \"bind\")"),
        "a static method named `bind` must be emitted as `py_bind`: {tokens}"
    );
}

#[test]
fn static_method_named_repr_is_generated() {
    let mut widget = class("pkg.Widget", vec![]);
    widget.methods = vec![FunctionIr {
        name: "pkg.Widget.repr".to_owned(),
        kind: FunctionKindIr::Method {
            method_type: MethodKindIr::Static,
        },
        params: vec![],
        return_type: "str".to_owned(),
        docstring: None,
    }];
    let mut module = empty_module("pkg", true);
    module.classes = vec![widget];

    let tokens = Codegen::default()
        .modules_from_ir(SchemaIr {
            modules: vec![module],
        })
        .unwrap()
        .generate()
        .unwrap()
        .to_string();

    assert!(
        tokens.contains("intern ! (py , \"repr\")"),
        "a non-colliding Python static method must be emitted: {tokens}"
    );
}

#[test]
fn module_property_named_bind_keeps_its_name() {
    let mut module = empty_module("pkg", false);
    module.properties.push(PropertyIr {
        name: "pkg.bind".to_owned(),
        py_type: "int".to_owned(),
        setter_type: None,
        readonly: true,
        docstring: None,
        setter_docstring: None,
    });

    let tokens = Codegen::default()
        .modules_from_ir(SchemaIr {
            modules: vec![module],
        })
        .unwrap()
        .generate()
        .unwrap()
        .to_string();

    assert!(
        tokens.contains("fn bind"),
        "module properties do not share the class inherent namespace: {tokens}"
    );
    assert!(
        !tokens.contains("fn get_bind"),
        "module property was unnecessarily renamed: {tokens}"
    );
}

#[test]
fn generated_all_reexports_use_a_prelude_module() {
    let mut module = empty_module("pkg", false);
    module.prelude.push("value".to_owned());
    module.functions.push(FunctionIr {
        name: "pkg.value".to_owned(),
        kind: FunctionKindIr::Function,
        params: vec![],
        return_type: "int".to_owned(),
        docstring: None,
    });

    let tokens = Codegen::default()
        .modules_from_ir(SchemaIr {
            modules: vec![module],
        })
        .unwrap()
        .generate()
        .unwrap()
        .to_string();

    assert!(
        tokens.contains("pub mod prelude"),
        "Python __all__ re-exports should live in a self-describing module: {tokens}"
    );
    assert!(
        !tokens.contains("pub mod call"),
        "the prelude module must not use callable-method naming: {tokens}"
    );
}

#[test]
fn class_name_cannot_collide_with_generated_methods_trait() {
    let mut module = empty_module("pkg", false);
    module.classes = vec![
        class("pkg.Widget", vec![]),
        class("pkg.WidgetMethods", vec![]),
    ];

    let error = Codegen::default()
        .modules_from_ir(SchemaIr {
            modules: vec![module],
        })
        .unwrap_err();

    assert!(
        error.to_string().contains("WidgetMethods"),
        "collision with a generated methods trait must be diagnosed: {error}"
    );
}

#[test]
fn live_class_name_cannot_collide_with_generated_methods_trait() {
    pyo3::Python::initialize();
    let error = pyo3::Python::attach(|py| {
        let module = pyo3::types::PyModule::from_code(
            py,
            cstr("class Widget:\n    pass\n\nclass WidgetMethods:\n    pass\n").as_c_str(),
            cstr("live_collision.py").as_c_str(),
            cstr("live_collision").as_c_str(),
        )
        .unwrap();
        Codegen::default().module(&module).unwrap().generate()
    })
    .unwrap_err();

    assert!(
        error.to_string().contains("WidgetMethods"),
        "live naming collisions must be rejected before emitting invalid Rust: {error}"
    );
}

#[test]
fn type_var_cannot_collide_with_class_symbol() {
    let mut module = empty_module("pkg", false);
    module.classes.push(class("pkg.Widget", vec![]));
    module.type_vars.push("pkg.Widget".to_owned());

    let error = Codegen::default()
        .modules_from_ir(SchemaIr {
            modules: vec![module],
        })
        .unwrap_err();

    assert!(
        error.to_string().contains("Widget"),
        "type aliases and classes share Rust's type namespace: {error}"
    );
}

#[test]
fn sanitized_function_names_cannot_collide() {
    let mut module = empty_module("pkg", false);
    module.functions = ["pkg.not-valid", "pkg.f_not_valid"]
        .into_iter()
        .map(|name| FunctionIr {
            name: name.to_owned(),
            kind: FunctionKindIr::Function,
            params: vec![],
            return_type: "int".to_owned(),
            docstring: None,
        })
        .collect();

    let error = Codegen::default()
        .modules_from_ir(SchemaIr {
            modules: vec![module],
        })
        .unwrap_err();

    assert!(
        error.to_string().contains("f_not_valid"),
        "sanitized Rust value collisions must be diagnosed: {error}"
    );
}

#[test]
fn canonically_equivalent_function_names_cannot_collide() {
    let mut module = empty_module("pkg", false);
    module.functions = ["pkg.é", "pkg.e\u{301}"]
        .into_iter()
        .map(|name| FunctionIr {
            name: name.to_owned(),
            kind: FunctionKindIr::Function,
            params: vec![],
            return_type: "int".to_owned(),
            docstring: None,
        })
        .collect();

    let error = Codegen::default()
        .modules_from_ir(SchemaIr {
            modules: vec![module],
        })
        .expect_err("rustc normalizes emitted function identifiers to NFC");

    assert!(
        error
            .to_string()
            .contains("Rust value symbol collision 'é'"),
        "unexpected error: {error}"
    );
}

#[test]
fn sanitized_live_function_names_cannot_collide() {
    pyo3::Python::initialize();
    let error = pyo3::Python::attach(|py| {
        let module = pyo3::types::PyModule::from_code(
            py,
            cstr(
                "def original() -> int:\n    return 1\n\nglobals()['not-valid'] = original\n\ndef f_not_valid() -> int:\n    return 2\n",
            )
            .as_c_str(),
            cstr("live_value_collision.py").as_c_str(),
            cstr("live_value_collision").as_c_str(),
        )
        .unwrap();
        Codegen::default().module(&module).unwrap().generate()
    })
    .unwrap_err();

    assert!(
        error.to_string().contains("f_not_valid"),
        "live Rust value collisions must be diagnosed: {error}"
    );
}

#[test]
fn dict_value_named_pyanything_remains_typed() {
    let mut module = empty_module("pkg", false);
    module.classes.push(class("pkg.PyAnything", vec![]));
    module.functions.push(FunctionIr {
        name: "pkg.consume".to_owned(),
        kind: FunctionKindIr::Function,
        params: vec![ParameterIr {
            name: "values".to_owned(),
            kind: ParameterKindIr::PositionalOrKeyword,
            annotation: "dict[str, pkg.PyAnything]".to_owned(),
            has_default: false,
        }],
        return_type: "None".to_owned(),
        docstring: None,
    });

    let tokens = Codegen::default()
        .modules_from_ir(SchemaIr {
            modules: vec![module],
        })
        .unwrap()
        .generate()
        .unwrap()
        .to_string();

    assert!(
        tokens.contains("HashMap < :: std :: string :: String , PyAnything >"),
        "a concrete local type must not be mistaken for PyAny: {tokens}"
    );
    assert!(
        !tokens.contains("IntoPyDict :: into_py_dict (p_values"),
        "typed HashMap input should not be preconverted to PyDict: {tokens}"
    );
}

#[test]
fn dict_with_nested_any_value_uses_py_dict() {
    let tokens = tokens_for_param_annotation("dict[str, list[Any]]");

    assert!(tokens.contains("IntoPyDict < 'py >"), "{tokens}");
    assert!(
        tokens.contains("IntoPyDict :: into_py_dict (p_x"),
        "nested PyAny must retain PyDict preprocessing: {tokens}"
    );
    assert!(!tokens.contains("HashMap"), "{tokens}");
}

#[test]
fn sanitized_method_names_cannot_collide() {
    let mut widget = class("pkg.Widget", vec![]);
    widget.methods = ["not-valid", "f_not_valid"]
        .into_iter()
        .map(|name| FunctionIr {
            name: name.to_owned(),
            kind: FunctionKindIr::Method {
                method_type: MethodKindIr::Static,
            },
            params: vec![],
            return_type: "int".to_owned(),
            docstring: None,
        })
        .collect();
    let mut module = empty_module("pkg", false);
    module.classes.push(widget);

    let error = Codegen::default()
        .modules_from_ir(SchemaIr {
            modules: vec![module],
        })
        .unwrap_err();

    assert!(
        error.to_string().contains("f_not_valid"),
        "sanitized class-method collisions must be diagnosed: {error}"
    );
}

#[test]
fn sanitized_top_level_module_names_cannot_collide() {
    let error = Codegen::default()
        .modules_from_ir(SchemaIr {
            modules: vec![empty_module("Self", false), empty_module("m_Self", false)],
        })
        .unwrap_err();

    assert!(
        error.to_string().contains("m_Self"),
        "top-level Rust module collisions must be diagnosed: {error}"
    );
}

#[test]
fn sanitized_live_top_level_module_names_cannot_collide() {
    pyo3::Python::initialize();
    let error = pyo3::Python::attach(|py| {
        let first = pyo3::types::PyModule::from_code(
            py,
            cstr("").as_c_str(),
            cstr("Self.py").as_c_str(),
            cstr("Self").as_c_str(),
        )
        .unwrap();
        let second = pyo3::types::PyModule::from_code(
            py,
            cstr("").as_c_str(),
            cstr("m_Self.py").as_c_str(),
            cstr("m_Self").as_c_str(),
        )
        .unwrap();
        Codegen::default()
            .module(&first)
            .unwrap()
            .module(&second)
            .unwrap()
            .generate()
    })
    .unwrap_err();

    assert!(
        error.to_string().contains("m_Self"),
        "live root module collisions must be diagnosed: {error}"
    );
}

#[test]
fn top_level_module_cannot_collide_with_generated_root_type() {
    let reserved = empty_module("PyObjectBase", false);
    let mut package = empty_module("pkg", false);
    package.classes.push(class("pkg.Widget", vec![]));

    let error = Codegen::default()
        .modules_from_ir(SchemaIr {
            modules: vec![reserved, package],
        })
        .unwrap_err();

    assert!(
        error.to_string().contains("PyObjectBase"),
        "generated root symbols must participate in collision validation: {error}"
    );
}

#[test]
fn import_alias_cannot_collide_with_class_symbol() {
    let mut module = empty_module("pkg", true);
    module.classes.push(class("pkg.Widget", vec![]));
    module.submodules.push(empty_module("pkg.bar", false));
    module.imports.push(ImportIr {
        origin: "pkg.bar".to_owned(),
        target: "pkg.Widget".to_owned(),
    });

    let error = Codegen::default()
        .modules_from_ir(SchemaIr {
            modules: vec![module],
        })
        .unwrap_err();

    assert!(
        error.to_string().contains("Widget"),
        "import aliases must participate in Rust type collision validation: {error}"
    );
}

#[test]
fn disabled_type_import_alias_does_not_collide_with_emitted_class() {
    let mut module = empty_module("pkg", true);
    module.classes.push(class("pkg.Alias", vec![]));
    let mut child = empty_module("pkg.child", false);
    child.classes.push(class("pkg.child.C", vec![]));
    module.submodules.push(child);
    module.imports.push(ImportIr {
        origin: "pkg.child.C".to_owned(),
        target: "pkg.Alias".to_owned(),
    });

    let tokens = Codegen::new(Config::builder().generate_imports(false).build())
        .modules_from_ir(SchemaIr {
            modules: vec![module],
        })
        .unwrap()
        .generate()
        .unwrap()
        .to_string();

    assert!(tokens.contains("pub struct Alias"), "{tokens}");
    assert!(tokens.contains("pub struct C"), "{tokens}");
    assert!(!tokens.contains("pub use"), "{tokens}");
}

#[test]
fn disabled_value_import_alias_does_not_collide_with_emitted_function() {
    let mut module = empty_module("pkg", true);
    module.functions.push(FunctionIr {
        name: "pkg.Alias".to_owned(),
        kind: FunctionKindIr::Function,
        params: vec![],
        return_type: "int".to_owned(),
        docstring: None,
    });
    let mut child = empty_module("pkg.child", false);
    child.functions.push(FunctionIr {
        name: "pkg.child.C".to_owned(),
        kind: FunctionKindIr::Function,
        params: vec![],
        return_type: "int".to_owned(),
        docstring: None,
    });
    module.submodules.push(child);
    module.imports.push(ImportIr {
        origin: "pkg.child.C".to_owned(),
        target: "pkg.Alias".to_owned(),
    });

    let tokens = Codegen::new(Config::builder().generate_imports(false).build())
        .modules_from_ir(SchemaIr {
            modules: vec![module],
        })
        .unwrap()
        .generate()
        .unwrap()
        .to_string();

    assert!(tokens.contains("pub fn Alias"), "{tokens}");
    assert!(tokens.contains("pub fn C"), "{tokens}");
    assert!(!tokens.contains("pub use"), "{tokens}");
}

#[test]
fn ignored_submodule_type_symbols_do_not_collide() {
    let mut module = empty_module("pkg", true);
    let mut child = empty_module("pkg.child", false);
    child.classes.push(class("pkg.child.Self", vec![]));
    child.classes.push(class("pkg.child.s_Self", vec![]));
    module.submodules.push(child);

    let tokens = Codegen::new(Config::builder().traverse_submodules(false).build())
        .modules_from_ir(SchemaIr {
            modules: vec![module],
        })
        .unwrap()
        .generate()
        .unwrap()
        .to_string();

    assert!(!tokens.contains("pub mod child"), "{tokens}");
}

#[test]
fn ignored_submodule_value_symbols_do_not_collide() {
    let mut module = empty_module("pkg", true);
    let mut child = empty_module("pkg.child", false);
    for name in ["not-valid", "f_not_valid"] {
        child.functions.push(FunctionIr {
            name: format!("pkg.child.{name}"),
            kind: FunctionKindIr::Function,
            params: vec![],
            return_type: "int".to_owned(),
            docstring: None,
        });
    }
    module.submodules.push(child);

    let tokens = Codegen::new(Config::builder().traverse_submodules(false).build())
        .modules_from_ir(SchemaIr {
            modules: vec![module],
        })
        .unwrap()
        .generate()
        .unwrap()
        .to_string();

    assert!(!tokens.contains("pub mod child"), "{tokens}");
}

#[test]
fn ignored_flat_dotted_type_symbols_do_not_collide() {
    let mut child = empty_module("pkg.child", false);
    child.classes.push(class("pkg.child.Self", vec![]));
    child.classes.push(class("pkg.child.s_Self", vec![]));

    let tokens = Codegen::new(Config::builder().traverse_submodules(false).build())
        .modules_from_ir(SchemaIr {
            modules: vec![child],
        })
        .unwrap()
        .generate()
        .unwrap()
        .to_string();

    assert!(tokens.contains("pub mod pkg"), "{tokens}");
    assert!(!tokens.contains("pub mod child"), "{tokens}");
}

#[test]
fn ignored_flat_dotted_value_symbols_do_not_collide() {
    let mut child = empty_module("pkg.child", false);
    for name in ["not-valid", "f_not_valid"] {
        child.functions.push(FunctionIr {
            name: format!("pkg.child.{name}"),
            kind: FunctionKindIr::Function,
            params: vec![],
            return_type: "int".to_owned(),
            docstring: None,
        });
    }

    let tokens = Codegen::new(Config::builder().traverse_submodules(false).build())
        .modules_from_ir(SchemaIr {
            modules: vec![child],
        })
        .unwrap()
        .generate()
        .unwrap()
        .to_string();

    assert!(tokens.contains("pub mod pkg"), "{tokens}");
    assert!(!tokens.contains("pub mod child"), "{tokens}");
}

#[test]
fn ignored_flat_dotted_prelude_target_is_not_validated() {
    let mut child = empty_module("pkg.child", false);
    child.prelude.push("Missing".to_owned());

    let tokens = Codegen::new(Config::builder().traverse_submodules(false).build())
        .modules_from_ir(SchemaIr {
            modules: vec![child],
        })
        .unwrap()
        .generate()
        .unwrap()
        .to_string();

    assert!(tokens.contains("pub mod pkg"), "{tokens}");
    assert!(!tokens.contains("pub mod child"), "{tokens}");
}

#[test]
fn ignored_flat_dotted_class_does_not_require_root_support() {
    let mut child = empty_module("PyObjectBase.child", false);
    child
        .classes
        .push(class("PyObjectBase.child.Widget", vec![]));

    let tokens = Codegen::new(Config::builder().traverse_submodules(false).build())
        .modules_from_ir(SchemaIr {
            modules: vec![child],
        })
        .unwrap()
        .generate()
        .unwrap()
        .to_string();

    assert!(tokens.contains("pub mod PyObjectBase"), "{tokens}");
    assert!(!tokens.contains("pub trait PyObjectBase"), "{tokens}");
    assert!(!tokens.contains("pub mod child"), "{tokens}");
}

#[test]
fn prelude_resolves_flat_dotted_direct_child() {
    let mut parent = empty_module("pkg", true);
    parent.prelude.push("child".to_owned());
    let child = empty_module("pkg.child", false);

    let tokens = Codegen::default()
        .modules_from_ir(SchemaIr {
            modules: vec![parent, child],
        })
        .unwrap()
        .generate()
        .unwrap()
        .to_string();

    assert!(tokens.contains("pub mod child"), "{tokens}");
    assert!(tokens.contains("pub use super :: { child"), "{tokens}");
}

#[test]
fn prelude_resolves_deep_flat_dotted_synthetic_child() {
    let mut parent = empty_module("pkg", true);
    parent.prelude.push("middle".to_owned());
    let descendant = empty_module("pkg.middle.child", false);

    let tokens = Codegen::default()
        .modules_from_ir(SchemaIr {
            modules: vec![parent, descendant],
        })
        .unwrap()
        .generate()
        .unwrap()
        .to_string();

    assert!(tokens.contains("pub mod middle"), "{tokens}");
    assert!(tokens.contains("pub use super :: { middle"), "{tokens}");
}

#[test]
fn disabled_traversal_reports_flat_prelude_child_as_disabled() {
    let mut parent = empty_module("pkg", true);
    parent.prelude.push("child".to_owned());
    let child = empty_module("pkg.child", false);

    let error = Codegen::new(Config::builder().traverse_submodules(false).build())
        .modules_from_ir(SchemaIr {
            modules: vec![parent, child],
        })
        .unwrap_err();

    assert!(
        error
            .to_string()
            .contains("module disabled by generation configuration"),
        "{error}"
    );
}

#[test]
fn prelude_uses_the_same_sanitized_name_as_its_class() {
    let mut module = empty_module("pkg", false);
    module.classes.push(class("pkg.Self", vec![]));
    module.prelude.push("Self".to_owned());

    let tokens = Codegen::default()
        .modules_from_ir(SchemaIr {
            modules: vec![module],
        })
        .unwrap()
        .generate()
        .unwrap()
        .to_string();

    assert!(
        tokens.contains("pub struct s_Self") && tokens.contains("super :: { s_Self"),
        "prelude references must share the class definition's canonical name: {tokens}"
    );
}

#[test]
fn module_function_colliding_with_provenance_constant_is_renamed() {
    let mut module = empty_module("pkg", false);
    module.prelude.push("PYO3_BINDGEN_MODULE_NAME".to_owned());
    module.functions.push(FunctionIr {
        name: "pkg.PYO3_BINDGEN_MODULE_NAME".to_owned(),
        kind: FunctionKindIr::Function,
        params: vec![],
        return_type: "str".to_owned(),
        docstring: None,
    });

    let tokens = Codegen::default()
        .modules_from_ir(SchemaIr {
            modules: vec![module],
        })
        .unwrap()
        .generate()
        .unwrap()
        .to_string();

    assert!(
        tokens.contains("fn py_PYO3_BINDGEN_MODULE_NAME")
            && tokens.contains("\"PYO3_BINDGEN_MODULE_NAME\""),
        "generated metadata must not erase or collide with Python functions: {tokens}"
    );
    assert!(
        tokens.contains("super :: { py_PYO3_BINDGEN_MODULE_NAME"),
        "prelude must re-export the resolved function alias, not the metadata constant: {tokens}"
    );
}

#[test]
fn provenance_name_is_available_when_provenance_is_disabled() {
    let mut module = empty_module("pkg", false);
    module.functions.push(FunctionIr {
        name: "pkg.PYO3_BINDGEN_MODULE_NAME".to_owned(),
        kind: FunctionKindIr::Function,
        params: vec![],
        return_type: "str".to_owned(),
        docstring: None,
    });

    let tokens = Codegen::new(Config::builder().generate_provenance(false).build())
        .modules_from_ir(SchemaIr {
            modules: vec![module],
        })
        .unwrap()
        .generate()
        .unwrap()
        .to_string();

    assert!(tokens.contains("fn PYO3_BINDGEN_MODULE_NAME"));
    assert!(!tokens.contains("fn py_PYO3_BINDGEN_MODULE_NAME"));
}

/// `IntEnum` members are declared out of ascending value order (`HIGH` first),
/// plus a negative value. Every variant must carry its real Python integer
/// value as an explicit Rust discriminant: otherwise the mirror's derived
/// `Ord` would silently follow declaration order (`High < Low < Medium`)
/// instead of Python's `IntEnum` value order (`BelowZero < Low < Medium <
/// High`).
#[test]
fn external_ir_int_enum_gets_value_discriminants_for_correct_ord() {
    let mut module = empty_module("pkg", false);
    module.enums.push(EnumIr {
        name: "pkg.Priority".to_owned(),
        kind: EnumKindIr::IntEnum,
        variants: vec![
            EnumVariantIr {
                py_name: "HIGH".to_owned(),
                value_repr: "3".to_owned(),
            },
            EnumVariantIr {
                py_name: "LOW".to_owned(),
                value_repr: "1".to_owned(),
            },
            EnumVariantIr {
                py_name: "MEDIUM".to_owned(),
                value_repr: "2".to_owned(),
            },
            EnumVariantIr {
                py_name: "BELOW_ZERO".to_owned(),
                value_repr: "-5".to_owned(),
            },
        ],
        aliases: vec![],
        docstring: None,
        is_flag: false,
        is_open: false,
    });

    let tokens = Codegen::default()
        .modules_from_ir(SchemaIr {
            modules: vec![module],
        })
        .unwrap()
        .generate()
        .unwrap()
        .to_string();

    for expected in [
        "High = 3 ,",
        "Low = 1 ,",
        "Medium = 2 ,",
        "BelowZero = - 5 ,",
    ] {
        assert!(
            tokens.contains(expected),
            "missing expected discriminant `{expected}` in: {tokens}"
        );
    }
    assert!(
        tokens.contains("PartialOrd , Ord ,"),
        "IntEnum mirror must derive Ord for the discriminant fix to matter: {tokens}"
    );
}

/// A Rust discriminant is an integer and cannot encode a `StrEnum` member's
/// real string value, so the mirror must not derive `Ord`/`PartialOrd` for
/// `StrEnum` (it would silently order by declaration position instead of
/// Python's lexicographic string order, or worse, not compile at all).
#[test]
fn external_ir_str_enum_does_not_derive_ord() {
    let mut module = empty_module("pkg", false);
    module.enums.push(EnumIr {
        name: "pkg.Mode".to_owned(),
        kind: EnumKindIr::StrEnum,
        variants: vec![
            EnumVariantIr {
                py_name: "FAST".to_owned(),
                value_repr: "'fast'".to_owned(),
            },
            EnumVariantIr {
                py_name: "SLOW".to_owned(),
                value_repr: "'slow'".to_owned(),
            },
        ],
        aliases: vec![],
        docstring: None,
        is_flag: false,
        is_open: false,
    });

    let tokens = Codegen::default()
        .modules_from_ir(SchemaIr {
            modules: vec![module],
        })
        .unwrap()
        .generate()
        .unwrap()
        .to_string();

    assert!(
        tokens.contains("pub enum Mode"),
        "missing Mode enum: {tokens}"
    );
    assert!(
        !tokens.contains("PartialOrd"),
        "StrEnum mirror must not derive PartialOrd/Ord: {tokens}"
    );
}
