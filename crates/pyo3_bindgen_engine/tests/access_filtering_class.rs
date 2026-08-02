use indoc::indoc;
use pyo3::types::PyAnyMethods;

#[test]
fn class_name_filter_precedes_hostile_member_access() {
    let generated = pyo3_bindgen_engine::Codegen::default()
        .module_from_str(
            indoc! { r#"
                access_log = []

                class ExplodingDescriptor:
                    def __init__(self, name):
                        self.name = name

                    def __get__(self, instance, owner):
                        access_log.append("descriptor:" + self.name)
                        raise RuntimeError("hostile descriptor was accessed")

                class HostileMeta(type):
                    def __dir__(cls):
                        return [
                            "_private",
                            "tests",
                            "plain_value",
                            "allowed_broken",
                            "__init__",
                            "__call__",
                        ]

                    def __getattribute__(cls, name):
                        if name in {"_private", "tests", "plain_value", "allowed_broken"}:
                            access_log.append("metaclass:" + name)
                        return type.__getattribute__(cls, name)

                class Hostile(metaclass=HostileMeta):
                    _private = ExplodingDescriptor("_private")
                    tests = ExplodingDescriptor("tests")
                    plain_value: int = 42
                    allowed_broken = ExplodingDescriptor("allowed_broken")

                    def __init__(self, value: int):
                        self.value = value

                    def __call__(self, value: int) -> int:
                        return value
            "#},
            "mod_access_filtering_class",
        )
        .expect("hostile class fixture must import")
        .generate_with_report()
        .expect("hostile class fixture must remain recoverable");

    let generated_code = generated.tokens.to_string();
    assert!(
        generated_code
            .split("impl Hostile {")
            .any(|block| block.contains("pub fn new")),
        "the private-name policy must not discard __init__:\n{generated_code}"
    );
    let hostile_methods = generated_code
        .split("pub trait HostileMethods")
        .nth(1)
        .and_then(|rest| rest.split("impl HostileMethods").next())
        .unwrap_or_default();
    assert!(
        hostile_methods.contains("fn call"),
        "the private-name policy must not discard __call__:\n{generated_code}"
    );
    assert!(
        hostile_methods.contains("fn plain_value"),
        "a static-safe annotated class member must remain generated:\n{generated_code}"
    );
    assert!(
        generated.report.diagnostics.iter().any(|diagnostic| {
            diagnostic.code == "class_attribute_inaccessible"
                && diagnostic.path.as_deref()
                    == Some("mod_access_filtering_class.Hostile.allowed_broken")
        }),
        "an allowed failing descriptor must retain its path-qualified diagnostic: {:?}",
        generated.report.diagnostics,
    );

    pyo3::Python::attach(|py| {
        let module = py
            .import(pyo3::intern!(py, "mod_access_filtering_class"))
            .expect("hostile class module must remain imported");
        let access_log = module
            .as_any()
            .getattr(pyo3::intern!(py, "access_log"))
            .expect("fixture access log must be present")
            .extract::<Vec<String>>()
            .expect("fixture access log must contain strings");

        for name in ["_private", "tests"] {
            assert!(
                !access_log.iter().any(|event| {
                    event == &format!("metaclass:{name}") || event == &format!("descriptor:{name}")
                }),
                "filtered class member `{name}` was dynamically accessed: {access_log:?}"
            );
        }
        assert!(
            !access_log
                .iter()
                .any(|event| event == "metaclass:plain_value"),
            "static-safe allowed class member used dynamic metaclass access: {access_log:?}"
        );
        assert!(
            access_log
                .iter()
                .any(|event| event == "metaclass:allowed_broken"),
            "binding-required allowed descriptor must use class access: {access_log:?}"
        );
        assert!(
            access_log
                .iter()
                .any(|event| event == "descriptor:allowed_broken"),
            "allowed class member must still be dynamically inspected: {access_log:?}"
        );
    });
}
