include!("bindings.rs");

use live_baseline_pkg::b::BMethods;
use pyo3::prelude::*;

fn main() -> PyResult<()> {
    Python::attach(|py| {
        pyo3::types::PyModule::from_code(
            py,
            &std::ffi::CString::new(include_str!("setup.py")).unwrap(),
            pyo3::ffi::c_str!("live_inherited_scope_setup.py"),
            pyo3::ffi::c_str!("live_inherited_scope_setup"),
        )?;

        let a = py.import("live_baseline_pkg.a")?;
        let b = py.import("live_baseline_pkg.b")?;
        let a_item = live_baseline_pkg::a::Item::from_py_any(a.getattr("Item")?.call0()?)?;
        let b_item = live_baseline_pkg::b::Item::from_py_any(b.getattr("Item")?.call0()?)?;
        let child = live_baseline_pkg::b::B::from_py_any(b.getattr("B")?.call0()?)?;

        #[cfg(feature = "flat")]
        let inherited: live_baseline_pkg::b::Item = child.foo(py, &b_item)?;
        #[cfg(not(feature = "flat"))]
        let inherited: live_baseline_pkg::a::Item =
            live_baseline_pkg::a::AMethods::foo(&child, py, &a_item)?;
        #[cfg(feature = "flat")]
        assert!(inherited.bind(py).is(b_item.bind(py)));
        #[cfg(not(feature = "flat"))]
        assert!(inherited.bind(py).is(a_item.bind(py)));

        let receiver_modules: Vec<String> = a.getattr("dispatch_receiver_modules")?.extract()?;
        assert_eq!(receiver_modules, ["live_baseline_pkg.b"]);
        let value_modules: Vec<String> = a.getattr("dispatch_value_modules")?.extract()?;
        #[cfg(feature = "flat")]
        assert_eq!(value_modules, ["live_baseline_pkg.b"]);
        #[cfg(not(feature = "flat"))]
        assert_eq!(value_modules, ["live_baseline_pkg.a"]);

        let own: live_baseline_pkg::b::Item = child.bar(py, &b_item)?;
        assert!(own.bind(py).is(b_item.bind(py)));
        Ok(())
    })
}
