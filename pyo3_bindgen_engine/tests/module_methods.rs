#[test]
fn module_level_bound_method_generates_function_binding() {
    let generated = pyo3_bindgen_engine::Codegen::default()
        .module_from_str(
            indoc::indoc! { r#"
                class Counter:
                    def increment(self, value: int) -> int:
                        return value + 1

                counter = Counter()
                bound_increment = counter.increment
            "# },
            "mod_bindgen_bound_method",
        )
        .unwrap()
        .generate_with_report()
        .unwrap();

    let generated_code =
        prettyplease::unparse(&syn::parse_str(&generated.tokens.to_string()).unwrap());
    assert!(
        generated_code.contains("pub fn bound_increment"),
        "generated bindings did not expose the bound method:\n{generated_code}"
    );
    assert!(!generated.report.diagnostics.iter().any(|diagnostic| {
        diagnostic.code == "module_method_skipped"
            && diagnostic.path.as_deref() == Some("mod_bindgen_bound_method.bound_increment")
    }));
}

#[test]
fn stdlib_random_bound_methods_generate_function_bindings() {
    let generated = pyo3_bindgen_engine::Codegen::default()
        .module_name("random")
        .unwrap()
        .generate()
        .unwrap();
    let generated_code = prettyplease::unparse(&syn::parse_str(&generated.to_string()).unwrap());

    for function_name in ["choice", "seed", "shuffle"] {
        assert!(
            generated_code.contains(&format!("pub fn {function_name}")),
            "generated random bindings did not expose `{function_name}`"
        );
    }
}

#[test]
fn external_ir_module_method_remains_an_unsupported_diagnostic() {
    use pyo3_bindgen_engine::{
        FunctionIr, FunctionKindIr, MethodKindIr, ModuleIr, ParameterIr, ParameterKindIr, SchemaIr,
    };

    let generated = pyo3_bindgen_engine::Codegen::default()
        .modules_from_ir(SchemaIr {
            modules: vec![ModuleIr {
                name: "unsupported".to_owned(),
                docstring: None,
                is_package: false,
                classes: vec![],
                enums: vec![],
                functions: vec![FunctionIr {
                    name: "unsupported.bound".to_owned(),
                    kind: FunctionKindIr::Method {
                        method_type: MethodKindIr::Instance,
                    },
                    params: vec![ParameterIr {
                        name: "self".to_owned(),
                        kind: ParameterKindIr::PositionalOrKeyword,
                        annotation: String::new(),
                        has_default: false,
                    }],
                    return_type: String::new(),
                    docstring: None,
                }],
                properties: vec![],
                submodules: vec![],
                prelude: vec![],
                imports: vec![],
                type_vars: vec![],
            }],
        })
        .unwrap()
        .generate_with_report()
        .unwrap();

    assert!(generated.report.diagnostics.iter().any(|diagnostic| {
        diagnostic.code == "module_method_skipped"
            && diagnostic.path.as_deref() == Some("unsupported.bound")
    }));
}

#[test]
fn generated_module_bound_methods_compile_and_run() {
    let generated = pyo3_bindgen_engine::Codegen::default()
        .module_from_str(
            indoc::indoc! { r#"
                class Counter:
                    def increment(self, value: int) -> int:
                        return value + 1

                counter = Counter()
                bound_increment = counter.increment
            "# },
            "mod_bindgen_bound_method_runtime",
        )
        .unwrap()
        .module_name("random")
        .unwrap()
        .generate()
        .unwrap();
    let generated_code = prettyplease::unparse(&syn::parse2(generated).unwrap());

    let unique = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let crate_dir = std::env::temp_dir().join(format!(
        "pyo3_bindgen_module_methods_runtime_{}_{}",
        std::process::id(),
        unique
    ));
    let _ = std::fs::remove_dir_all(&crate_dir);
    std::fs::create_dir_all(crate_dir.join("src")).unwrap();

    std::fs::write(
        crate_dir.join("Cargo.toml"),
        indoc::indoc! { r#"
            [package]
            name = "pyo3_bindgen_module_methods_runtime"
            version = "0.0.0"
            edition = "2021"
            publish = false

            [dependencies]
            pyo3 = { version = "=0.29.0", features = ["auto-initialize"] }
        "# },
    )
    .unwrap();
    std::fs::write(
        crate_dir.join("src/lib.rs"),
        format!(
            r#"{generated_code}

#[cfg(test)]
mod tests {{
    use pyo3::types::PyAnyMethods;

    #[test]
    fn bound_methods_run() -> pyo3::PyResult<()> {{
        pyo3::Python::attach(|py| {{
            crate::mod_bindgen_bound_method_runtime::pyo3_embed_python_source_code(py)?;
            assert_eq!(
                crate::mod_bindgen_bound_method_runtime::bound_increment(py, 41)?,
                42,
            );

            let values = pyo3::types::PyList::new(py, [1_i64, 2, 3])?;
            assert!(crate::random::seed(py, 1234_i64, 2_i64)?.is_none());
            let choice = crate::random::choice(py, &values)?.extract::<i64>()?;
            assert!([1_i64, 2, 3].contains(&choice));
            assert!(crate::random::shuffle(py, &values, Option::<i64>::None)?.is_none());

            let mut shuffled = values.extract::<Vec<i64>>()?;
            shuffled.sort_unstable();
            assert_eq!(shuffled, vec![1_i64, 2, 3]);
            Ok(())
        }})
    }}
}}
"#
        ),
    )
    .unwrap();

    let output =
        std::process::Command::new(std::env::var("CARGO").unwrap_or_else(|_| "cargo".to_owned()))
            .arg("test")
            .arg("--quiet")
            .arg("--offline")
            .current_dir(&crate_dir)
            .env("CARGO_TARGET_DIR", crate_dir.join("target"))
            .output()
            .unwrap();

    assert!(
        output.status.success(),
        "generated module-method runtime smoke failed\nstatus: {}\nstdout:\n{}\nstderr:\n{}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let _ = std::fs::remove_dir_all(&crate_dir);
}
