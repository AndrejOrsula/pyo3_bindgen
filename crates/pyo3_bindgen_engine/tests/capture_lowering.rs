use pyo3_bindgen_engine::capture::CaptureOptions;
use pyo3_bindgen_engine::{Codegen, Config};

fn codegen(deduplicate: bool) -> Codegen {
    Codegen::new(Config {
        generate_dependencies: false,
        traverse_submodules: false,
        generate_provenance: false,
        deduplicate_inherited_members: deduplicate,
        ..Config::default()
    })
    .with_capture(CaptureOptions::default().with_allow_partial(true))
    .expect("enable capture")
}

#[test]
fn writable_properties_preserve_none_from_class_declarations() {
    let captured = codegen(false)
        .module_from_str(
            r"
class Declared:
    value: None
    @property
    def value(self): return None
    @value.setter
    def value(self, value): pass
class Slotted:
    __slots__ = ('value',)
    value: None
",
            "capture_lowering_none",
        )
        .expect("register writable properties")
        .capture()
        .expect("capture writable properties");
    for name in ["Declared", "Slotted"] {
        let path = format!("capture_lowering_none.{name}");
        let class = captured.schema().modules[0]
            .classes
            .iter()
            .find(|class| class.name == path)
            .expect("captured property owner");
        let property = class
            .properties
            .iter()
            .find(|property| property.name == format!("{path}.value"))
            .expect("captured writable property");
        assert_eq!(property.py_type, "None", "{name} getter");
        assert_eq!(
            property.setter_type.as_deref(),
            Some("None"),
            "{name} setter"
        );
        assert!(!property.readonly, "{name}");
    }
}

#[test]
fn inherited_members_require_the_matching_member_on_the_declaring_wrapper() {
    type Row = (
        &'static str,
        &'static [&'static str],
        &'static [&'static str],
    );

    for deduplicate in [false, true] {
        let captured = codegen(deduplicate)
            .module_from_str(
                r"
class _Visible(type):
    def __dir__(cls):
        names = super().__dir__()
        return [name for name in names if name not in ('method', 'value')] if cls.__name__ == 'Base' else names
class Base(metaclass=_Visible):
    def method(self) -> int: return 1
    def other_method(self) -> str: return 'other'
    @property
    def value(self) -> int: return 2
    @property
    def other_value(self) -> str: return 'other'
class Child(Base): pass
",
                "capture_lowering_owner",
            )
            .expect("register inherited members with filtered owner discovery")
            .capture()
            .expect("capture inherited members");
        let rows: [Row; 2] = [
            ("Base", &["__init__", "other_method"], &["other_value"]),
            ("Child", &["__init__", "method"], &["value"]),
        ];
        for (name, methods, properties) in rows {
            let path = format!("capture_lowering_owner.{name}");
            let class = captured.schema().modules[0]
                .classes
                .iter()
                .find(|class| class.name == path)
                .expect("captured declaring or derived class");
            let method_names = class
                .methods
                .iter()
                .map(|method| method.name.rsplit('.').next().expect("method name"))
                .collect::<Vec<_>>();
            let property_names = class
                .properties
                .iter()
                .map(|property| property.name.rsplit('.').next().expect("property name"))
                .collect::<Vec<_>>();
            assert_eq!(method_names, methods, "{name}, deduplicate={deduplicate}");
            assert_eq!(
                property_names, properties,
                "{name}, deduplicate={deduplicate}"
            );
        }
        let child = captured.schema().modules[0]
            .classes
            .iter()
            .find(|class| class.name == "capture_lowering_owner.Child")
            .expect("derived class");
        assert_eq!(child.base_classes, ["capture_lowering_owner.Base"]);
        let method = child
            .methods
            .iter()
            .find(|method| method.name == "capture_lowering_owner.Child.method")
            .expect("retained inherited method");
        assert_eq!(method.return_type, "builtins.int");
        assert_eq!(child.properties[0].py_type, "builtins.int");
    }
}
