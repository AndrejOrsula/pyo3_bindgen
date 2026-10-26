include!("bindings.rs");

use pyo3::prelude::*;
use pyo3::types::{PyAnyMethods, PyDict, PyDictMethods};
#[cfg(not(feature = "typed"))]
use pyo3::types::{PySet, PySetMethods};
use std::ffi::CString;

fn install_modules(py: Python<'_>) -> PyResult<()> {
    PyModule::from_code(
        py,
        &CString::new(include_str!("setup.py"))
            .expect("checked-in setup.py fixture contains no interior NUL"),
        c"retention_setup.py",
        c"retention_setup",
    )?;
    Ok(())
}

fn check_kwargs(py: Python<'_>) -> PyResult<()> {
    let empty = retention::echo_kwargs(py, None)?.cast_into::<PyDict>()?;
    assert_eq!(empty.len(), 0);

    let supplied = PyDict::new(py);
    supplied.set_item("answer", 42_i64)?;
    supplied.set_item("label", "forwarded")?;
    let returned = retention::echo_kwargs(py, Some(supplied))?.cast_into::<PyDict>()?;
    assert_eq!(returned.get_item("answer")?.unwrap().extract::<i64>()?, 42);
    assert_eq!(
        returned.get_item("label")?.unwrap().extract::<String>()?,
        "forwarded"
    );
    Ok(())
}

#[cfg(feature = "typed")]
fn check_typed(py: Python<'_>) -> PyResult<()> {
    use std::collections::{HashMap, HashSet};

    let module = py.import("retention")?;
    let item_a_object = module.getattr("ItemA")?.call0()?;
    let item_b_object = module.getattr("ItemB")?.call0()?;
    let item_a = retention::ItemA::from_py_any(item_a_object.clone())?;
    let item_b = retention::ItemB::from_py_any(item_b_object.clone())?;
    let child = retention::B::from_py_any(module.getattr("B")?.call0()?)?;

    child.set_value(py, 17)?;
    assert_eq!(child.value(py)?, 17);
    assert_eq!(child.bar(py)?, 17);

    let direct: retention::ItemB = child.foo(py, &item_b)?;
    assert!(direct.bind(py).is(item_b.bind(py)));

    // Python dispatch still reaches B.foo through the inherited A trait view; its ItemB
    // result is safely wrapped as ItemA because ItemB is an ItemA subclass.
    let item_b_as_a: &retention::ItemA = item_b.as_ref();
    let inherited: retention::ItemA = retention::AMethods::foo(&child, py, item_b_as_a)?;
    assert!(inherited.bind(py).is(item_b.bind(py)));
    let parent = retention::A::from_py_any(module.getattr("A")?.call0()?)?;
    let parent_result = parent.foo(py, &item_a)?;
    assert!(parent_result.bind(py).is(item_a.bind(py)));

    assert!(retention::echo_optional(py, None)?.is_none());
    let list_item = retention::ItemA::from_py_any(item_a_object.clone())?;
    let echoed_list = retention::echo_optional(py, Some(vec![list_item]))?.unwrap();
    assert_eq!(echoed_list.len(), 1);
    assert!(echoed_list[0].bind(py).is(item_a_object.as_any()));

    let mut values = HashMap::new();
    values.insert(
        retention::Key::First,
        retention::ItemA::from_py_any(item_a_object.clone())?,
    );
    let echoed_dict = retention::echo_dict(py, &values)?;
    let echoed_value = echoed_dict.get(&retention::Key::First).unwrap();
    assert!(echoed_value.bind(py).is(item_a_object.as_any()));

    assert!(retention::echo_optional_dict(py, None)?.is_none());
    let optional_values = HashMap::from([(
        retention::Key::Second,
        retention::ItemA::from_py_any(item_a_object.clone())?,
    )]);
    let echoed_optional_dict = retention::echo_optional_dict(py, Some(optional_values))?.unwrap();
    assert!(
        echoed_optional_dict
            .get(&retention::Key::Second)
            .unwrap()
            .bind(py)
            .is(item_a_object.as_any())
    );

    let keys = HashSet::from([retention::Key::First, retention::Key::Second]);
    let echoed_set = retention::echo_set(py, &keys)?;
    assert_eq!(echoed_set, keys);

    retention_api::echo(py, &item_a)?;
    let alias_result = retention_api::via_module(py, &item_a)?;
    assert!(alias_result.bind(py).is(item_a_object.as_any()));

    #[cfg(feature = "builders")]
    {
        let built: retention::ItemB = child
            .foo_builder(py, &retention::ItemB::from_py_any(item_b_object.clone())?)?
            .call()?;
        assert!(built.bind(py).is(item_b_object.as_any()));
        let builder_values = HashMap::from([(
            retention::Key::First,
            retention::ItemA::from_py_any(item_a_object.clone())?,
        )]);
        let built_optional =
            retention::echo_optional_dict_builder(py, Some(builder_values))?.call()?;
        assert!(
            built_optional
                .unwrap()
                .get(&retention::Key::First)
                .unwrap()
                .bind(py)
                .is(item_a_object.as_any())
        );
    }

    check_kwargs(py)
}

#[cfg(not(feature = "typed"))]
fn check_dynamic(py: Python<'_>) -> PyResult<()> {
    let module = py.import("retention")?;
    let item_a = module.getattr("ItemA")?.call0()?;
    let item_b = module.getattr("ItemB")?.call0()?;
    let child = retention::B::from_py_any(module.getattr("B")?.call0()?)?;

    child.set_value(py, 23)?;
    assert_eq!(child.value(py)?, 23);
    assert_eq!(child.bar(py)?, 23);

    let direct = child.foo(py, item_b.clone())?;
    assert!(direct.is(&item_b));
    assert!(direct.is_instance(&module.getattr("ItemB")?)?);
    let inherited = retention::AMethods::foo(&child, py, item_b.clone())?;
    assert!(inherited.is(&item_b));
    assert!(inherited.is_instance(&module.getattr("ItemB")?)?);

    assert!(retention::echo_optional(py, None)?.is_none());

    let key = module.getattr("Key")?.getattr("FIRST")?;
    let dictionary = PyDict::new(py);
    dictionary.set_item(&key, &item_a)?;
    let echoed_dict = retention::echo_dict(py, dictionary)?;
    let echoed_value = echoed_dict.get_item(&key)?.unwrap();
    assert!(echoed_value.is(&item_a));
    assert!(echoed_value.is_instance(&module.getattr("ItemA")?)?);

    assert!(retention::echo_optional_dict(py, None)?.is_none());
    let optional_dictionary = PyDict::new(py);
    optional_dictionary.set_item(&key, &item_a)?;
    let echoed_optional = retention::echo_optional_dict(py, Some(optional_dictionary))?.unwrap();
    assert!(echoed_optional.get_item(&key)?.unwrap().is(&item_a));

    let keys = PySet::empty(py)?;
    keys.add(&key)?;
    let echoed_set = retention::echo_set(py, &keys)?;
    assert_eq!(echoed_set.len(), 1);
    assert!(echoed_set.contains(&key)?);

    let alias_result = retention_api::echo(py, item_a.clone())?;
    assert!(alias_result.is(&item_a));
    let module_alias_result = retention_api::via_module(py, item_a.clone())?;
    assert!(module_alias_result.is(&item_a));

    #[cfg(feature = "builders")]
    {
        let built = child.foo_builder(py, item_b.clone())?.call()?;
        assert!(built.is(&item_b));
        let builder_dictionary = PyDict::new(py);
        builder_dictionary.set_item(&key, &item_a)?;
        let built_optional =
            retention::echo_optional_dict_builder(py, Some(builder_dictionary))?.call()?;
        assert!(built_optional.unwrap().get_item(&key)?.unwrap().is(&item_a));
    }

    check_kwargs(py)
}

fn main() -> PyResult<()> {
    Python::attach(|py| {
        install_modules(py)?;
        #[cfg(feature = "typed")]
        check_typed(py)?;
        #[cfg(not(feature = "typed"))]
        check_dynamic(py)?;
        Ok(())
    })
}
