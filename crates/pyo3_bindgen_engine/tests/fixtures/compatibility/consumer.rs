pub mod source_text {
    include!("source_text.rs");
}
pub mod imported {
    include!("imported.rs");
}
pub mod external_ir {
    include!("external_ir.rs");
}
pub mod defaults {
    include!("default.rs");
}
pub mod eager {
    include!("eager.rs");
}

#[cfg(test)]
mod tests {
    use super::*;
    use pyo3::{
        prelude::*,
        types::{PyDict, PyTuple},
    };

    macro_rules! alias_roundtrip {
        (live, $bindings:ident, $py:ident, $base:ident) => {{
            #[cfg(feature = "deferred-annotations")]
            let result: pyo3::Bound<'_, pyo3::types::PyAny> =
                $bindings::compatibility_alias::roundtrip($py, &$base)?;
            #[cfg(feature = "deferred-annotations")]
            let typed = $bindings::compatibility::Base::from_py_any(result)?;
            #[cfg(not(feature = "deferred-annotations"))]
            let typed: $bindings::compatibility::Base =
                $bindings::compatibility_alias::roundtrip($py, &$base)?;
            typed
        }};
        (ir, $bindings:ident, $py:ident, $base:ident) => {{
            let typed: $bindings::compatibility::Base =
                $bindings::compatibility_alias::roundtrip($py, &$base)?;
            typed
        }};
    }

    macro_rules! check_calls {
        ($bindings:ident, $py:ident, $source:ident) => {{
            #[allow(unused_imports)]
            use c::{BaseMethods as _, ChildMethods as _};
            use $bindings::compatibility as c;

            // Reset the Python fixture between acquisition profiles in this one interpreter.
            source_text::compatibility::pyo3_embed_python_source_code($py)?;
            source_text::compatibility_alias::pyo3_embed_python_source_code($py)?;
            let module = $py.import("compatibility")?;
            assert_eq!(c::configured($py, 7, "explicit")?, "7:explicit");
            module
                .getattr("configured")?
                .setattr("__defaults__", (99,))?;
            let defaults = PyDict::new($py);
            defaults.set_item("label", "changed")?;
            module
                .getattr("configured")?
                .setattr("__kwdefaults__", defaults)?;
            assert_eq!(c::configured($py, 8, "still-explicit")?, "8:still-explicit");

            let extras = PyDict::new($py);
            extras.set_item("x", 6)?;
            assert_eq!(
                c::kinds(
                    $py,
                    1,
                    2,
                    3,
                    &PyTuple::new($py, [4, 5])?,
                    "needed",
                    "chosen",
                    Some(extras)
                )?,
                "1:2:3:(4, 5):needed:chosen:[('x', 6)]",
            );
            assert_eq!(c::r#gen($py, 41)?, 42);
            assert_eq!(c::absent($py, 12)?.extract::<i64>()?, 12);
            assert_eq!(
                c::intentional($py, "dynamic")?.extract::<String>()?,
                "dynamic"
            );
            assert_eq!(c::choose($py, 13)?.extract::<i64>()?, 13);
            assert_eq!(c::choose($py, "union")?.extract::<String>()?, "union");
            // Existing Literal lowering is dynamic and does not enforce the annotated domain.
            assert_eq!(c::literal($py, "outside")?.extract::<String>()?, "outside");
            assert_eq!(c::unresolved($py, 14)?.extract::<i64>()?, 14);
            assert!(c::optional_value($py, None)?.is_none());
            assert!(c::optional_value($py, Some("provided".to_owned()))?.is_none());

            let base = c::Base::new($py, 5)?;
            assert_eq!(base.method($py, 2)?, 7);
            assert_eq!(base.double($py)?, 10);
            assert_eq!(base.text($py)?, "5");
            base.set_text($py, 9)?;
            assert_eq!(base.text($py)?, "9");
            base.set_value($py, 11)?;
            assert_eq!(base.value($py)?, 11);
            let renamed = alias_roundtrip!($source, $bindings, $py, base);
            assert_eq!(renamed.value($py)?, 11);
            let child = c::Child::from_py_any(module.getattr("Child")?.call1((8,))?)?;
            assert_eq!(child.method($py, 3)?, 11);
            child.set_text($py, 12)?;
            assert_eq!(child.double($py)?, 24);
            assert!(c::Base::from_py_any(3_i64.into_pyobject($py)?.into_any()).is_err());

            assert_eq!(c::count($py)?, 7);
            c::set_count($py, 20)?;
            assert_eq!(c::count($py)?, 20);
            assert_eq!(
                c::Color::Red.into_py_any($py)?.extract::<c::Color>()?,
                c::Color::Red
            );
            assert_eq!(c::paint($py, &c::Color::Blue)?, c::Color::Blue);
            assert!(c::Color::from_py_name("UNKNOWN").is_err());

            let asyncio = $py.import("asyncio")?;
            assert_eq!(
                asyncio
                    .call_method1("run", (c::fetch($py, 21)?,))?
                    .extract::<String>()?,
                "21"
            );
            $py.run(
                pyo3::ffi::c_str!(
                    "async def consume(stream):\n    return [item async for item in stream]\n"
                ),
                Some(&module.dict()),
                None,
            )?;
            let consume = module.getattr("consume")?.call1((c::values($py, 22)?,))?;
            assert_eq!(
                asyncio
                    .call_method1("run", (consume,))?
                    .extract::<Vec<i64>>()?,
                vec![22]
            );
        }};
    }

    #[test]
    fn all_acquisition_profiles_call_the_same_python_fixture() -> PyResult<()> {
        Python::attach(|py| {
            pyo3::types::PyModule::from_code(
                py,
                &std::ffi::CString::new(include_str!("eager.py")).unwrap(),
                pyo3::ffi::c_str!("compatibility_eager.py"),
                pyo3::ffi::c_str!("compatibility_eager"),
            )?;
            use eager::compatibility_eager as e;
            assert_eq!(e::absent(py, 23)?.extract::<i64>()?, 23);
            assert_eq!(e::intentional(py, 24)?.extract::<i64>()?, 24);
            assert!(e::explicit_none(py)?.is_none());
            assert!(e::explicit_none_type(py)?.is_none());
            // Legacy None annotations do not enforce a unit result.
            assert_eq!(e::dishonest_none(py)?.extract::<i64>()?, 42);
            assert_eq!(e::opaque(py, 25)?.extract::<i64>()?, 25);
            assert_eq!(
                e::signatureless(py, &PyTuple::new(py, [26])?, None)?.extract::<i64>()?,
                26
            );
            defaults::compatibility_default::pyo3_embed_python_source_code(py)?;
            assert_eq!(defaults::compatibility_default::echo(py, 42)?, 42);
            check_calls!(source_text, py, live);
            check_calls!(imported, py, live);
            check_calls!(external_ir, py, ir);
            Ok(())
        })
    }
}
