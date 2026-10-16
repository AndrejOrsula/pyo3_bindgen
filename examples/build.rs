use pyo3_bindgen::Codegen;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    println!("cargo:rerun-if-changed=typed_wrapper.py");
    for name in ["PYO3_PYTHON", "PYTHONPATH", "PYTHONHOME", "VIRTUAL_ENV"] {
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
