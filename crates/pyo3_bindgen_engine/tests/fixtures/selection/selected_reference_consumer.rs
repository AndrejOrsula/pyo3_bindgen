include!("bindings.rs");

use pyo3::prelude::*;

fn main() -> PyResult<()> {
    Python::attach(|py| {
        pyo3::types::PyModule::from_code(
            py,
            &std::ffi::CString::new(include_str!("setup.py"))
                .expect("embedded setup.py fixture must contain no NUL bytes"),
            pyo3::ffi::c_str!("setup.py"),
            pyo3::ffi::c_str!("setup"),
        )?;
        let a = py.import("pkg.a")?;
        let b = py.import("pkg.b")?;
        let a_object = a.getattr("Item")?.call0()?;
        let b_object = b.getattr("Item")?.call0()?;
        let child = pkg::b::B::from_py_any(b.getattr("B")?.call0()?)?;
        let diamond = pkg::b::D::from_py_any(b.getattr("D")?.call0()?)?;

        #[cfg(feature = "typed")]
        {
            let a_item = pkg::a::Item::from_py_any(a_object.clone())?;
            let b_item = pkg::b::Item::from_py_any(b_object.clone())?;
            let returned: pkg::a::Item = pkg::a::AMethods::foo(&child, py, &a_item)?;
            assert!(returned.bind(py).is(&a_object));
            let returned: pkg::b::Item = child.bar(py, &b_item)?;
            assert!(returned.bind(py).is(&b_object));
            let returned: pkg::a::Item = diamond.foo(py, &a_item)?;
            assert!(returned.bind(py).is(&a_object));
            let returned: pkg::a::Item = pkg::exports::echo(py, &a_item)?;
            assert!(returned.bind(py).is(&a_object));
            let returned: pkg::a::Item = pkg::exports::via_module(py, &a_item)?;
            assert!(returned.bind(py).is(&a_object));
            #[cfg(feature = "coexisting")]
            {
                let created = pkg::exports::PublicItem(py)?;
                let imported: pkg::exports::PublicItem = pkg::a::Item::from_py_any(created)?;
                assert!(imported.bind(py).is_instance(&a.getattr("Item")?)?);
            }
        }
        #[cfg(not(feature = "typed"))]
        {
            assert!(pkg::a::AMethods::foo(&child, py, &a_object)?.is(&a_object));
            assert!(child.bar(py, &b_object)?.is(&b_object));
            assert!(diamond.foo(py, &a_object)?.is(&a_object));
            assert!(pkg::exports::echo(py, &a_object)?.is(&a_object));
            assert!(pkg::exports::via_module(py, &a_object)?.is(&a_object));
        }
        Ok(())
    })
}
