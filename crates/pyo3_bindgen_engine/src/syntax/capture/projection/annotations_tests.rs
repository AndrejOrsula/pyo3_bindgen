use super::*;
use crate::Config;
use crate::annotation::PropertyAccessor;
use crate::planning::Path;
use crate::schema::ModuleIr;
use crate::syntax::{IrSchemaAnnotations, Module};
#[cfg(test)]
use std::slice;

#[test]
fn missing_observations_keep_types_and_report_each_annotation_loss() {
    // Public capture always acquires facts. Exercise missing acquisition data at
    // the Python-free projection boundary instead.
    let ir: ModuleIr = serde_json::from_value(serde_json::json!({
        "name": "pkg", "is_package": false,
        "functions": [{"name": "pkg.echo", "kind": "Function",
            "params": [{"name": "value", "kind": "PositionalOrKeyword", "annotation": "int"}],
            "return_type": "str"}]
    }))
    .expect("valid projection fixture");
    let cfg = Config::default();
    let module = Module::from_ir(&cfg, &ir).expect("construct acquired module");
    let projected = super::super::project(&[module], &AnnotationFacts::default(), &cfg)
        .expect("project without observations");
    let function = &projected.schema.modules[0].functions[0];
    assert_eq!(function.params[0].annotation, "builtins.int");
    assert_eq!(function.return_type, "builtins.str");
    for position in [Position::Parameter(0), Position::Return] {
        assert!(projected.losses.contains(&super::super::Loss {
            symbol: "pkg.echo".into(),
            position,
            reason: LossReason::MissingObservation,
        }));
    }
}

#[test]
fn getter_fallback_keeps_the_getters_annotation_scope() {
    // Authored IR supports an omitted setter type inheriting the getter type.
    // Public capture refuses IR inputs, so combine this source-neutral model
    // with retained accessor scope at the projection boundary.
    let ir: ModuleIr = serde_json::from_value(serde_json::json!({
        "name": "pkg", "is_package": true,
        "submodules": [
            {"name": "pkg.runtime", "is_package": false,
             "classes": [{"name": "pkg.runtime.Token"},
                {"name": "pkg.runtime.Owner", "properties": [
                    {"name": "pkg.runtime.Owner.value", "py_type": "list[Token]", "readonly": false}
                ]}]},
            {"name": "pkg.getter", "is_package": false,
             "classes": [{"name": "pkg.getter.Token"}]}
        ]
    }))
    .expect("valid getter fallback fixture");
    let cfg = Config::default();
    let mut facts = AnnotationFacts::default();
    let mut module = Module::from_ir_in_schema(
        &cfg,
        &ir,
        &IrSchemaAnnotations::new(slice::from_ref(&ir)),
        &mut facts,
    )
    .expect("construct acquired module and observations");
    let property = &mut module.submodules[0].classes[1].properties[0];
    // A retained live forward name is relative to its annotation scope, unlike
    // the already-qualified type produced by the IR parser above.
    property.annotation = Type::PyList(Box::new(Type::Other("Token".into())));
    property.setter_annotation = property.annotation.clone();
    facts.record_property_annotation_scope(
        "pkg.runtime.Owner.value".into(),
        PropertyAccessor::Getter,
        Some(Path::from_py("pkg.getter")),
        None,
    );
    facts.record_owners(
        "pkg.runtime.Owner",
        &[("value".into(), Path::from_py("pkg.runtime.Owner"))],
    );
    let projected =
        super::super::project(&[module], &facts, &cfg).expect("project getter-derived setter");
    let property = &projected.schema.modules[0].submodules[0].classes[1].properties[0];
    assert_eq!(property.py_type, "builtins.list[pkg.getter.Token]");
    assert_eq!(
        property.setter_type.as_deref(),
        Some("builtins.list[pkg.getter.Token]")
    );
    assert!(!property.readonly);
    assert_eq!(projected.losses, []);
}
