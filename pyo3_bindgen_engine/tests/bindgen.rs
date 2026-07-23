fn generate_bindings(code_py: &str, module_name: &str) -> String {
    generate_bindings_with_config(code_py, module_name, pyo3_bindgen_engine::Config::default())
}

fn generate_bindings_with_config(
    code_py: &str,
    module_name: &str,
    mut cfg: pyo3_bindgen_engine::Config,
) -> String {
    cfg.generate_provenance = false;
    let bindings = pyo3_bindgen_engine::Codegen::new(cfg)
        .module_from_str(code_py, module_name)
        .unwrap()
        .generate()
        .unwrap();

    prettyplease::unparse(&syn::parse_str(&bindings.to_string()).unwrap())
}

fn assert_bindgen_eq(code_py: &str, module_name: &str, code_rs: &str) {
    let generated_code = generate_bindings(code_py, module_name);
    let target_code = prettyplease::unparse(&syn::parse_str(code_rs).unwrap());
    assert_eq!(
        generated_code, target_code,
        "\nGenerated:\n\n{generated_code}"
    );
}

#[test]
fn live_static_method_keeps_parameter_named_self() {
    let generated = generate_bindings(
        indoc::indoc! { r#"
            class Widget:
                @staticmethod
                def keep(self: int) -> int:
                    return self
        "# },
        "mod_static_self",
    );

    assert!(
        generated.contains("pub fn keep<'py>(\n            py:"),
        "descriptor-proven static method must remain associated: {generated}"
    );
    assert!(
        generated.contains("p_self: i64"),
        "static method must keep its legal 'self' argument: {generated}"
    );
    assert!(
        !generated.contains("fn keep<'py>(\n            &self,"),
        "static method must not become an instance method: {generated}"
    );
}

#[test]
fn builtin_classmethod_descriptor_keeps_bound_signature() {
    let generated = pyo3_bindgen_engine::Codegen::default()
        .module_from_str(
            "class DictSubclass(dict):\n    pass\n",
            "mod_builtin_classmethod_descriptor",
        )
        .unwrap()
        .generate_with_report()
        .unwrap();
    let diagnostics = generated.report.diagnostics;
    let generated = prettyplease::unparse(&syn::parse2(generated.tokens).unwrap());
    assert!(
        generated.contains("fromkeys"),
        "generated subclass bindings omitted inherited `dict.fromkeys`: {generated}"
    );
    let fromkeys = generated
        .split("pub fn fromkeys")
        .nth(1)
        .and_then(|rest| rest.split("pub fn ").next())
        .unwrap_or_else(|| {
            panic!("generated `dict.fromkeys` binding should exist; diagnostics: {diagnostics:?}")
        });
    let signature = fromkeys
        .split(") ->")
        .next()
        .expect("generated `dict.fromkeys` signature should terminate");

    assert!(
        signature.contains("py: ::pyo3::marker::Python<'py>"),
        "built-in classmethod must be an associated function: {signature}"
    );
    assert!(
        signature.contains("p_iterable:") && signature.contains("p_value:"),
        "bound classmethod signature must retain every explicit parameter: {signature}"
    );
    assert!(
        !signature.contains("&self"),
        "built-in classmethod must not become an instance method: {signature}"
    );
}

#[test]
fn bindgen_report_tracks_modules_outputs_and_warnings() {
    let cfg = pyo3_bindgen_engine::Config {
        generate_provenance: false,
        ..Default::default()
    };
    let generated = pyo3_bindgen_engine::Codegen::new(cfg)
        .module_from_str(
            indoc::indoc! { r#"
                from enum import Enum, Flag, auto

                class Color(Enum):
                    RED = 1
                    SCARLET = 1

                class Permission(Flag):
                    READ = auto()
                    WRITE = auto()
            "# },
            "mod_bindgen_report",
        )
        .unwrap()
        .generate_with_report()
        .unwrap();

    let report = generated.report;
    assert_eq!(report.generator.name, "pyo3_bindgen");
    assert_eq!(
        report.generator.pyo3_version.as_deref(),
        Some(env!("PYO3_BINDGEN_PYO3_VERSION")),
        "report must retain the exact PyO3 version selected by build metadata"
    );
    assert!(report.python.is_some());
    assert_eq!(report.modules.len(), 1);
    assert_eq!(report.modules[0].name, "mod_bindgen_report");
    assert_eq!(report.modules[0].input_kind, "embedded_source");
    assert!(report.modules[0].source_hash.is_some());
    assert_eq!(report.modules[0].enums.len(), 1);
    assert_eq!(report.modules[0].enums[0].name, "mod_bindgen_report.Color");
    assert_eq!(report.modules[0].enums[0].variants[0].python_name, "RED");
    assert_eq!(report.modules[0].enums[0].aliases[0].python_name, "SCARLET");
    assert_eq!(
        report.modules[0].enums[0].aliases[0].target_python_name,
        "RED"
    );
    assert_eq!(report.outputs.len(), 1);
    assert_eq!(report.outputs[0].kind, "token_stream");
    assert!(report
        .diagnostics
        .iter()
        .any(|diagnostic| diagnostic.code == "enum_flag_fallback"
            && diagnostic.path.as_deref() == Some("mod_bindgen_report.Permission")));
}

#[test]
fn bindgen_generated_output_contains_matching_provenance() {
    let generated = pyo3_bindgen_engine::Codegen::default()
        .module_from_str("my_property: int = 1", "mod_bindgen_provenance")
        .unwrap()
        .generate_with_report()
        .unwrap();

    let generated_code =
        prettyplease::unparse(&syn::parse_str(&generated.tokens.to_string()).unwrap());
    let module_report = generated
        .report
        .modules
        .iter()
        .find(|module| module.name == "mod_bindgen_provenance")
        .unwrap();
    assert!(generated_code.contains("pub const PYO3_BINDGEN_GENERATOR_VERSION"));
    assert!(generated_code
        .contains("pub const PYO3_BINDGEN_MODULE_NAME: &str = \"mod_bindgen_provenance\""));
    assert!(generated_code.contains(&format!(
        "pub const PYO3_BINDGEN_INPUT_HASH: &str = \"{}\"",
        module_report.input_hash
    )));
}

#[test]
fn bindgen_provenance_qualifies_str_when_module_shadows_primitive() {
    // A module that emits its own module-scope `str` type (like `builtins`) shadows the
    // primitive, so the provenance consts must be qualified to `&::core::primitive::str`
    // or they fail to compile (E0308). The sibling test above pins the unqualified `&str`
    // for a normal module; this pins the qualified form for a shadowing one, so both
    // directions of the `str_shadowed` branch have a fast, non-ignored guard (the only
    // other coverage is the `#[ignore]`d `builtins` compile sweep).
    let generated = pyo3_bindgen_engine::Codegen::default()
        .module_from_str("class str:\n    pass\n", "mod_bindgen_shadow_str")
        .unwrap()
        .generate()
        .unwrap();

    let generated_code = prettyplease::unparse(&syn::parse_str(&generated.to_string()).unwrap());
    assert!(
        generated_code.contains("pub const PYO3_BINDGEN_MODULE_NAME: &::core::primitive::str ="),
        "a module declaring `str` must qualify provenance consts out of the shadowing newtype"
    );
    assert!(
        !generated_code.contains("pub const PYO3_BINDGEN_MODULE_NAME: &str ="),
        "the bare `&str` form would bind to the module-scope `str` newtype (E0308)"
    );
}

#[test]
fn imported_module_input_hash_tracks_inspected_api_shape() {
    pyo3::Python::initialize();
    let ((first_hash, first_tokens), (second_hash, second_tokens)) = pyo3::Python::attach(|py| {
        let first = pyo3::types::PyModule::from_code(
            py,
            pyo3::ffi::c_str!("def alpha(value: int) -> int:\n    return value\n"),
            pyo3::ffi::c_str!("hash_probe.py"),
            pyo3::ffi::c_str!("hash_probe"),
        )
        .unwrap();
        let hash = |module: &pyo3::Bound<'_, pyo3::types::PyModule>| {
            let generated = pyo3_bindgen_engine::Codegen::default()
                .module(module)
                .unwrap()
                .generate_with_report()
                .unwrap();
            (
                generated.report.modules[0].input_hash.clone(),
                generated.tokens.to_string(),
            )
        };
        let first = hash(&first);
        let second = pyo3::types::PyModule::from_code(
            py,
            pyo3::ffi::c_str!("def beta(value: str) -> str:\n    return value\n"),
            pyo3::ffi::c_str!("hash_probe.py"),
            pyo3::ffi::c_str!("hash_probe"),
        )
        .unwrap();
        (first, hash(&second))
    });

    assert_ne!(first_tokens, second_tokens, "test modules must differ");

    assert_ne!(
        first_hash, second_hash,
        "imported-module drift hashes must change when the inspected API changes",
    );
}

#[test]
fn generation_report_counts_only_enabled_outputs() {
    let cfg = pyo3_bindgen_engine::Config {
        generate_functions: false,
        generate_enums: false,
        ..Default::default()
    };
    let generated = pyo3_bindgen_engine::Codegen::new(cfg)
        .module_from_str(
            indoc::indoc! { r#"
                from enum import Enum

                class Color(Enum):
                    RED = 1

                def hidden() -> int:
                    return 1
            "# },
            "report_enabled_outputs",
        )
        .unwrap()
        .generate_with_report()
        .unwrap();

    let module = &generated.report.modules[0];
    assert_eq!(module.counts.functions, 0);
    assert_eq!(module.counts.enums, 0);
    assert!(module.enums.is_empty());
}

#[test]
fn bindgen_report_tracks_generation_time_renames() {
    let cfg = pyo3_bindgen_engine::Config {
        generate_provenance: false,
        ..Default::default()
    };
    let generated = pyo3_bindgen_engine::Codegen::new(cfg)
        .module_from_str(
            indoc::indoc! { r#"
                import sys

                def generated_function():
                    pass

                generated_function.__name__ = "bad-function"
                setattr(sys.modules[__name__], "bad-function", generated_function)
                setattr(sys.modules[__name__], "bad-class", type("bad-class", (), {}))
            "# },
            "mod_bindgen_generation_report",
        )
        .unwrap()
        .generate_with_report()
        .unwrap();

    assert!(generated
        .report
        .diagnostics
        .iter()
        .any(
            |diagnostic| diagnostic.code == "function_invalid_ident_renamed"
                && diagnostic.path.as_deref() == Some("mod_bindgen_generation_report.bad-function")
        ));
    assert!(generated
        .report
        .diagnostics
        .iter()
        .any(
            |diagnostic| diagnostic.code == "class_invalid_ident_renamed"
                && diagnostic.path.as_deref() == Some("mod_bindgen_generation_report.bad-class")
        ));

    let generated_code =
        prettyplease::unparse(&syn::parse_str(&generated.tokens.to_string()).unwrap());
    assert!(generated_code.contains("pub fn f_bad_function"));
    assert!(generated_code.contains("pub struct s_bad_class"));
}

#[test]
fn bindgen_property() {
    assert_bindgen_eq(
        indoc::indoc! { r#"
            my_property: float = 0.42
        "# },
        "mod_bindgen_property",
        indoc::indoc! { r#"
            #[allow(
                clippy::all,
                clippy::nursery,
                clippy::pedantic,
                non_camel_case_types,
                non_snake_case,
                non_upper_case_globals,
                unused
            )]
            pub mod mod_bindgen_property {
                /// Embed the Python source code of the module into the Python interpreter
                /// in order to enable the use of the generated Rust bindings.
                pub fn pyo3_embed_python_source_code<'py>(
                    py: ::pyo3::marker::Python<'py>,
                ) -> ::pyo3::PyResult<()> {
                    pyo3::types::PyAnyMethods::set_item(
                        &pyo3::types::PyAnyMethods::getattr(
                            py.import(pyo3::intern!(py, "sys"))?.as_any(),
                            pyo3::intern!(py, "modules"),
                        )?,
                        "mod_bindgen_property",
                        pyo3::types::PyModule::from_code(
                            py,
                            ::pyo3::ffi::c_str!("my_property: float = 0.42\n"),
                            ::pyo3::ffi::c_str!("mod_bindgen_property/__init__.py"),
                            ::pyo3::ffi::c_str!("mod_bindgen_property"),
                        )?,
                    )
                }
                pub fn my_property<'py>(
                    py: ::pyo3::marker::Python<'py>,
                ) -> ::pyo3::PyResult<f64> {
                    ::std::result::Result::Ok(::pyo3::types::PyAnyMethods::extract(
                        &::pyo3::types::PyAnyMethods::getattr(
                            py.import(::pyo3::intern!(py, "mod_bindgen_property"))?.as_any(),
                            ::pyo3::intern!(py, "my_property"),
                        )?,
                    )?)
                }
                pub fn set_my_property<'py>(
                    py: ::pyo3::marker::Python<'py>,
                    p_value: f64,
                ) -> ::pyo3::PyResult<()> {
                    ::pyo3::types::PyAnyMethods::setattr(
                        py.import(::pyo3::intern!(py, "mod_bindgen_property"))?.as_any(),
                        ::pyo3::intern!(py, "my_property"),
                        p_value,
                    )
                }
            }
        "# },
    );
}

#[test]
fn bindgen_function() {
    assert_bindgen_eq(
        indoc::indoc! { r#"
            def my_function(my_arg1: str) -> int:
                """My docstring for `my_function`"""
                ...
        "# },
        "mod_bindgen_function",
        indoc::indoc! { r#"
            #[allow(
                clippy::all,
                clippy::nursery,
                clippy::pedantic,
                non_camel_case_types,
                non_snake_case,
                non_upper_case_globals,
                unused
            )]
            pub mod mod_bindgen_function {
                /// Embed the Python source code of the module into the Python interpreter
                /// in order to enable the use of the generated Rust bindings.
                pub fn pyo3_embed_python_source_code<'py>(
                    py: ::pyo3::marker::Python<'py>,
                ) -> ::pyo3::PyResult<()> {
                    pyo3::types::PyAnyMethods::set_item(
                        &pyo3::types::PyAnyMethods::getattr(
                            py.import(pyo3::intern!(py, "sys"))?.as_any(),
                            pyo3::intern!(py, "modules"),
                        )?,
                        "mod_bindgen_function",
                        pyo3::types::PyModule::from_code(
                            py,
                            ::pyo3::ffi::c_str!(
                                "def my_function(my_arg1: str) -> int:\n    \"\"\"My docstring for `my_function`\"\"\"\n    ...\n"
                            ),
                            ::pyo3::ffi::c_str!("mod_bindgen_function/__init__.py"),
                            ::pyo3::ffi::c_str!("mod_bindgen_function"),
                        )?,
                    )
                }
                /// My docstring for `my_function`
                pub fn my_function<'py>(
                    py: ::pyo3::marker::Python<'py>,
                    p_my_arg1: &str,
                ) -> ::pyo3::PyResult<i64> {
                    ::std::result::Result::Ok(::pyo3::types::PyAnyMethods::extract(
                        &::pyo3::types::PyAnyMethods::call_method1(
                            py.import(::pyo3::intern!(py, "mod_bindgen_function"))?.as_any(),
                            ::pyo3::intern!(py, "my_function"),
                            ::pyo3::types::PyTuple::new(
                                py,
                                [::pyo3::IntoPyObjectExt::into_bound_py_any(p_my_arg1, py)?],
                            )?,
                        )?,
                    )?)
                }
            }
        "# },
    );
}

#[test]
fn bindgen_class_uses_owning_wrapper_contract() {
    let generated_code = generate_bindings(
        indoc::indoc! { r#"
            from typing import Dict, Optional
            class MyClass:
                """My docstring for `MyClass`"""
                def __init__(self, my_arg1: str, my_arg2: Optional[int] = None):
                    """My docstring for __init__"""
                    ...
                def my_method(self, my_arg1: Dict[str, int], **kwargs):
                    """My docstring for `my_method`"""
                    ...
                @property
                def my_property(self) -> int:
                    ...
                @my_property.setter
                def my_property(self, value: int):
                    ...

            def my_function_with_class_param(my_arg1: MyClass):
                ...

            def my_function_with_class_return() -> MyClass:
                ...
        "# },
        "mod_bindgen_class",
    );

    let wrapper_start = generated_code
        .find("    /// My docstring for `MyClass`\n    #[derive(Debug)]")
        .unwrap();
    let constructor_start = generated_code
        .find("    #[automatically_derived]\n    impl MyClass {\n        /// My docstring for __init__")
        .unwrap();
    let wrapper_block = generated_code[wrapper_start..constructor_start]
        .lines()
        .map(|line| line.strip_prefix("    ").unwrap_or(line))
        .collect::<Vec<_>>()
        .join("\n");
    assert_eq!(
        wrapper_block,
        indoc::indoc! { r#"
            /// My docstring for `MyClass`
            #[derive(Debug)]
            pub struct MyClass {
                obj: ::pyo3::Py<::pyo3::types::PyAny>,
            }
            #[automatically_derived]
            impl MyClass {
                pub fn from_py_any<'py>(
                    obj: ::pyo3::Bound<'py, ::pyo3::types::PyAny>,
                ) -> ::pyo3::PyResult<Self> {
                    let py = obj.py();
                    let expected_type = ::pyo3::types::PyAnyMethods::getattr(
                        py.import(::pyo3::intern!(py, "mod_bindgen_class"))?.as_any(),
                        ::pyo3::intern!(py, "MyClass"),
                    )?;
                    if !::pyo3::types::PyAnyMethods::is_instance(
                        obj.as_any(),
                        expected_type.as_any(),
                    )? {
                        return ::std::result::Result::Err(
                            ::pyo3::exceptions::PyTypeError::new_err(
                                ::std::format!(
                                    "expected Python instance of '{}'",
                                    "mod_bindgen_class.MyClass"
                                ),
                            ),
                        );
                    }
                    ::std::result::Result::Ok(Self { obj: obj.unbind() })
                }
                #[inline]
                pub fn bind<'py>(
                    &self,
                    py: ::pyo3::marker::Python<'py>,
                ) -> &::pyo3::Bound<'py, ::pyo3::types::PyAny> {
                    self.obj.bind(py)
                }
                #[inline]
                pub fn as_any<'py>(
                    &self,
                    py: ::pyo3::marker::Python<'py>,
                ) -> &::pyo3::Bound<'py, ::pyo3::types::PyAny> {
                    self.bind(py)
                }
                #[inline]
                pub fn clone_ref(&self, py: ::pyo3::marker::Python<'_>) -> Self {
                    Self {
                        obj: self.obj.clone_ref(py),
                    }
                }
                #[inline]
                pub fn into_py_any(self) -> ::pyo3::Py<::pyo3::types::PyAny> {
                    self.obj
                }
            }
            #[automatically_derived]
            impl<'py> ::pyo3::FromPyObject<'_, 'py> for MyClass {
                type Error = ::pyo3::PyErr;
                fn extract(
                    obj: ::pyo3::Borrowed<'_, 'py, ::pyo3::types::PyAny>,
                ) -> ::std::result::Result<Self, Self::Error> {
                    Self::from_py_any(obj.to_owned())
                }
            }
            #[automatically_derived]
            impl<'py> ::pyo3::IntoPyObject<'py> for MyClass {
                type Target = ::pyo3::types::PyAny;
                type Output = ::pyo3::Bound<'py, Self::Target>;
                type Error = ::std::convert::Infallible;
                fn into_pyobject(
                    self,
                    py: ::pyo3::marker::Python<'py>,
                ) -> ::std::result::Result<Self::Output, Self::Error> {
                    ::std::result::Result::Ok(self.obj.into_bound(py))
                }
            }
            #[automatically_derived]
            impl<'a, 'py> ::pyo3::IntoPyObject<'py> for &'a MyClass {
                type Target = ::pyo3::types::PyAny;
                type Output = ::pyo3::Borrowed<'a, 'py, Self::Target>;
                type Error = ::std::convert::Infallible;
                fn into_pyobject(
                    self,
                    py: ::pyo3::marker::Python<'py>,
                ) -> ::std::result::Result<Self::Output, Self::Error> {
                    ::std::result::Result::Ok(self.obj.bind_borrowed(py))
                }
            }
        "# }
        .trim_end()
    );

    for expected in [
        "pub struct MyClass {\n        obj: ::pyo3::Py<::pyo3::types::PyAny>,\n    }",
        "impl<'py> ::pyo3::FromPyObject<'_, 'py> for MyClass",
        "impl<'py> ::pyo3::IntoPyObject<'py> for MyClass",
        "pub fn bind<'py>(\n            &self,\n            py: ::pyo3::marker::Python<'py>,",
        "pub fn as_any<'py>(\n            &self,\n            py: ::pyo3::marker::Python<'py>,",
        "pub fn clone_ref(&self, py: ::pyo3::marker::Python<'_>) -> Self",
        "pub fn into_py_any(self) -> ::pyo3::Py<::pyo3::types::PyAny>",
        "pub fn new<'py>(\n            py: ::pyo3::marker::Python<'py>,",
        "fn my_method<'py>(\n            &self,\n            py: ::pyo3::marker::Python<'py>,",
        "fn set_my_property<'py>(\n            &self,\n            py: ::pyo3::marker::Python<'py>,",
        "pub fn my_function_with_class_param<'py>(\n        py: ::pyo3::marker::Python<'py>,\n        p_my_arg1: &MyClass,",
        "pub fn my_function_with_class_return<'py>(\n        py: ::pyo3::marker::Python<'py>,\n    ) -> ::pyo3::PyResult<MyClass>",
    ] {
        assert!(
            generated_code.contains(expected),
            "missing expected snippet:\n{expected}\n\nGenerated:\n{generated_code}"
        );
    }

    assert!(!generated_code.contains("pyobject_native_type_info"));
    assert!(!generated_code.contains("derive(Debug, Clone)"));
    assert!(!generated_code.contains("ToPyObject"));
    assert!(!generated_code.contains("Python::with_gil"));
}

#[test]
fn bindgen_enum_mirror_contract() {
    let generated_code = generate_bindings(
        indoc::indoc! { r#"
            from enum import Enum, IntEnum

            class Color(Enum):
                """Paint colors."""
                RED = "red"
                GREEN = "green"
                SCARLET = RED

            class Mode(IntEnum):
                FAST = 1
                SLOW = 2

            def paint(color: Color) -> Color:
                return color

            def mode_value(mode: Mode) -> int:
                return int(mode)
        "# },
        "mod_bindgen_enum",
    );

    for expected in [
        "Python enum mirror for `mod_bindgen_enum.Color`.",
        "pub enum Color",
        "Python enum member `mod_bindgen_enum.Color.RED` with value `'red'`.",
        "#[doc(alias = \"RED\")]\n        Red,",
        "#[doc(alias = \"GREEN\")]\n        Green,",
        "Python enum alias `mod_bindgen_enum.Color.SCARLET` for `mod_bindgen_enum.Color.RED` with value `'red'`.",
        "pub const Scarlet: Self = Self::Red;",
        "pub fn as_py_name(self) -> &'static str",
        "pub fn from_py_name(name: &str) -> ::pyo3::PyResult<Self>",
        "impl<'py> ::pyo3::FromPyObject<'_, 'py> for Color",
        "impl<'py> ::pyo3::IntoPyObject<'py> for Color",
        "impl<'a, 'py> ::pyo3::IntoPyObject<'py> for &'a Color",
        "pub enum Mode",
        "p_color: &Color,",
        ") -> ::pyo3::PyResult<Color>",
        "p_mode: &Mode,",
    ] {
        assert!(
            generated_code.contains(expected),
            "missing expected snippet:\n{expected}\n\nGenerated:\n{generated_code}"
        );
    }

    assert!(!generated_code.contains("pub struct Color"));
    assert!(!generated_code.contains("pub struct Mode"));
}

#[test]
fn bindgen_int_enum_variants_get_explicit_value_discriminants() {
    // `HIGH` is declared before `LOW`/`MEDIUM`, so the derived `Ord` must not
    // be allowed to fall back to declaration order: each variant needs its
    // real Python int value as an explicit Rust discriminant, or `Ord` would
    // silently disagree with Python (Python: `LOW < MEDIUM < HIGH`).
    let generated_code = generate_bindings(
        indoc::indoc! { r#"
            from enum import IntEnum

            class Priority(IntEnum):
                HIGH = 3
                LOW = 1
                MEDIUM = 2
        "# },
        "mod_bindgen_int_enum_discriminant",
    );

    for expected in ["High = 3,", "Low = 1,", "Medium = 2,"] {
        assert!(
            generated_code.contains(expected),
            "missing expected discriminant:\n{expected}\n\nGenerated:\n{generated_code}"
        );
    }
    assert!(generated_code.contains("PartialOrd, Ord"));
}

#[test]
fn bindgen_live_enum_value_repr_preserves_stable_immutable_shapes() {
    let generated = pyo3_bindgen_engine::Codegen::default()
        .module_from_str(
            indoc::indoc! { r#"
                from enum import Enum

                class Marker:
                    pass

                class Value(Enum):
                    STABLE = ("text", 7, True, None, b"bytes", ("only",), frozenset({"z", "a"}), Marker())
                    SAME = STABLE
            "# },
            "mod_bindgen_enum_repr",
        )
        .unwrap()
        .generate_with_report()
        .unwrap();
    let enum_report = generated
        .report
        .modules
        .iter()
        .find(|module| module.name == "mod_bindgen_enum_repr")
        .unwrap()
        .enums
        .iter()
        .find(|enumeration| enumeration.name == "mod_bindgen_enum_repr.Value")
        .unwrap();
    let expected = "('text', 7, True, None, b'bytes', ('only',), frozenset({'a', 'z'}), <mod_bindgen_enum_repr.Marker instance>)";

    assert_eq!(enum_report.variants[0].value_repr, expected);
    assert_eq!(enum_report.aliases[0].value_repr, expected);
    assert!(generated.tokens.to_string().contains(expected));
}

#[test]
fn bindgen_live_enum_value_repr_handles_type_without_module() {
    let generate = || {
        pyo3_bindgen_engine::Codegen::default()
            .module_from_str(
                indoc::indoc! { r#"
                    from enum import Enum

                    class Marker:
                        __module__ = None

                    class Value(Enum):
                        MARKER = Marker()
                "# },
                "mod_bindgen_enum_repr_missing_module",
            )
            .unwrap()
            .generate_with_report()
            .unwrap()
    };
    let generated = generate();
    let regenerated = generate();

    assert_eq!(generated.tokens.to_string(), regenerated.tokens.to_string());
    let value_repr = &generated
        .report
        .modules
        .iter()
        .find(|module| module.name == "mod_bindgen_enum_repr_missing_module")
        .unwrap()
        .enums
        .iter()
        .find(|enumeration| enumeration.name == "mod_bindgen_enum_repr_missing_module.Value")
        .unwrap()
        .variants[0]
        .value_repr;

    assert_eq!(value_repr, "<Marker instance>");
    assert!(generated.tokens.to_string().contains("<Marker instance>"));
}

#[test]
fn bindgen_flag_enum_falls_back_to_class_wrapper() {
    let generated_code = generate_bindings(
        indoc::indoc! { r#"
            from enum import Flag, auto

            class Permission(Flag):
                READ = auto()
                WRITE = auto()

            def default_permission() -> Permission:
                return Permission.READ
        "# },
        "mod_bindgen_flag",
    );

    assert!(!generated_code.contains("pub enum Permission"));
    assert!(generated_code.contains("pub struct Permission"));
    assert!(generated_code.contains(") -> ::pyo3::PyResult<Permission>"));
}

#[test]
fn bindgen_enum_name_collision_falls_back_to_class_wrapper() {
    let generated_code = generate_bindings(
        indoc::indoc! { r#"
            from enum import Enum

            class Weird(Enum):
                A_B = 1
                A__B = 2
        "# },
        "mod_bindgen_enum_collision",
    );

    assert!(!generated_code.contains("pub enum Weird"));
    assert!(generated_code.contains("pub struct Weird"));
}

#[test]
fn bindgen_enum_generation_can_be_disabled() {
    let generated_code = generate_bindings_with_config(
        indoc::indoc! { r#"
            from enum import Enum

            class Color(Enum):
                RED = "red"
        "# },
        "mod_bindgen_enum_disabled",
        pyo3_bindgen_engine::Config::builder()
            .generate_enums(false)
            .build(),
    );

    assert!(!generated_code.contains("pub enum Color"));
    assert!(generated_code.contains("pub struct Color"));
}

#[test]
fn bindgen_enum_generation_can_be_disabled_by_exact_path() {
    let generated_code = generate_bindings_with_config(
        indoc::indoc! { r#"
            from enum import Enum

            class Color(Enum):
                RED = "red"
        "# },
        "mod_bindgen_enum_path_fallback",
        pyo3_bindgen_engine::Config::builder()
            .enum_raw_fallback_paths(vec!["mod_bindgen_enum_path_fallback.Color".to_owned()])
            .build(),
    );

    assert!(!generated_code.contains("pub enum Color"));
    assert!(generated_code.contains("pub struct Color"));
}

#[test]
fn generated_fixture_compiles_and_runs() {
    let code_py = indoc::indoc! { r#"
        class Widget:
            def __init__(self, value: int):
                if value < 0:
                    raise ValueError("bad widget")
                self._value = value

            @property
            def value(self) -> int:
                return self._value

            @value.setter
            def value(self, value: int):
                self._value = value

            @property
            def read_only(self) -> int:
                return self._value + 1

            @property
            def explode(self) -> int:
                raise ValueError("bad property")

            def bump(self, delta: int) -> int:
                self._value += delta
                return self._value

            def fail_method(self):
                raise ValueError("bad method")

        class DictSubclass(dict):
            pass

        def make_widget(value: int) -> Widget:
            return Widget(value)

        def raw_value():
            return 7

        def fail():
            raise ValueError("boom")
    "# };
    let generated_code = generate_bindings(code_py, "mod_bindgen_runtime");
    assert!(!generated_code.contains("set_read_only"));

    let crate_dir = std::env::temp_dir().join(format!(
        "pyo3_bindgen_runtime_{}_{}",
        std::process::id(),
        std::thread::current().name().unwrap_or("test")
    ));
    let _ = std::fs::remove_dir_all(&crate_dir);
    std::fs::create_dir_all(crate_dir.join("src")).unwrap();

    std::fs::write(
        crate_dir.join("Cargo.toml"),
        indoc::indoc! { r#"
            [package]
            name = "pyo3_bindgen_runtime_smoke"
            version = "0.0.0"
            edition = "2021"
            publish = false

            [dependencies]
            pyo3 = { version = "0.29.0", features = ["auto-initialize"] }
        "# },
    )
    .unwrap();

    std::fs::write(
        crate_dir.join("src/lib.rs"),
        format!(
            r#"{generated_code}

#[cfg(test)]
mod tests {{
    use super::mod_bindgen_runtime::{{self, DictSubclass, Widget, WidgetMethods}};
    use pyo3::types::PyAnyMethods;

    #[test]
    fn generated_bindings_run() -> pyo3::PyResult<()> {{
        pyo3::Python::attach(|py| {{
            mod_bindgen_runtime::pyo3_embed_python_source_code(py)?;

            let widget = Widget::new(py, 41)?;
            assert_eq!(widget.value(py)?, 41);
            widget.set_value(py, 100)?;
            assert_eq!(widget.value(py)?, 100);
            assert_eq!(widget.read_only(py)?, 101);
            assert_eq!(widget.bump(py, 1)?, 101);
            assert_eq!(widget.read_only(py)?, 102);

            let widget_ref = widget.clone_ref(py);
            widget.set_value(py, 7)?;
            assert_eq!(widget_ref.value(py)?, 7);

            let class_name: String = widget
                .as_any(py)
                .getattr(pyo3::intern!(py, "__class__"))?
                .getattr(pyo3::intern!(py, "__name__"))?
                .extract()?;
            assert_eq!(class_name, "Widget");

            let made = mod_bindgen_runtime::make_widget(py, 5)?;
            assert_eq!(made.value(py)?, 5);
            let made_raw = made.clone_ref(py).into_py_any();
            assert_eq!(made_raw.bind(py).getattr(pyo3::intern!(py, "value"))?.extract::<i64>()?, 5);

            let raw = mod_bindgen_runtime::raw_value(py)?;
            assert_eq!(raw.extract::<i64>()?, 7);

            let fromkeys = DictSubclass::fromkeys(py, ["a", "b"], 7_i64)?;
            assert_eq!(
                fromkeys.extract::<std::collections::HashMap<String, i64>>()?,
                std::collections::HashMap::from([
                    ("a".to_owned(), 7_i64),
                    ("b".to_owned(), 7_i64),
                ]),
            );

            let err = Widget::new(py, -1).unwrap_err();
            assert!(err.is_instance_of::<pyo3::exceptions::PyValueError>(py));

            let err = widget.fail_method(py).unwrap_err();
            assert!(err.is_instance_of::<pyo3::exceptions::PyValueError>(py));

            let err = widget.explode(py).unwrap_err();
            assert!(err.is_instance_of::<pyo3::exceptions::PyValueError>(py));

            let err = mod_bindgen_runtime::fail(py).unwrap_err();
            assert!(err.is_instance_of::<pyo3::exceptions::PyValueError>(py));
            Ok(())
        }})
    }}
}}
"#
        ),
    )
    .unwrap();

    let output = std::process::Command::new(std::env::var("CARGO").unwrap_or("cargo".to_owned()))
        .arg("test")
        .arg("--quiet")
        .current_dir(&crate_dir)
        .env("CARGO_TARGET_DIR", crate_dir.join("target"))
        .output()
        .unwrap();

    assert!(
        output.status.success(),
        "generated runtime smoke failed\nstatus: {}\nstdout:\n{}\nstderr:\n{}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let _ = std::fs::remove_dir_all(&crate_dir);
}

#[test]
fn generated_enum_fixture_compiles_and_runs() {
    let code_py = indoc::indoc! { r#"
        from enum import Enum, Flag, IntEnum, auto

        class Color(Enum):
            RED = "red"
            GREEN = "green"
            SCARLET = RED

        class OtherColor(Enum):
            RED = "other-red"

        class Mode(IntEnum):
            FAST = 1
            SLOW = 2

        class Permission(Flag):
            READ = auto()
            WRITE = auto()

        def paint(color: Color) -> Color:
            return color

        def describe(color: Color) -> str:
            return color.name

        def mode_value(mode: Mode) -> int:
            return int(mode)

        def default_permission() -> Permission:
            return Permission.READ
    "# };
    let generated_code = generate_bindings(code_py, "mod_bindgen_enum_runtime");

    let crate_dir = std::env::temp_dir().join(format!(
        "pyo3_bindgen_enum_runtime_{}_{}",
        std::process::id(),
        std::thread::current().name().unwrap_or("test")
    ));
    let _ = std::fs::remove_dir_all(&crate_dir);
    std::fs::create_dir_all(crate_dir.join("src")).unwrap();

    std::fs::write(
        crate_dir.join("Cargo.toml"),
        indoc::indoc! { r#"
            [package]
            name = "pyo3_bindgen_enum_runtime_smoke"
            version = "0.0.0"
            edition = "2021"
            publish = false

            [dependencies]
            pyo3 = { version = "0.29.0", features = ["auto-initialize"] }
        "# },
    )
    .unwrap();

    std::fs::write(
        crate_dir.join("src/lib.rs"),
        format!(
            r#"{generated_code}

#[cfg(test)]
mod tests {{
    use super::mod_bindgen_enum_runtime::{{self, Color, Mode}};
    use pyo3::{{IntoPyObject, types::PyAnyMethods}};

    #[test]
    fn generated_enum_bindings_run() -> pyo3::PyResult<()> {{
        pyo3::Python::attach(|py| {{
            mod_bindgen_enum_runtime::pyo3_embed_python_source_code(py)?;

            assert_eq!(Color::Red.as_py_name(), "RED");
            assert_eq!(Color::Scarlet, Color::Red);
            assert_eq!(Color::from_py_name("SCARLET")?, Color::Red);
            assert_eq!(mod_bindgen_enum_runtime::paint(py, &Color::Red)?, Color::Red);
            assert_eq!(mod_bindgen_enum_runtime::describe(py, &Color::Green)?, "GREEN");

            let py_alias = Color::Scarlet.into_pyobject(py)?;
            assert_eq!(py_alias.getattr(pyo3::intern!(py, "name"))?.extract::<String>()?, "RED");
            assert_eq!(py_alias.extract::<Color>()?, Color::Red);

            let wrong_enum_member = py
                .import("mod_bindgen_enum_runtime")?
                .getattr("OtherColor")?
                .getattr("RED")?;
            assert!(
                wrong_enum_member.extract::<Color>().is_err(),
                "a member of a different Python enum must not extract as Color",
            );
            assert!(
                pyo3::types::PyString::new(py, "RED").extract::<Color>().is_err(),
                "a bare member-name string must not extract as Color",
            );

            assert_eq!(Mode::from_py_name("SLOW")?, Mode::Slow);
            assert_eq!(mod_bindgen_enum_runtime::mode_value(py, &Mode::Fast)?, 1);

            let permission = mod_bindgen_enum_runtime::default_permission(py)?;
            assert_eq!(
                permission
                    .as_any(py)
                    .getattr(pyo3::intern!(py, "name"))?
                    .extract::<String>()?,
                "READ",
            );

            py.import("mod_bindgen_enum_runtime")?.delattr("Color")?;
            assert!(
                Color::Red.into_pyobject(py).is_err(),
                "failure to resolve the mirrored Python enum must remain an error",
            );
            Ok(())
        }})
    }}
}}
"#
        ),
    )
    .unwrap();

    let output = std::process::Command::new(std::env::var("CARGO").unwrap_or("cargo".to_owned()))
        .arg("test")
        .arg("--quiet")
        .current_dir(&crate_dir)
        .env("CARGO_TARGET_DIR", crate_dir.join("target"))
        .output()
        .unwrap();

    assert!(
        output.status.success(),
        "generated enum runtime smoke failed\nstatus: {}\nstdout:\n{}\nstderr:\n{}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let _ = std::fs::remove_dir_all(&crate_dir);
}

fn config_without_dedup() -> pyo3_bindgen_engine::Config {
    pyo3_bindgen_engine::Config::builder()
        .deduplicate_inherited_members(false)
        .build()
}

/// A block of `count` distinct instance methods, each with parameters and a docstring, so a
/// hierarchy sharing them clears the deduplication cost model's break-even by a wide margin
/// -- keeping the dedup tests robust to exact cost-constant tuning.
fn documented_methods(count: usize) -> String {
    (0..count)
        .map(|i| {
            format!(
                "    def m{i}(self, a: int, b: str, c: float) -> int:\n\
                \x20       \"\"\"Documentation for method m{i}: a reasonably long description so \
                the emitted method is substantial.\"\"\"\n\
                \x20       ...\n"
            )
        })
        .collect()
}

#[test]
fn live_deduplicates_inherited_members_via_supertraits() {
    // A deep hierarchy: `Base` carries the bulk of the members (enough to clear the cost
    // model's root-support break-even), inherited by `Mid` and `Leaf`. Deduplication should
    // share them through `*Methods` supertrait bounds rather than re-declaring them on
    // every subclass.
    let base_methods = documented_methods(20);
    let code = format!(
        "class Base:\n\
        {base_methods}\
        class Mid(Base):\n\
        \x20   def mid_only(self): ...\n\
        class Leaf(Mid):\n\
        \x20   def leaf_only(self): ...\n"
    );
    let dedup = generate_bindings(&code, "mod_dedup_deep");
    let flat = generate_bindings_with_config(&code, "mod_dedup_deep", config_without_dedup());

    // Deduplication gives subclasses a supertrait bound; the flat model leaves the trait
    // standalone.
    assert!(
        dedup.contains("pub trait MidMethods: "),
        "deduplicated Mid must inherit a supertrait:\n{dedup}"
    );
    assert!(
        dedup.contains("pub trait LeafMethods: "),
        "deduplicated Leaf must inherit a supertrait:\n{dedup}"
    );
    assert!(
        flat.contains("pub trait LeafMethods {") && flat.contains("pub trait MidMethods {"),
        "the flat model must leave every subclass trait standalone:\n{flat}"
    );
    assert!(
        !dedup.contains("pub trait LeafMethods {") && !dedup.contains("pub trait MidMethods {"),
        "deduplication must not leave a subclass trait standalone:\n{dedup}"
    );

    // Nothing is lost: `Leaf` implements its ancestors' traits, so an inherited member
    // like `m0` stays callable through them.
    assert!(
        dedup.contains("BaseMethods for Leaf"),
        "Leaf must implement BaseMethods so inherited members stay callable:\n{dedup}"
    );

    // Per-member reduplication factor: an inherited method is emitted only on its owner
    // under dedup (its `*Methods` declaration plus the owner's own inherent forwarder),
    // reached by every subclass through the supertrait -- but re-declared on all three
    // classes under the flat model. So the flat count is exactly 3x the dedup count. The
    // aggregate size check below would miss a *partial* drop (one subclass keeps the member)
    // that still nets smaller; this pins it exactly.
    let dedup_m0 = dedup.matches("fn m0<'py>").count();
    let flat_m0 = flat.matches("fn m0<'py>").count();
    assert!(
        dedup_m0 > 0,
        "m0 must still be emitted on its owner under dedup:\n{dedup}"
    );
    assert_eq!(
        flat_m0,
        3 * dedup_m0,
        "the flat model must re-declare m0 on all 3 classes, dedup only on its owner \
         (dedup {dedup_m0} vs flat {flat_m0})"
    );

    // Strict size win for a deep hierarchy.
    assert!(
        dedup.len() < flat.len(),
        "deduplicated output ({}) must be smaller than the flat output ({})",
        dedup.len(),
        flat.len()
    );
}

#[test]
fn live_keeps_an_isolated_class_on_the_flat_model() {
    // A class with no in-scope base and no in-scope subclass cannot exploit the
    // deduplicated object model, so it stays flat even with deduplication enabled -- and
    // the whole module is byte-identical to the non-deduplicated build (zero overhead).
    let code = indoc::indoc! { r#"
        class Standalone:
            def solo(self): ...
            def only(self): ...
    "# };
    let dedup = generate_bindings(code, "mod_dedup_isolated");
    let flat = generate_bindings_with_config(code, "mod_dedup_isolated", config_without_dedup());

    assert!(
        dedup.contains("pub trait StandaloneMethods {"),
        "an isolated class must stay on the flat model:\n{dedup}"
    );
    assert_eq!(
        dedup, flat,
        "an all-isolated module must be byte-identical with deduplication on or off"
    );
}

#[test]
fn live_dedup_keeps_inherited_static_class_and_constructor_members() {
    // A deduplicated subclass inherits INSTANCE methods through the `*Methods` supertrait,
    // but static methods, class methods and the constructor (`__init__`) lower to INHERENT
    // items that Rust does not inherit across newtypes. They must therefore stay
    // re-declared on the subclass -- dropping them would silently make them uncallable
    // (e.g. a subclass with no own `__init__` would lose its constructor). Regression test
    // for that member-loss bug.
    let instance_methods = documented_methods(20);
    let code = format!(
        "class Base:\n\
        \x20   def __init__(self, x: int): ...\n\
        \x20   @staticmethod\n\
        \x20   def make() -> int: ...\n\
        \x20   @classmethod\n\
        \x20   def from_thing(cls, t: int): ...\n\
        {instance_methods}\
        class Derived(Base):\n\
        \x20   def own(self): ...\n\
        class Derived2(Base):\n\
        \x20   def own2(self): ...\n"
    );
    let dedup = generate_bindings(&code, "mod_dedup_ctor");

    // The subclasses are deduplicated (their instance methods come through the supertrait).
    assert!(
        dedup.contains("pub trait DerivedMethods: "),
        "Derived must be deduplicated for this test to be meaningful:\n{dedup}"
    );
    assert!(
        dedup.contains("BaseMethods for Derived"),
        "Derived must inherit Base's instance methods via the supertrait:\n{dedup}"
    );

    // The inherited constructor / static / class methods must appear on Base AND on both
    // deduplicated subclasses (3 occurrences each) -- they are re-declared, never dropped,
    // because they lower to inherent items Rust does not inherit across newtypes.
    for (name, kind) in [
        ("new", "constructor"),
        ("make", "static method"),
        ("from_thing", "class method"),
    ] {
        let count = dedup.matches(&format!("pub fn {name}<'py>")).count();
        assert_eq!(
            count, 3,
            "inherited {kind} `{name}` must stay on both deduplicated subclasses \
             (Base + Derived + Derived2 = 3 occurrences), found {count}:\n{dedup}"
        );
    }
}

/// `count` no-parameter methods each carrying a large docstring, so documentation dominates
/// their emitted size. A hierarchy sharing them shrinks dramatically with docs on but barely
/// at all with docs off -- the case the cost model must not misjudge into a size increase.
fn big_doc_methods(count: usize) -> String {
    let doc = "x".repeat(2000);
    (0..count)
        .map(|i| {
            format!("    def m{i}(self) -> int:\n        \"\"\"{doc}\"\"\"\n        return {i}\n")
        })
        .collect()
}

#[test]
fn live_dedup_never_grows_a_docs_disabled_build() {
    // Regression for the strict-win violation: `estimated_flat_size` used the RAW docstring
    // length and ignored `generate_docs`, so with documentation disabled the cost model
    // over-credited phantom docstring bytes the flat model never emits and could deduplicate
    // a hierarchy whose real (doc-less) saving does not clear the root-support block --
    // enlarging the output. These big-docstring, no-parameter methods shrink under dedup
    // with docs on, but with docs off dedup must decline rather than grow.
    let methods = big_doc_methods(20);
    let code = format!("class Base:\n{methods}class Sub(Base):\n\x20   def sub_only(self): ...\n");

    // Docs on: the hierarchy still deduplicates and shrinks.
    let dedup_docs = generate_bindings(&code, "mod_bigdoc");
    let flat_docs = generate_bindings_with_config(&code, "mod_bigdoc", config_without_dedup());
    assert!(
        dedup_docs.len() < flat_docs.len(),
        "with docs on, the big-docstring hierarchy must shrink under dedup (dedup {} vs flat {})",
        dedup_docs.len(),
        flat_docs.len()
    );

    // Docs off: the real saving is tiny, so dedup must never enlarge the output.
    let docs_off_dedup = pyo3_bindgen_engine::Config::builder()
        .generate_docs(false)
        .build();
    let docs_off_flat = pyo3_bindgen_engine::Config::builder()
        .generate_docs(false)
        .deduplicate_inherited_members(false)
        .build();
    let dedup = generate_bindings_with_config(&code, "mod_bigdoc", docs_off_dedup);
    let flat = generate_bindings_with_config(&code, "mod_bigdoc", docs_off_flat);
    assert!(
        dedup.len() <= flat.len(),
        "with documentation disabled, deduplication must never enlarge the output \
         (dedup {} vs flat {} bytes)",
        dedup.len(),
        flat.len()
    );
}

#[test]
fn live_dedup_does_not_overcount_whitespace_collapsed_docstrings() {
    // The other half of the strict-win fix (and the originally reproduced case): docstrings
    // dominated by whitespace runs, which `format_docstring` collapses to almost nothing
    // before emission. The cost model must credit the *emitted* (collapsed) size, not the
    // raw docstring length -- else it over-credits the saving and deduplicates a hierarchy
    // whose real emission is tiny, enlarging the output.
    let pad = " ".repeat(4000);
    let methods: String = (0..4)
        .map(|i| format!("    def m{i}(self):\n        \"\"\"A{pad}B\"\"\"\n        ...\n"))
        .collect();
    let code = format!("class Base:\n{methods}class Sub(Base):\n\x20   def sub_only(self): ...\n");
    let dedup = generate_bindings(&code, "mod_ws_doc");
    let flat = generate_bindings_with_config(&code, "mod_ws_doc", config_without_dedup());
    assert!(
        dedup.len() <= flat.len(),
        "whitespace-collapsed docstrings must not be over-counted into a size increase \
         (dedup {} vs flat {})",
        dedup.len(),
        flat.len()
    );
}

#[test]
fn live_dedup_declines_a_marginal_hierarchy_and_stays_flat() {
    // An in-scope hierarchy whose members are trivial (no docstrings, no parameters) saves
    // too little to clear the one-time root-support block, so the strict-win gate must
    // decline to deduplicate it, leaving the output byte-identical to the non-deduplicated
    // build. Guards the global `total_beneficial > ROOT_SUPPORT_COST` threshold: deleting it
    // would let this marginal hierarchy grow by the root block.
    let code = indoc::indoc! { r#"
        class Base:
            def a(self): ...
            def b(self): ...
        class Sub(Base):
            def c(self): ...
    "# };
    let dedup = generate_bindings(code, "mod_marginal");
    let flat = generate_bindings_with_config(code, "mod_marginal", config_without_dedup());
    assert_eq!(
        dedup, flat,
        "a marginal (trivial-member) hierarchy must decline dedup and stay byte-identical"
    );
}

#[test]
fn live_dedup_emits_no_root_support_when_classes_disabled() {
    // With class generation disabled the deduplication pass must not run: it would mark
    // participants and emit the (now dead) root-support block, growing the output over the
    // classes-disabled baseline.
    let methods = documented_methods(20);
    let code = format!("class Base:\n{methods}class Sub(Base):\n\x20   def sub_only(self): ...\n");
    let cfg = pyo3_bindgen_engine::Config::builder()
        .generate_classes(false)
        .build();
    let generated = generate_bindings_with_config(&code, "mod_no_classes", cfg);
    assert!(
        !generated.contains("trait PyObjectBase"),
        "a classes-disabled build must not emit the root-support trait:\n{generated}"
    );
    assert!(
        !generated.contains("pub struct Base"),
        "a classes-disabled build must not emit any class:\n{generated}"
    );
}

#[test]
fn live_dedup_rejects_a_module_named_like_the_root_trait() {
    // A top-level module named `PyObjectBase` collides with the synthetic root trait emitted
    // for a deduplicating hierarchy. This must be rejected at generation time -- as the
    // external-IR path already does -- not silently emitted as a colliding `pub trait` +
    // `pub mod` at the crate root (E0428).
    let methods = documented_methods(20);
    let code = format!("class Base:\n{methods}class Sub(Base):\n\x20   def sub_only(self): ...\n");
    let result = pyo3_bindgen_engine::Codegen::new(pyo3_bindgen_engine::Config::default())
        .module_from_str(&code, "PyObjectBase")
        .unwrap()
        .generate();
    assert!(
        result.is_err(),
        "a module named like the root-support trait must be rejected when its classes \
         deduplicate"
    );
}

#[test]
fn live_dedup_hierarchy_compiles_and_runs() {
    // The live deduplicated object model (member drops derived from `__mro__`) is otherwise
    // only string-matched. Compile and RUN a Base -> Mid -> Leaf hierarchy and call an
    // inherited instance method on a `Leaf`, proving the dropped members stay reachable
    // through the `*Methods` supertraits (a wrong drop would be an E0599 / missing method).
    let padding = documented_methods(20);
    let code_py = format!(
        "class Base:\n\
        \x20   def __init__(self, start: int):\n\
        \x20       self._n = start\n\
        \x20   def base_value(self) -> int:\n\
        \x20       return self._n\n\
        {padding}\
        class Mid(Base):\n\
        \x20   def mid_tag(self) -> str:\n\
        \x20       return \"mid\"\n\
        class Leaf(Mid):\n\
        \x20   def leaf_tag(self) -> str:\n\
        \x20       return \"leaf\"\n"
    );
    let generated_code = generate_bindings(&code_py, "mod_dedup_rt");
    // Sanity: the hierarchy actually deduplicated (else it would not exercise inheritance).
    assert!(
        generated_code.contains("BaseMethods for Leaf"),
        "Leaf must inherit BaseMethods for this test to be meaningful:\n{generated_code}"
    );

    let crate_dir = std::env::temp_dir().join(format!(
        "pyo3_bindgen_dedup_rt_{}_{}",
        std::process::id(),
        std::thread::current().name().unwrap_or("test")
    ));
    let _ = std::fs::remove_dir_all(&crate_dir);
    std::fs::create_dir_all(crate_dir.join("src")).unwrap();
    std::fs::write(
        crate_dir.join("Cargo.toml"),
        indoc::indoc! { r#"
            [package]
            name = "pyo3_bindgen_dedup_rt_smoke"
            version = "0.0.0"
            edition = "2021"
            publish = false

            [dependencies]
            pyo3 = { version = "0.29.0", features = ["auto-initialize"] }
        "# },
    )
    .unwrap();
    std::fs::write(
        crate_dir.join("src/lib.rs"),
        format!(
            r#"{generated_code}

#[cfg(test)]
mod tests {{
    use super::mod_dedup_rt::{{self, Leaf, BaseMethods, MidMethods}};

    #[test]
    fn deduplicated_hierarchy_runs() -> pyo3::PyResult<()> {{
        pyo3::Python::attach(|py| {{
            mod_dedup_rt::pyo3_embed_python_source_code(py)?;
            let leaf = Leaf::new(py, 10)?;
            // Inherited from Base (dropped from Leaf, reached via the BaseMethods supertrait).
            assert_eq!(leaf.base_value(py)?, 10);
            // Inherited from Mid (via the MidMethods supertrait).
            assert_eq!(leaf.mid_tag(py)?, "mid");
            // Leaf's own method (inherent forwarder).
            assert_eq!(leaf.leaf_tag(py)?, "leaf");
            Ok(())
        }})
    }}
}}
"#
        ),
    )
    .unwrap();

    let output = std::process::Command::new(std::env::var("CARGO").unwrap_or("cargo".to_owned()))
        .arg("test")
        .arg("--quiet")
        .current_dir(&crate_dir)
        .env("CARGO_TARGET_DIR", crate_dir.join("target"))
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "deduplicated hierarchy runtime smoke failed\nstatus: {}\nstdout:\n{}\nstderr:\n{}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let _ = std::fs::remove_dir_all(&crate_dir);
}

/// Python source with enough shape variety (classes, inheritance, enums, defaults,
/// docstrings with escapes and non-ASCII) that its token stream exercises every rendering
/// path the streamed hash must reproduce.
const NONTRIVIAL_SOURCE: &str = indoc::indoc! { r#"
    from enum import Enum

    class Color(Enum):
        """A palette with "quotes", a backslash \\ and non-ASCII: αβγ."""
        RED = 1
        GREEN = 2

    class Base:
        def describe(self, verbose: bool = False) -> str: ...

    class Derived(Base):
        tag: str = "derived"
        def scale(self, factor: float = 1.5, *args: int, **kwargs: str) -> list[float]: ...

    def free_function(values: list[int], lookup: dict[str, float]) -> tuple[int, ...]: ...
"# };

/// The `token_stream` output metadata is produced by streaming the token stream's
/// `Display` rendering through the hasher rather than materializing it. Pin that path to
/// the semantics it replaced -- `stable_hash(tokens.to_string().as_bytes())` paired with
/// `tokens.to_string().len()` -- so a future `proc_macro2` whose rendering (or whose
/// `Formatter` usage) drifts cannot silently change reported hashes.
#[test]
fn token_stream_output_hash_matches_materialized_rendering() {
    let generated = pyo3_bindgen_engine::Codegen::default()
        .module_from_str(NONTRIVIAL_SOURCE, "mod_bindgen_streamed_hash")
        .unwrap()
        .generate_with_report()
        .unwrap();

    let materialized = generated.tokens.to_string();
    // Guard against the oracle degenerating into a trivial stream.
    assert!(
        materialized.len() > 1000,
        "expected a nontrivial token stream, got {} bytes",
        materialized.len()
    );

    assert_eq!(generated.report.outputs.len(), 1);
    let output = &generated.report.outputs[0];
    assert_eq!(output.kind, "token_stream");
    assert_eq!(
        output.hash,
        pyo3_bindgen_engine::stable_hash(materialized.as_bytes()),
        "streamed hash must equal the hash of the materialized rendering"
    );
    assert_eq!(
        output.bytes,
        materialized.len(),
        "reported byte count must equal the materialized rendering's length"
    );
}

/// `generate` skips the token-stream output metadata that `generate_with_report` collects.
/// That knob is report-only, so it must not reach emission: both entry points must produce
/// byte-identical bindings for the same input.
#[test]
fn generate_matches_generate_with_report_tokens() {
    let without_report = pyo3_bindgen_engine::Codegen::default()
        .module_from_str(NONTRIVIAL_SOURCE, "mod_bindgen_report_knob")
        .unwrap()
        .generate()
        .unwrap();
    let with_report = pyo3_bindgen_engine::Codegen::default()
        .module_from_str(NONTRIVIAL_SOURCE, "mod_bindgen_report_knob")
        .unwrap()
        .generate_with_report()
        .unwrap();

    assert_eq!(without_report.to_string(), with_report.tokens.to_string());
    // The report-only difference the knob is allowed to make.
    assert_eq!(with_report.report.outputs.len(), 1);
}
