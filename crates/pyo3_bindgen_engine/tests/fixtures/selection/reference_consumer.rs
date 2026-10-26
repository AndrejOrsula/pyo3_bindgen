include!("bindings.rs");

use pyo3::prelude::*;
use pyo3::types::PyModule;
use std::ffi::CString;

fn main() -> PyResult<()> {
    Python::attach(|py| {
        PyModule::from_code(
            py,
            &CString::new(include_str!("setup.py"))
                .expect("embedded setup.py fixture must contain no NUL bytes"),
            pyo3::ffi::c_str!("setup.py"),
            pyo3::ffi::c_str!("setup"),
        )?;
        let a = py.import("pkg.a")?;
        let b = py.import("pkg.b")?;
        let a_item = pkg::a::Item::from_py_any(a.getattr("Item")?.call0()?)?;
        let b_item = pkg::b::Item::from_py_any(b.getattr("Item")?.call0()?)?;
        let child = pkg::b::B::from_py_any(b.getattr("B")?.call0()?)?;
        let diamond = pkg::b::D::from_py_any(b.getattr("D")?.call0()?)?;

        let returned: pkg::a::Item = pkg::a::AMethods::foo(&child, py, &a_item)?;
        assert!(returned.bind(py).is(a_item.bind(py)));
        let returned: pkg::b::Item = child.bar(py, &b_item)?;
        assert!(returned.bind(py).is(b_item.bind(py)));
        let returned: pkg::a::Item = diamond.foo(py, &a_item)?;
        assert!(returned.bind(py).is(a_item.bind(py)));
        let returned: pkg::a::Item = pkg::exports::echo(py, &a_item)?;
        assert!(returned.bind(py).is(a_item.bind(py)));
        let returned: pkg::a::Item = pkg::exports::via_module(py, &a_item)?;
        assert!(returned.bind(py).is(a_item.bind(py)));
        Ok(())
    })
}
