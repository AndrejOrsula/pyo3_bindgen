//! Build script of the macros: exposes the `cfg` flags of `PyO3` and selects extension-module mode.

use std::env;

fn main() {
    // Expose #[cfg] flags of pyo3
    pyo3_build_config::use_pyo3_cfgs();

    println!("cargo:rerun-if-env-changed=PYO3_BUILD_EXTENSION_MODULE");
    println!("cargo:rustc-check-cfg=cfg(pyo3_bindgen_extension_module)");
    // Match PyO3: any value, including an empty one, selects extension-module mode.
    if env::var_os("PYO3_BUILD_EXTENSION_MODULE").is_some() {
        println!("cargo:rustc-cfg=pyo3_bindgen_extension_module");
    }
}
