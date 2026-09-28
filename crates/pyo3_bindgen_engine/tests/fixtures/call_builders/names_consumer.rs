mod live {
    include!("live.rs");
}
mod ir {
    include!("ir.rs");
}
use pyo3::prelude::*;

macro_rules! check_names {
    ($api:ident, $py:ident) => {{
        #[allow(unused_imports)]
        use bindings::CarrierMethods as _;
        use $api::builder_names as bindings;
        let py = $py;
        assert_eq!(bindings::r#gen(py, 4, 5)?, 45);
        assert_eq!(bindings::gen_builder(py)?, 101);
        let builder: bindings::genCall1<'_> = bindings::gen_builder1(py)?;
        assert_eq!(builder.with_type(6)?.with_p_type(7)?.call()?, 67);
        assert_eq!(bindings::gen_builder_builder(py)?.call()?, 101);
        let instance = bindings::Carrier::from_py_any(
            py.import("builder_names")?.getattr("Carrier")?.call0()?,
        )?;
        assert_eq!(instance.value(py, 10)?, 10);
        assert_eq!(instance.value_builder(py)?, 99);
        let builder: bindings::Carrier_valueCall1<'_> = instance.value_builder1(py)?;
        assert_eq!(builder.with_type(8)?.call()?, 8);
        assert_eq!(instance.value_builder_builder(py)?.call()?, 99);
    }};
}

fn main() -> PyResult<()> {
    Python::attach(|py| {
        live::builder_names::pyo3_embed_python_source_code(py)?;
        check_names!(live, py);
        check_names!(ir, py);
        // Live metadata can repair a binding collision. IR rejects that shape, so
        // its independently authored surface represents only the first optional slot.
        assert_eq!(
            live::builder_names::unicode_values_builder(py)?
                .call()?
                .extract::<i64>()?,
            12
        );
        assert_eq!(
            live::builder_names::unicode_values_builder(py)?
                .with_é(3)?
                .with_é_(4)?
                .call()?
                .extract::<i64>()?,
            34
        );
        assert_eq!(ir::builder_names::unicode_values_builder(py)?.call()?, 12);
        assert_eq!(
            ir::builder_names::unicode_values_builder(py)?
                .with_é(3)?
                .call()?,
            32
        );
        println!("PASS: helper collisions; old names; raw identifiers; Unicode keywords");
        Ok(())
    })
}
