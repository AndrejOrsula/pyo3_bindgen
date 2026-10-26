mod live {
    include!("live.rs");
}
mod ir {
    include!("ir.rs");
}
mod trait_only {
    include!("trait_only.rs");
}
use pyo3::prelude::*;

macro_rules! check_forwarders {
    ($api:ident, $py:ident) => {{
        use $api::builder_child as child;
        #[allow(unused_imports)]
        use $api::builder_child::{
            CollisionMethods as _, DiamondMethods as _, OverrideMethods as _,
        };
        use $api::builder_left as left;
        #[allow(unused_imports)]
        use $api::builder_left::LeftMethods as _;
        #[allow(unused_imports)]
        use $api::builder_right::RightMethods as _;
        let py = $py;
        let instance =
            child::Diamond::from_py_any(py.import("builder_child")?.getattr("Diamond")?.call0()?)?;
        let token = left::Token::new_builder(py)?.call()?;
        let builder = instance.select_builder1(py, &token)?;
        std::mem::drop(instance);
        std::mem::drop(token);
        let result: left::Token = builder.call()?;
        assert_eq!(
            result
                .into_py_any()
                .bind(py)
                .getattr("value")?
                .extract::<i64>()?,
            11
        );
        let instance = child::Override::from_py_any(
            py.import("builder_child")?.getattr("Override")?.call0()?,
        )?;
        let token = left::Token::new_builder(py)?.with_value(20)?.call()?;
        // Python 3.14 may retain the ordinary dynamic mapping for this imported
        // annotation. Accept either selected result through its Python conversion;
        // the declaring owner's nominal result above remains checked statically.
        let overridden = instance
            .select_builder1(py, &token)?
            .with_value(5)?
            .call()?;
        let overridden = pyo3::IntoPyObjectExt::into_bound_py_any(overridden, py)?;
        assert_eq!(overridden.getattr("value")?.extract::<i64>()?, 15);
        let instance = child::Collision::from_py_any(
            py.import("builder_child")?.getattr("Collision")?.call0()?,
        )?;
        // Existing member keeps its name; the new inherited helper receives the suffix.
        assert_eq!(instance.select_builder(py, 12)?, 12);
        assert_eq!(instance.select_builder_builder(py)?.call()?, 6);
        assert_eq!(
            instance
                .select_builder1(py, &token)?
                .call()?
                .into_py_any()
                .bind(py)
                .getattr("value")?
                .extract::<i64>()?,
            21
        );
        assert_eq!(instance.unique_builder(py)?.call()?, 4);
    }};
}

fn main() -> PyResult<()> {
    Python::attach(|py| {
        live::builder_setup::pyo3_embed_python_source_code(py)?;
        check_forwarders!(live, py);
        check_forwarders!(ir, py);
        use trait_only::{builder_child as child, builder_left as left, builder_right as right};
        let instance =
            child::Diamond::from_py_any(py.import("builder_child")?.getattr("Diamond")?.call0()?)?;
        let token = left::Token::new_builder(py)?.call()?;
        // Trait-only and generic diamond calls use the same explicit winner selection as ordinary calls.
        fn selected<T: child::DiamondMethods>(
            value: &T,
            py: Python<'_>,
            token: &left::Token,
        ) -> PyResult<left::Token> {
            <T as left::LeftMethods>::select_builder1(value, py, token)?.call()
        }
        assert_eq!(
            selected(&instance, py, &token)?
                .into_py_any()
                .bind(py)
                .getattr("value")?
                .extract::<i64>()?,
            11
        );
        // Both trait views still resolve Python's current bound method on the actual receiver.
        assert_eq!(
            <child::Diamond as right::RightMethods>::select_builder1(&instance, py, &token)?
                .call()?
                .into_py_any()
                .bind(py)
                .getattr("value")?
                .extract::<i64>()?,
            11
        );
        let instance = child::Collision::from_py_any(
            py.import("builder_child")?.getattr("Collision")?.call0()?,
        )?;
        use child::CollisionMethods as _;
        use left::LeftMethods as _;
        assert_eq!(instance.select_builder(py, 14)?, 14);
        assert_eq!(
            instance
                .select_builder1(py, &token)?
                .call()?
                .into_py_any()
                .bind(py)
                .getattr("value")?
                .extract::<i64>()?,
            11
        );
        println!(
            "PASS: inherited builders; winners; owner-relative types; trait-only; legacy names"
        );
        Ok(())
    })
}
