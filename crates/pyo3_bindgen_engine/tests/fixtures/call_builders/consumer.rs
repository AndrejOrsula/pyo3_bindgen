mod live {
    include!("live.rs");
}
mod ir {
    include!("ir.rs");
}
use ir::builder_probe::ReceiverMethods as _;
use live::builder_probe::ReceiverMethods as _;
use pyo3::prelude::*;
use pyo3::types::{IntoPyDict, PyDict, PyTuple};

fn rejects_before_dispatch<T>(py: Python<'_>, before: i64, result: PyResult<T>) -> PyResult<()> {
    let error = match result {
        Err(error) => error,
        Ok(_) => panic!("invalid arguments reached the target"),
    };
    assert!(
        error.is_instance_of::<pyo3::exceptions::PyTypeError>(py),
        "{error}"
    );
    assert_eq!(
        py.import("builder_probe")?
            .getattr("_calls")?
            .extract::<i64>()?,
        before
    );
    Ok(())
}

macro_rules! check_call_forms {
    ($api:ident, $py:ident) => {{
        use $api::builder_probe::ReceiverMethods as _;
        use $api::builder_probe as bindings;
        let py = $py;
        assert_eq!(
            bindings::Receiver::new_builder(py)?
                .call()?
                .call_builder(py)?
                .call()?,
            22
        );
        assert_eq!(
            bindings::Receiver::new_builder(py)?
                .with_offset(9)?
                .call()?
                .call_builder(py)?
                .with_value(6)?
                .call()?,
            15
        );
        assert_eq!(bindings::Receiver::static_builder(py)?.call()?, 6);
        assert_eq!(
            bindings::Receiver::static_builder(py)?
                .with_value(7)?
                .call()?,
            14
        );
        assert_eq!(
            bindings::Receiver::kind_builder(py)?.call()?,
            "Receiver:class"
        );
        assert_eq!(
            bindings::Receiver::kind_builder(py)?
                .with_value("supplied")?
                .call()?,
            "Receiver:supplied"
        );
        assert_eq!(
            bindings::shape_builder(py, 9)?.call()?,
            "(1, 2, 3, (), 9, 4, [])"
        );
        assert_eq!(
            bindings::shape_builder(py, 9)?
                .with_first(5)?
                .with_named(8)?
                .call()?,
            "(5, 2, 8, (), 9, 4, [])"
        );
        let empty = PyTuple::empty(py);
        assert_eq!(
            bindings::shape_builder(py, 9)?.with_args(&empty)?.call()?,
            "(1, 2, 3, (), 9, 4, [])"
        );
        assert_eq!(
            bindings::shape_builder(py, 9)?.with_kwargs(None)?.call()?,
            "(1, 2, 3, (), 9, 4, [])"
        );
        let args = PyTuple::new(py, [7, 8])?;
        assert_eq!(
            bindings::shape_builder(py, 9)?
                .with_first(5)?
                .with_second(6)?
                .with_named(10)?
                .with_args(&args)?
                .with_option(11)?
                .with_kwargs(Some([("extra", 12)].into_py_dict(py)?))?
                .call()?,
            "(5, 6, 10, (7, 8), 9, 11, [('extra', 12)])"
        );
        // Raw keywords fill unsupplied named slots, while positional-only spellings stay raw.
        assert_eq!(
            bindings::shape_builder(py, 9)?
                .with_first(5)?
                .with_kwargs(Some(
                    [("first", 100), ("named", 12), ("option", 13)].into_py_dict(py)?
                ))?
                .call()?,
            "(5, 2, 12, (), 9, 13, [('first', 100)])"
        );
        assert_eq!(
            bindings::shape_builder(py, 9)?
                .with_kwargs(Some([("extra", 1)].into_py_dict(py)?))?
                .with_kwargs(Some([("other", 2)].into_py_dict(py)?))?
                .call()?,
            "(1, 2, 3, (), 9, 4, [('other', 2)])"
        );
        assert_eq!(
            bindings::required_shape_builder(py, 1, 2, 3)?
                .with_kwargs(Some([("first", 100)].into_py_dict(py)?))?
                .call()?,
            "(1, 2, 3, [('first', 100)])"
        );
        let before = py
            .import("builder_probe")?
            .getattr("_calls")?
            .extract::<i64>()?;
        rejects_before_dispatch(
            py,
            before,
            bindings::shape_builder(py, 9)?.with_second(8)?.call(),
        )?;
        rejects_before_dispatch(
            py,
            before,
            bindings::shape_builder(py, 9)?.with_args(&args)?.call(),
        )?;
        rejects_before_dispatch(
            py,
            before,
            bindings::shape_builder(py, 9)?
                .with_first(5)?
                .with_args(&args)?
                .call(),
        )?;
        rejects_before_dispatch(
            py,
            before,
            bindings::shape_builder(py, 9)?
                .with_first(5)?
                .with_second(6)?
                .with_args(&args)?
                .call(),
        )?;
        rejects_before_dispatch(
            py,
            before,
            bindings::shape_builder(py, 9)?
                .with_named(8)?
                .with_kwargs(Some([("named", 12)].into_py_dict(py)?))?
                .call(),
        )?;
        rejects_before_dispatch(
            py,
            before,
            bindings::shape_builder(py, 9)?
                .with_option(8)?
                .with_kwargs(Some([("option", 12)].into_py_dict(py)?))?
                .call(),
        )?;
        rejects_before_dispatch(
            py,
            before,
            bindings::shape_builder(py, 9)?
                .with_kwargs(Some([("required", 12)].into_py_dict(py)?))?
                .call(),
        )?;
        rejects_before_dispatch(
            py,
            before,
            bindings::required_shape_builder(py, 1, 2, 3)?
                .with_kwargs(Some([("named", 12)].into_py_dict(py)?))?
                .call(),
        )?;
        // Sparse operator calls supply only the fields the caller intends to change.
        assert_eq!(
            bindings::sparse_operator_builder(py)?
                .with_visible(false)?
                .with_label("selected")?
                .call()?,
            "([0, 0, 0], [0, 0, 0], [1, 1, 1], False, 'selected')"
        );
    }};
}

struct FailedConversion;
impl<'py> IntoPyObject<'py> for FailedConversion {
    type Target = PyAny;
    type Output = Bound<'py, PyAny>;
    type Error = PyErr;
    fn into_pyobject(self, py: Python<'py>) -> PyResult<Self::Output> {
        let module = py.import("builder_probe")?;
        let count: i64 = module.getattr("_conversions")?.extract()?;
        module.setattr("_conversions", count + 1)?;
        Err(pyo3::exceptions::PyValueError::new_err(
            "conversion sentinel",
        ))
    }
}
fn main() -> PyResult<()> {
    Python::attach(|py| {
        live::builder_probe::pyo3_embed_python_source_code(py)?;
        check_call_forms!(live, py);
        check_call_forms!(ir, py);
        let module = py.import("builder_probe")?;
        // Ordinary generated APIs still compile and call through their selected types.
        assert_eq!(
            live::builder_probe::describe(py, 1, Some("direct".to_owned()), "tag", "raw")?,
            "1|direct|tag|raw"
        );
        assert_eq!(
            ir::builder_probe::describe(py, 2, None, "tag", "raw")?,
            "2|None|tag|raw"
        );
        assert_eq!(
            live::builder_probe::describe_builder(py, 3)?.call()?,
            "3|old|tag|DEFAULT"
        );
        assert_eq!(
            live::builder_probe::describe_builder(py, 4)?
                .with_value(None)?
                .call()?,
            "4|None|tag|DEFAULT"
        );
        assert_eq!(
            live::builder_probe::describe_builder(py, 5)?
                .with_value(Some("first".to_owned()))?
                .with_value(None)?
                .with_tag("new")?
                .call()?,
            "5|None|new|DEFAULT"
        );
        // Converted strings are owned Python values; their Rust inputs can be dropped.
        let input = String::from("owned");
        let builder = live::builder_probe::describe_builder(py, 6)?.with_tag(&input)?;
        drop(input);
        assert_eq!(builder.call()?, "6|old|owned|DEFAULT");
        // Defaults are resolved after builder creation, at the actual target call.
        let builder = live::builder_probe::describe_builder(py, 7)?;
        let function = module.getattr("describe")?;
        function.setattr("__defaults__", ("changed",))?;
        function
            .getattr("__kwdefaults__")?
            .cast::<PyDict>()?
            .set_item("tag", "changed-tag")?;
        assert_eq!(builder.call()?, "7|changed|changed-tag|DEFAULT");
        assert_eq!(
            live::builder_probe::describe_builder(py, 8)?
                .with_value(None)?
                .call()?,
            "8|None|changed-tag|DEFAULT"
        );
        assert_eq!(live::builder_probe::bump_builder(py)?.call()?, 1);
        assert_eq!(live::builder_probe::bump_builder(py)?.call()?, 2);
        let values = vec![1, 2, 3];
        let builder = live::builder_probe::bump_builder(py)?.with_values(&values)?;
        drop(values);
        assert_eq!(builder.call()?, 4);
        assert_eq!(live::builder_probe::bump_builder(py)?.call()?, 3);
        let receiver = live::builder_probe::Receiver::new(py, 40)?;
        let builder = receiver.read_builder(py, 2)?;
        drop(receiver);
        assert_eq!(builder.call()?, "42|method|tag|DEFAULT");
        let receiver = ir::builder_probe::Receiver::new(py, 50)?;
        let builder = receiver.read_builder(py, 2)?.with_value(None)?;
        drop(receiver);
        assert_eq!(builder.call()?, "52|None|tag|DEFAULT");
        let before: i64 = module.getattr("_calls")?.extract()?;
        let error = live::builder_probe::describe_builder(py, 99)?
            .with_raw(FailedConversion)
            .err()
            .expect("with_raw rejects a failed conversion");
        assert!(error.is_instance_of::<pyo3::exceptions::PyValueError>(py));
        let error = live::builder_probe::accept_builder(py, FailedConversion)
            .err()
            .expect("accept_builder rejects a failed conversion");
        assert!(error.is_instance_of::<pyo3::exceptions::PyValueError>(py));
        assert_eq!(module.getattr("_calls")?.extract::<i64>()?, before);
        assert_eq!(module.getattr("_conversions")?.extract::<i64>()?, 2);
        assert_eq!(
            live::builder_probe::accept_builder(py, "accepted")?.call()?,
            "accepted"
        );
        // Replacing a callable after construction also uses its current dispatch target.
        let builder = live::builder_probe::describe_builder(py, 10)?;
        let replacement = py.eval(
            pyo3::ffi::c_str!("lambda required, **kwargs: 'replacement:' + str(required)"),
            None,
            None,
        )?;
        module.setattr("describe", replacement)?;
        assert_eq!(builder.call()?, "replacement:10");
        println!(
            "PASS: typed live/IR calls; omission/None; replacement setters; changed/mutable defaults; owned conversions; retained receivers; conversion failures before dispatch; call-time lookup"
        );
        Ok(())
    })
}
