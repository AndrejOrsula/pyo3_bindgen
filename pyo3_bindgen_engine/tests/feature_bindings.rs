#![cfg(any(feature = "num-complex", feature = "numpy"))]

#[cfg(feature = "numpy")]
use pyo3_bindgen_engine::ClassIr;
use pyo3_bindgen_engine::{
    Codegen, FunctionIr, FunctionKindIr, ModuleIr, ParameterIr, ParameterKindIr, SchemaIr,
};
use std::path::PathBuf;

struct TempCrateDir(PathBuf);

impl Drop for TempCrateDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn generated_function(annotation: &str) -> String {
    let module = ModuleIr {
        name: "feature_types".to_owned(),
        docstring: None,
        is_package: false,
        classes: vec![],
        enums: vec![],
        functions: vec![FunctionIr {
            name: "feature_types.echo".to_owned(),
            kind: FunctionKindIr::Function,
            params: vec![ParameterIr {
                name: "value".to_owned(),
                kind: ParameterKindIr::PositionalOrKeyword,
                annotation: annotation.to_owned(),
                has_default: false,
            }],
            return_type: annotation.to_owned(),
            docstring: None,
        }],
        properties: vec![],
        submodules: vec![],
        prelude: vec![],
        imports: vec![],
        type_vars: vec![],
    };
    let tokens = Codegen::default()
        .modules_from_ir(SchemaIr {
            modules: vec![module],
        })
        .unwrap()
        .generate()
        .unwrap();
    prettyplease::unparse(&syn::parse2(tokens).unwrap())
}

fn assert_generated_crate_checks(name: &str, fixture: &str, generated: &str) {
    let unique = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let crate_dir = std::env::temp_dir().join(format!(
        "pyo3_bindgen_{name}_{}_{}",
        std::process::id(),
        unique,
    ));
    let _ = std::fs::remove_dir_all(&crate_dir);
    let _crate_dir = TempCrateDir(crate_dir.clone());
    std::fs::create_dir_all(crate_dir.join("src")).unwrap();
    let fixture_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(fixture);
    for file in ["Cargo.toml", "Cargo.lock"] {
        std::fs::copy(fixture_dir.join(file), crate_dir.join(file)).unwrap();
    }
    std::fs::write(crate_dir.join("src/lib.rs"), generated).unwrap();

    let output =
        std::process::Command::new(std::env::var("CARGO").unwrap_or_else(|_| "cargo".to_owned()))
            .arg("check")
            .arg("--quiet")
            .arg("--locked")
            .current_dir(&crate_dir)
            .env("CARGO_TARGET_DIR", crate_dir.join("target"))
            .output()
            .unwrap();
    assert!(
        output.status.success(),
        "generated feature fixture failed\nstatus: {}\nstdout:\n{}\nstderr:\n{}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    );
}

#[cfg(feature = "num-complex")]
#[test]
fn generated_num_complex_binding_compiles_for_consumers() {
    let generated = generated_function("complex");
    assert!(generated.contains("::num_complex::Complex64"));
    assert_generated_crate_checks(
        "pyo3_bindgen_num_complex_fixture",
        "num_complex_consumer",
        &generated,
    );
}

#[cfg(feature = "numpy")]
#[test]
fn generated_numpy_binding_compiles_for_consumers() {
    let generated = generated_function("numpy.ndarray");
    assert!(generated.contains("::numpy::PyUntypedArray"));
    assert_generated_crate_checks("pyo3_bindgen_numpy_fixture", "numpy_consumer", &generated);
}

#[cfg(feature = "numpy")]
#[test]
fn local_ndarray_class_wins_over_numpy_adapter() {
    let module = ModuleIr {
        name: "pkg".to_owned(),
        docstring: None,
        is_package: false,
        classes: vec![ClassIr {
            name: "pkg.ndarray".to_owned(),
            base_classes: vec![],
            docstring: None,
            methods: vec![],
            properties: vec![],
        }],
        enums: vec![],
        functions: vec![FunctionIr {
            name: "pkg.echo".to_owned(),
            kind: FunctionKindIr::Function,
            params: vec![ParameterIr {
                name: "value".to_owned(),
                kind: ParameterKindIr::PositionalOrKeyword,
                annotation: "pkg.ndarray".to_owned(),
                has_default: false,
            }],
            return_type: "pkg.ndarray".to_owned(),
            docstring: None,
        }],
        properties: vec![],
        submodules: vec![],
        prelude: vec![],
        imports: vec![],
        type_vars: vec![],
    };

    let tokens = Codegen::default()
        .modules_from_ir(SchemaIr {
            modules: vec![module],
        })
        .unwrap()
        .generate()
        .unwrap()
        .to_string();

    assert!(tokens.contains("p_value : & ndarray"), "{tokens}");
    assert!(!tokens.contains("numpy :: PyUntypedArray"), "{tokens}");
}
