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
        let child = live_candidates_pkg::b::B::new(py)?;

        child.set_value(py, 17)?;
        assert_eq!(child.value(py)?, 17);
        assert_eq!(child.value(py)?, 17);

        #[cfg(feature = "typed")]
        {
            let a_item = live_candidates_pkg::a::Item::from_py_any(a_object.clone())?;
            let b_item = live_candidates_pkg::b::Item::from_py_any(b_object.clone())?;

            child.set_item_field(py, &a_item)?;
            let field: live_candidates_pkg::a::Item = child.item_field(py)?;
            assert!(
                field.bind(py).is(a_item.bind(py)),
                "item_field must preserve the assigned Python object"
            );

            let static_item: live_candidates_pkg::a::Item =
                live_candidates_pkg::b::B::make_item(py, &a_item)?;
            assert!(
                static_item.bind(py).is(a_item.bind(py)),
                "make_item must preserve the Python object"
            );
            let class_item: live_candidates_pkg::a::Item =
                live_candidates_pkg::b::B::class_item(py, &a_item)?;
            assert!(
                class_item.bind(py).is(a_item.bind(py)),
                "class_item must preserve the Python object"
            );

            let direct: live_candidates_pkg::b::Item = child.foo(py, &b_item)?;
            assert!(
                direct.bind(py).is(b_item.bind(py)),
                "B.foo must preserve the supplied Python object"
            );

            let called: live_candidates_pkg::b::Item = child.call(py, &b_item)?;
            assert!(
                called.bind(py).is(b_item.bind(py)),
                "B.call must preserve the supplied Python object"
            );

            // The deduplicated candidate exposes the ancestor declaration through AMethods;
            // the flat candidate keeps the same callable on BMethods.
            #[cfg(feature = "deduplicated")]
            {
                let inherited: live_candidates_pkg::a::Item =
                    live_candidates_pkg::a::AMethods::foo(&child, py, &a_item)?;
                assert!(
                    inherited.bind(py).is(a_item.bind(py)),
                    "deduplicated B.foo must preserve the Python object"
                );
            }

            let inherited_item: live_candidates_pkg::a::Item = child.inherited_00(py, &a_item)?;
            assert!(
                inherited_item.bind(py).is(a_item.bind(py)),
                "inherited_00 must preserve the Python object"
            );

            let bar: live_candidates_pkg::b::Item = child.bar(py, &b_item)?;
            assert!(
                bar.bind(py).is(b_item.bind(py)),
                "B.bar must preserve the supplied Python object"
            );

            let echoed: live_candidates_pkg::a::Item = live_candidates_pkg::api::echo(py, &a_item)?;
            assert!(
                echoed.bind(py).is(a_item.bind(py)),
                "api::echo must preserve the Python object"
            );
            let aliased: live_candidates_pkg::a::Item =
                live_candidates_pkg::api::via_module(py, &a_item)?;
            assert!(
                aliased.bind(py).is(a_item.bind(py)),
                "api::via_module must preserve the Python object"
            );

            assert!(live_candidates_pkg::api::optional(py, None)?.is_none());
            let optional = live_candidates_pkg::api::optional(py, Some(b_item.clone_ref(py)))?
                .expect("Some input must yield the optional value");
            assert!(
                optional.bind(py).is(b_item.bind(py)),
                "api::optional must preserve the supplied Python object"
            );

            #[cfg(feature = "builders")]
            {
                let built = live_candidates_pkg::api::optional_builder(py)?
                    .with_value(Some(b_item.clone_ref(py)))?
                    .call()?
                    .expect("Some builder input must yield the optional value");
                assert!(
                    built.bind(py).is(b_item.bind(py)),
                    "optional_builder must preserve the supplied Python object"
                );
            }
        }

        #[cfg(not(feature = "typed"))]
        {
            child.set_item_field(py, a_object.clone())?;
            let field = child.item_field(py)?;
            assert!(
                field.is(&a_object),
                "item_field must preserve the assigned Python object"
            );

            let static_item = live_candidates_pkg::b::B::make_item(py, a_object.clone())?;
            assert!(
                static_item.is(&a_object),
                "make_item must preserve the Python object"
            );
            let class_item = live_candidates_pkg::b::B::class_item(py, a_object.clone())?;
            assert!(
                class_item.is(&a_object),
                "class_item must preserve the Python object"
            );

            let direct = child.foo(py, b_object.clone())?;
            assert!(
                direct.is(&b_object),
                "B.foo must preserve the supplied Python object"
            );

            let called = child.call(py, b_object.clone())?;
            assert!(
                called.is(&b_object),
                "B.call must preserve the supplied Python object"
            );

            #[cfg(feature = "deduplicated")]
            {
                let inherited =
                    live_candidates_pkg::a::AMethods::foo(&child, py, a_object.clone())?;
                assert!(
                    inherited.is(&a_object),
                    "deduplicated B.foo must preserve the Python object"
                );
            }

            let inherited_item = child.inherited_00(py, a_object.clone())?;
            assert!(
                inherited_item.is(&a_object),
                "inherited_00 must preserve the Python object"
            );

            let bar = child.bar(py, b_object.clone())?;
            assert!(
                bar.is(&b_object),
                "B.bar must preserve the supplied Python object"
            );

            let echoed = live_candidates_pkg::api::echo(py, a_object.clone())?;
            assert!(
                echoed.is(&a_object),
                "api::echo must preserve the Python object"
            );
            let aliased = live_candidates_pkg::api::via_module(py, a_object.clone())?;
            assert!(
                aliased.is(&a_object),
                "api::via_module must preserve the Python object"
            );

            assert!(live_candidates_pkg::api::optional(py, None)?.is_none());
            let optional = live_candidates_pkg::api::optional(py, Some(b_object.clone()))?
                .expect("Some input must yield the optional value");
            assert!(
                optional.is(&b_object),
                "api::optional must preserve the supplied Python object"
            );

            #[cfg(feature = "builders")]
            {
                let built = live_candidates_pkg::api::optional_builder(py)?
                    .with_value(Some(b_object.clone()))?
                    .call()?
                    .expect("Some builder input must yield the optional value");
                assert!(
                    built.is(&b_object),
                    "optional_builder must preserve the supplied Python object"
                );
            }
        }

        let events: Vec<(String, String, String)> = py
            .import("live_candidates_pkg")?
            .getattr("events")?
            .extract()?;
        assert!(events.iter().any(|event| {
            event.0 == "B.__init__" && event.1 == "live_candidates_pkg.b" && event.2 == "B"
        }));
        assert!(events.iter().any(|event| {
            event.0 == "A.make_item"
                && event.1 == "live_candidates_pkg.a"
                && event.2 == "live_candidates_pkg.a"
        }));
        assert!(events.iter().any(|event| {
            event.0 == "A.class_item"
                && event.1 == "live_candidates_pkg.b"
                && event.2 == "live_candidates_pkg.a"
        }));
        assert!(events.iter().any(|event| {
            event.0 == "B.call"
                && event.1 == "live_candidates_pkg.b"
                && event.2 == "live_candidates_pkg.b"
        }));
        #[cfg(feature = "deduplicated")]
        assert!(events.iter().any(|event| {
            event.0 == "B.foo"
                && event.1 == "live_candidates_pkg.b"
                && event.2 == "live_candidates_pkg.a"
        }));
        assert!(events.iter().any(|event| {
            event.0 == "B.foo"
                && event.1 == "live_candidates_pkg.b"
                && event.2 == "live_candidates_pkg.b"
        }));
        assert!(events.iter().any(|event| {
            event.0 == "B.bar"
                && event.1 == "live_candidates_pkg.b"
                && event.2 == "live_candidates_pkg.b"
        }));
        Ok(())
    })
}
