include!("bindings.rs");

use pyo3::prelude::*;
use pyo3::types::{PyAnyMethods, PyModule};
use std::ffi::CString;

#[cfg(feature = "deduplicated")]
use live_candidates_pkg::a::AMethods;
#[cfg(not(feature = "deduplicated"))]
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
        let a = py.import("live_candidates_pkg.a")?;
        let b = py.import("live_candidates_pkg.b")?;
        let a_object = a.getattr("Item")?.call0()?;
        let b_object = b.getattr("Item")?.call0()?;
        let child = live_candidates_pkg::b::B::from_py_any(b.getattr("B")?.call0()?)?;

        #[cfg(feature = "typed")]
        {
            let a_item = live_candidates_pkg::a::Item::from_py_any(a_object.clone())?;
            let b_item = live_candidates_pkg::b::Item::from_py_any(b_object.clone())?;

            #[cfg(feature = "deduplicated")]
            {
                let inherited: live_candidates_pkg::a::Item =
                    live_candidates_pkg::a::AMethods::foo(&child, py, &a_item)?;
                assert!(inherited.bind(py).is(a_item.bind(py)));
            }

            #[cfg(not(feature = "deduplicated"))]
            {
                let shadow: live_candidates_pkg::b::Item = child.foo(py, &b_item)?;
                assert!(shadow.bind(py).is(b_item.bind(py)));
            }

            let bar: live_candidates_pkg::b::Item = child.bar(py, &b_item)?;
            assert!(bar.bind(py).is(b_item.bind(py)));
        }

        #[cfg(not(feature = "typed"))]
        {
            #[cfg(feature = "deduplicated")]
            {
                let inherited =
                    live_candidates_pkg::a::AMethods::foo(&child, py, a_object.clone())?;
                assert!(inherited.is(&a_object));
            }

            #[cfg(not(feature = "deduplicated"))]
            {
                let shadow = child.foo(py, b_object.clone())?;
                assert!(shadow.is(&b_object));
            }

            let bar = child.bar(py, b_object.clone())?;
            assert!(bar.is(&b_object));
        }

        let events: Vec<(String, String, String)> = py
            .import("live_candidates_pkg")?
            .getattr("events")?
            .extract()?;
        #[cfg(feature = "deduplicated")]
        assert!(
            events.iter().any(|event| {
                event.0 == "B.foo"
                    && event.1 == "live_candidates_pkg.b"
                    && event.2 == "live_candidates_pkg.a"
            }),
            "deduplicated B.foo must dispatch to A.foo"
        );
        #[cfg(not(feature = "deduplicated"))]
        assert!(
            events.iter().any(|event| {
                event.0 == "B.foo"
                    && event.1 == "live_candidates_pkg.b"
                    && event.2 == "live_candidates_pkg.b"
            }),
            "flat B.foo must dispatch to B.foo"
        );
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
