mod replay {
    include!("replay.rs");
}

use pyo3::prelude::*;
use replay::{PyObjectBase as _, capture_recovery as bindings};
use std::ffi::CString;

fn main() -> PyResult<()> {
    Python::attach(|py| -> PyResult<()> {
        let fixture = PyModule::from_code(
            py,
            &CString::new(include_str!("acquisition.py"))
                .expect("acquisition.py fixture must not contain NUL bytes"),
            c"capture_recovery_setup.py",
            c"capture_recovery_setup",
        )?;
        let context = fixture.getattr("package")?.call0()?;
        context.call_method0("__enter__")?;
        let result = (|| -> PyResult<()> {
            let wrapper = bindings::wrapped::new_builder(py)?.call()?;
            assert_eq!(wrapper.echo(py, 17)?, 17);
            assert_eq!(wrapper.value(py)?, 1);
            wrapper.set_value(py, 31)?;
            assert_eq!(wrapper.value(py)?, 31);
            let token = bindings::Token::new_builder(py)?.call()?;
            assert!(bindings::function(py, &token)?.is(token.bind(py)));
            assert_eq!(
                bindings::enumeration::from_py_name("SECOND")?.as_py_name(),
                "SECOND"
            );
            Ok(())
        })();
        context.call_method1("__exit__", (py.None(), py.None(), py.None()))?;
        result
    })?;
    println!("capture-recovery-consumer-ok");
    Ok(())
}
