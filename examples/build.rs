use pyo3_bindgen::Codegen;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    println!("cargo:rerun-if-changed=typed_wrapper.py");
    // Live generation imports through the interpreter PyO3 selected; these inputs choose
    // that interpreter or its import paths. PATH stays untracked: this script never
    // searches it for an interpreter.
    for name in [
        "PYO3_PYTHON",
        "PYO3_ENVIRONMENT_SIGNATURE",
        "PYTHONPATH",
        "PYTHONHOME",
        "VIRTUAL_ENV",
        "CONDA_PREFIX",
    ] {
        println!("cargo:rerun-if-env-changed={name}");
    }
    Codegen::default()
        .module_names(["os", "posixpath", "sys"])?
        .module_from_str(
            &std::fs::read_to_string("typed_wrapper.py")?,
            "typed_wrapper",
        )?
        .build(format!("{}/bindings.rs", std::env::var("OUT_DIR")?))?;
    Ok(())
}
