#[test]
fn malformed_property_setter_signature_falls_back_to_unknown_annotation() {
    let generated = pyo3_bindgen_engine::Codegen::default()
        .module_from_str(
            indoc::indoc! { r#"
                class Widget:
                    @property
                    def value(self) -> int:
                        return 1

                    @value.setter
                    def value(self):
                        pass
            "# },
            "mod_malformed_property_setter",
        )
        .expect("an importable unusual setter must not panic or fail introspection")
        .generate()
        .expect("an unusual setter must still generate safe bindings");

    let generated = prettyplease::unparse(
        &syn::parse2(generated).expect("generated bindings must remain valid Rust syntax"),
    );
    assert!(generated.contains("fn set_value<'py>("));
    assert!(
        generated.contains("p_value: impl ::pyo3::IntoPyObject<'py>"),
        "missing unknown-annotation setter fallback:\n{generated}"
    );
}
