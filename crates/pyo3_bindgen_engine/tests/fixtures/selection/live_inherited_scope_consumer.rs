include!("bindings.rs");

use live_baseline_pkg::b::BMethods;
use pyo3::prelude::*;
use pyo3::types::PyModule;
use std::ffi::CString;

fn main() -> PyResult<()> {
    Python::attach(|py| {
        PyModule::from_code(
            py,
            &CString::new(include_str!("setup.py"))
                .expect("embedded setup.py fixture must contain no NUL bytes"),
            pyo3::ffi::c_str!("live_inherited_scope_setup.py"),
            pyo3::ffi::c_str!("live_inherited_scope_setup"),
        )?;

        let a = py.import("live_baseline_pkg.a")?;
        let b = py.import("live_baseline_pkg.b")?;
        let a_item = live_baseline_pkg::a::Item::from_py_any(a.getattr("Item")?.call0()?)?;
        let b_item = live_baseline_pkg::b::Item::from_py_any(b.getattr("Item")?.call0()?)?;
        let child =
            live_baseline_pkg::b::B::from_py_any(b.getattr("B")?.call1((a_item.bind(py),))?)?;

        #[cfg(feature = "flat")]
        let inherited: live_baseline_pkg::a::Item = child.foo(py, &a_item)?;
        #[cfg(not(feature = "flat"))]
        let inherited: live_baseline_pkg::a::Item =
            live_baseline_pkg::a::AMethods::foo(&child, py, &a_item)?;
        assert!(inherited.bind(py).is(a_item.bind(py)));

        let class_item: live_baseline_pkg::a::Item =
            live_baseline_pkg::b::B::class_item(py, &a_item)?;
        assert!(class_item.bind(py).is(a_item.bind(py)));

        let static_item: live_baseline_pkg::a::Item =
            live_baseline_pkg::b::B::static_item(py, &a_item)?;
        assert!(static_item.bind(py).is(a_item.bind(py)));

        #[cfg(feature = "flat")]
        let constructor_item: live_baseline_pkg::a::Item = child.item(py)?;
        #[cfg(not(feature = "flat"))]
        let constructor_item: live_baseline_pkg::a::Item =
            live_baseline_pkg::a::AMethods::item(&child, py)?;
        assert!(constructor_item.bind(py).is(a_item.bind(py)));
        #[cfg(feature = "flat")]
        child.set_item(py, &a_item)?;
        #[cfg(not(feature = "flat"))]
        live_baseline_pkg::a::AMethods::set_item(&child, py, &a_item)?;
        #[cfg(feature = "flat")]
        let setter_item: live_baseline_pkg::a::Item = child.item(py)?;
        #[cfg(not(feature = "flat"))]
        let setter_item: live_baseline_pkg::a::Item =
            live_baseline_pkg::a::AMethods::item(&child, py)?;
        assert!(setter_item.bind(py).is(a_item.bind(py)));

        let class_modules: Vec<String> = a.getattr("dispatch_class_modules")?.extract()?;
        assert_eq!(class_modules, ["live_baseline_pkg.b"]);

        let receiver_modules: Vec<String> = a.getattr("dispatch_receiver_modules")?.extract()?;
        assert_eq!(receiver_modules, ["live_baseline_pkg.b"]);
        let value_modules: Vec<String> = a.getattr("dispatch_value_modules")?.extract()?;
        assert_eq!(value_modules, ["live_baseline_pkg.a"]);

        let own: live_baseline_pkg::b::Item = child.bar(py, &b_item)?;
        assert!(own.bind(py).is(b_item.bind(py)));
        Ok(())
    })
}
