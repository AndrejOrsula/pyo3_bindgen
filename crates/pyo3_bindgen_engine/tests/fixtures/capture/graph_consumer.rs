#![allow(dead_code, non_camel_case_types)]

#[path = "replay.rs"]
mod replay;

use pyo3::prelude::*;

fn main() -> PyResult<()> {
    Python::attach(|py| -> PyResult<()> {
        pyo3::types::PyModule::from_code(
            py,
            &std::ffi::CString::new(include_str!("definitions.py"))
                .expect("definitions.py fixture must not contain NUL bytes"),
            pyo3::ffi::c_str!("capture_graph_definitions.py"),
            pyo3::ffi::c_str!("capture_graph_definitions"),
        )?;
        let exports = pyo3::types::PyModule::from_code(
            py,
            &std::ffi::CString::new(include_str!("exports.py"))
                .expect("exports.py fixture must not contain NUL bytes"),
            pyo3::ffi::c_str!("capture_graph_exports.py"),
            pyo3::ffi::c_str!("capture_graph_exports"),
        )?;
        let item = replay::capture_graph_exports::prelude::Renamed::new_builder(py)?.call()?;
        assert_eq!(item.value(py)?, 4);
        let same = replay::capture_graph_exports::prelude::echo(py, &item)?;
        assert_eq!(same.value(py)?, 4);
        assert_eq!(replay::capture_graph_definitions::extra(py)?, 7);
        let bits = exports.getattr("Bits")?;
        let combined = bits
            .getattr("READ")?
            .call_method1("__or__", (bits.getattr("WRITE")?,))?;
        let returned = replay::capture_graph_exports::flags(py, &combined)?;
        assert!(returned.is(&combined));
        Ok(())
    })?;
    println!("capture-graph-consumer-ok");
    Ok(())
}
