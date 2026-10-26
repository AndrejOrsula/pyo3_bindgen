include!("bindings.rs");

use pyo3::prelude::*;
use pyo3::types::{PyAnyMethods, PyModule};
use std::ffi::CString;

use live_candidates_pkg::b::BMethods;

fn install_modules(py: Python<'_>) -> PyResult<()> {
    PyModule::from_code(
        py,
        &CString::new(include_str!("setup.py"))
            .expect("setup.py fixture must not contain NUL bytes"),
        c"live_candidates_setup.py",
        c"live_candidates_setup",
    )?;
    Ok(())
}

fn main() -> PyResult<()> {
    Python::attach(|py| {
        install_modules(py)?;
        let module = py.import("live_candidates_pkg.b")?;
        let item_object = module.getattr("Item")?.call0()?;
        let child = live_candidates_pkg::b::B::from_py_any(module.getattr("B")?.call0()?)?;

        #[cfg(feature = "typed")]
        {
            let item = live_candidates_pkg::b::Item::from_py_any(item_object.clone())?;
            let returned: live_candidates_pkg::b::Item = child.bar(py, &item)?;
            assert!(returned.bind(py).is(item.bind(py)));
        }

        #[cfg(not(feature = "typed"))]
        {
            let returned = child.bar(py, item_object.clone())?;
            assert!(returned.is(&item_object));
        }

        let events: Vec<(String, String, String)> = py
            .import("live_candidates_pkg")?
            .getattr("events")?
            .extract()?;
        assert!(
            events.iter().any(|event| {
                event.0 == "B.bar"
                    && event.1 == "live_candidates_pkg.b"
                    && event.2 == "live_candidates_pkg.b"
            }),
            "B.bar must dispatch to B.bar"
        );
        Ok(())
    })
}
