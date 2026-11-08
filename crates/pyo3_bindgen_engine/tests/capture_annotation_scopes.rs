use pyo3_bindgen_engine::capture::{CaptureLossReason, CaptureOptions, CapturePosition};
use pyo3_bindgen_engine::{Codegen, Config, GenerationOptions};

fn codegen() -> Codegen {
    Codegen::new(Config {
        generate_dependencies: false,
        traverse_submodules: false,
        generate_provenance: false,
        deduplicate_inherited_members: false,
        ..Config::default()
    })
    .with_capture(CaptureOptions::default().with_allow_partial(true))
    .expect("enable partial capture")
}

#[test]
fn literal_policy_keeps_ordinary_annotations_lossless() {
    for enabled in [false, true] {
        let captured = codegen()
            .with_generation_options(GenerationOptions::new().with_literal_unions(enabled))
            .module_from_str(
                "def echo(value: int) -> int: return value\n",
                "capture_ordinary_annotation",
            )
            .expect("register ordinary annotations")
            .capture()
            .expect("capture ordinary annotations");
        let function = &captured.schema().modules[0].functions[0];
        assert_eq!(function.params[0].annotation, "builtins.int");
        assert_eq!(function.return_type, "builtins.int");
        let annotation_loss_count = captured
            .manifest()
            .assessment()
            .losses()
            .iter()
            .filter(|loss| loss.reason() != CaptureLossReason::OverloadsUnavailable)
            .count();
        assert_eq!(annotation_loss_count, 0, "{enabled}");
    }
}

#[test]
fn property_types_keep_declaration_and_each_accessor_module() {
    type Row = (&'static str, &'static str, &'static str);

    let captured = codegen()
        .module_from_str(
            r"
from __future__ import annotations
class Token: pass
class Fields:
    declared: list['Token']
    mixed: list['Token']
",
            "capture_scope_fields",
        )
        .expect("register field declaration scope")
        .module_from_str(
            r"
from __future__ import annotations
class Token: pass
def _get(self) -> list['Token']: return []
",
            "capture_scope_getter",
        )
        .expect("register getter scope")
        .module_from_str(
            r"
from __future__ import annotations
class Token: pass
def _set(self, value: list['Token']): pass
",
            "capture_scope_setter",
        )
        .expect("register setter scope")
        .module_from_str(
            r"
from capture_scope_fields import Fields as _Fields
from capture_scope_getter import _get
from capture_scope_setter import _set
class Token: pass
class Owner(_Fields):
    def _untyped_get(self): return []
    def _untyped_set(self, value): pass
    declared = property(_untyped_get, _untyped_set)
    mixed = property(_get, _untyped_set)
    explicit = property(_get, _set)
",
            "capture_scope_owner",
        )
        .expect("register properties with distinct annotation scopes")
        .capture()
        .expect("capture property annotation scopes");
    let owner = captured
        .schema()
        .modules
        .iter()
        .find(|module| module.name == "capture_scope_owner")
        .expect("owner module")
        .classes
        .iter()
        .find(|class| class.name == "capture_scope_owner.Owner")
        .expect("owner class");
    let rows: [Row; 3] = [
        (
            "declared",
            "builtins.list[capture_scope_fields.Token]",
            "builtins.list[capture_scope_fields.Token]",
        ),
        (
            "mixed",
            "builtins.list[capture_scope_getter.Token]",
            "builtins.list[capture_scope_fields.Token]",
        ),
        (
            "explicit",
            "builtins.list[capture_scope_getter.Token]",
            "builtins.list[capture_scope_setter.Token]",
        ),
    ];
    for (name, getter, setter) in rows {
        let path = format!("capture_scope_owner.Owner.{name}");
        let property = owner
            .properties
            .iter()
            .find(|property| property.name == path)
            .expect("captured property");
        assert_eq!(property.py_type, getter, "{name} getter");
        assert_eq!(
            property.setter_type.as_deref(),
            Some(setter),
            "{name} setter"
        );
        assert!(!property.readonly, "{name}");
    }
}

#[test]
fn nested_annotation_resolution_respects_module_and_lexical_scope() {
    type Row = (&'static str, &'static str);

    let captured = codegen()
        .with_generation_options(GenerationOptions::new().with_nested_classes(true))
        .module_from_str(
            r#"
class Remote:
    class Inner: pass
class Nested: pass
_scope = {'__name__': __name__}
exec("def _get_foreign(self) -> 'Nested': return None", _scope)
_get_foreign = _scope['_get_foreign']
"#,
            "capture_nested_remote",
        )
        .expect("register remote nested scope")
        .module_from_str(
            r"
from capture_nested_remote import Remote as Foreign, _get_foreign
class Local:
    class Inner:
        def sibling(self) -> 'Sibling': return None
    class Sibling: pass
Alias = Local
def local_alias() -> 'Alias.Inner': return None
def foreign_alias() -> 'Foreign.Inner': return None
class Host:
    class Nested: pass
    value = property(_get_foreign)
",
            "capture_nested_scopes",
        )
        .expect("register local nested scopes")
        .capture()
        .expect("capture nested annotation scopes");
    let module = captured
        .schema()
        .modules
        .iter()
        .find(|module| module.name == "capture_nested_scopes")
        .expect("local module");
    let rows: [Row; 2] = [
        ("local_alias", "capture_nested_scopes.Local.Inner"),
        ("foreign_alias", "typing.Any"),
    ];
    for (name, annotation) in rows {
        let function = module
            .functions
            .iter()
            .find(|function| function.name == format!("capture_nested_scopes.{name}"))
            .expect("captured alias function");
        assert_eq!(function.return_type, annotation, "{name}");
    }
    let inner = module
        .classes
        .iter()
        .find(|class| class.name == "capture_nested_scopes.Local.Inner")
        .expect("local nested class");
    let sibling = inner
        .methods
        .iter()
        .find(|method| method.name.ends_with(".sibling"))
        .expect("nested sibling method");
    assert_eq!(sibling.return_type, "capture_nested_scopes.Local.Sibling");
    let host = module
        .classes
        .iter()
        .find(|class| class.name == "capture_nested_scopes.Host")
        .expect("host class");
    let value = host
        .properties
        .iter()
        .find(|property| property.name == "capture_nested_scopes.Host.value")
        .expect("foreign getter property");
    assert_eq!(value.py_type, "capture_nested_remote.Nested");
    assert!(
        captured
            .manifest()
            .assessment()
            .losses()
            .iter()
            .any(|loss| {
                loss.symbol() == "capture_nested_scopes.foreign_alias"
                    && loss.position() == &CapturePosition::Return
                    && loss.reason() == CaptureLossReason::AnnotationNotRepresentable
            })
    );
}
