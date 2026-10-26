mod live_functions {
    include!("live_functions.rs");
}
mod replay_functions {
    include!("replay_functions.rs");
}
mod live_hierarchy {
    include!("live_hierarchy.rs");
}
mod replay_hierarchy {
    include!("replay_hierarchy.rs");
}
mod live_shadow {
    include!("live_shadow.rs");
}
mod replay_shadow {
    include!("replay_shadow.rs");
}

use pyo3::prelude::*;
use pyo3::types::PyTuple;
use std::collections::HashMap;
use std::ffi::CString;

macro_rules! check_functions {
    ($api:ident, $py:ident, $default:literal) => {{
        use $api::capture_runtime_functions as functions;
        let py = $py;
        assert_eq!(
            functions::blend_builder(py, 4)?.call()?,
            concat!("4:", $default, ":True:():[]")
        );
        let args = PyTuple::new(py, [8, 9])?;
        assert_eq!(
            functions::blend_builder(py, 4)?
                .with_label("supplied")?
                .with_args(&args)?
                .with_enabled(false)?
                .call()?,
            "4:supplied:False:(8, 9):[]"
        );
        let values = HashMap::from([("a".to_owned(), (12, "value".to_owned()))]);
        assert_eq!(functions::containers_builder(py, &values)?.call()?, [12]);
        assert_eq!(
            functions::containers_builder(py, &values)?
                .with_items(Some(vec![13]))?
                .call()?,
            [12, 13]
        );
        assert_eq!(
            functions::containers_builder(py, &values)?
                .with_items(None)?
                .call()?,
            [12]
        );
        assert_eq!(functions::unannotated(py, 77)?.extract::<i64>()?, 77);
    }};
}

macro_rules! check_hierarchy {
    ($api:ident, $py:ident) => {{
        #[allow(unused_imports)]
        use $api::capture_runtime_hierarchy::{
            self as bindings, AliasMethods as _, BaseMethods as _, ChildMethods as _,
        };
        let py = $py;
        let base = bindings::Base::new_builder(py)?.call()?;
        assert_eq!(base.value(py)?, 7);
        base.set_value(py, 19)?;
        assert_eq!(base.echo(py, &base)?.value(py)?, 19);
        base.set_text(py, "21")?;
        assert_eq!(base.text(py)?, 21);
        assert_eq!(base.constant(py)?, "fixed");
        assert_eq!(bindings::Base::cls_arg(py, 31)?, 31);
        assert_eq!(bindings::Base::self_arg(py, "explicit")?, "explicit");
        let child = bindings::Child::new_builder(py)?.with_value(33)?.call()?;
        assert_eq!(child.value(py)?, 33);
        assert_eq!(child.child(py)?, "child");
        assert_eq!(bindings::Child::cls_arg(py, 34)?, 34);
        assert_eq!(bindings::Child::self_arg(py, "inherited")?, "inherited");
        assert_eq!(bindings::identity(py, &base)?.value(py)?, 21);
        assert_eq!(bindings::make(py)?.value(py)?, 9);
        let alias = bindings::Alias::new_builder(py)?.call()?;
        assert_eq!(alias.value(py)?, 7);
        assert_eq!(alias.echo(py, &base)?.value(py)?, 21);
        assert_eq!(
            bindings::Color::from_py_name("CRIMSON")?.as_py_name(),
            "RED"
        );
        assert_eq!(bindings::answer(py)?, 42);
    }};
}

macro_rules! check_shadow {
    ($api:ident, $py:ident) => {{
        #[allow(unused_imports)]
        use $api::capture_runtime_shadow::{self as bindings, intMethods as _};
        let py = $py;
        assert_eq!(bindings::native(py, 8)?, 9);
        let value = bindings::int::new_builder(py)?.call()?;
        assert_eq!(bindings::nominal(py, &value)?.value(py)?, 5);
        assert_eq!(bindings::nested(py, &[value])?[0].value(py)?, 5);
    }};
}

fn main() -> PyResult<()> {
    Python::attach(|py| -> PyResult<()> {
        PyModule::from_code(
            py,
            &CString::new(include_str!("functions.py"))
                .expect("functions.py fixture must not contain NUL bytes"),
            c"capture_runtime_functions.py",
            c"capture_runtime_functions",
        )?;
        PyModule::from_code(
            py,
            &CString::new(include_str!("hierarchy.py"))
                .expect("hierarchy.py fixture must not contain NUL bytes"),
            c"capture_runtime_hierarchy.py",
            c"capture_runtime_hierarchy",
        )?;
        PyModule::from_code(
            py,
            &CString::new(include_str!("shadow.py"))
                .expect("shadow.py fixture must not contain NUL bytes"),
            c"capture_runtime_shadow.py",
            c"capture_runtime_shadow",
        )?;
        check_functions!(live_functions, py, "original");
        check_functions!(replay_functions, py, "original");
        py.import("capture_runtime_functions")?
            .getattr("blend")?
            .setattr("__defaults__", ("changed",))?;
        check_functions!(live_functions, py, "changed");
        check_functions!(replay_functions, py, "changed");
        check_hierarchy!(live_hierarchy, py);
        check_hierarchy!(replay_hierarchy, py);
        check_shadow!(live_shadow, py);
        check_shadow!(replay_shadow, py);
        let child = replay_hierarchy::capture_runtime_hierarchy::Child::new_builder(py)?.call()?;
        let base: &replay_hierarchy::capture_runtime_hierarchy::Base = child.as_ref();
        assert_eq!(base.value(py)?, 9);
        Ok(())
    })?;
    println!("capture-replay-consumer-ok");
    Ok(())
}
