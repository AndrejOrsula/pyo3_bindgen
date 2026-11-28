use super::*;
use crate::enum_metadata::{
    EnumFamily, EnumMember, EnumStorage, EnumValue, EnumValueEntry, MetadataSupport,
};
use serde_json::json;
use std::slice;

fn project_fixture(
    ir: &ModuleIr,
    max_nodes: usize,
    enum_values: &BTreeMap<String, EnumValueEntry>,
) -> Result<Projection> {
    let cfg = Config::default();
    let mut facts = AnnotationFacts::default();
    let module = Module::from_ir_in_schema(
        &cfg,
        ir,
        &IrSchemaAnnotations::new(slice::from_ref(ir)),
        &mut facts,
    )?;
    let budget = BudgetTracker::new(crate::GenerationBudget {
        max_model_nodes: max_nodes,
        ..crate::GenerationBudget::default()
    });
    project_metered(
        &[module],
        &facts,
        &cfg,
        &[],
        &budget,
        false,
        false,
        enum_values,
        &BTreeMap::new(),
        false,
        true,
        false,
    )
}

#[test]
fn retained_definitions_and_references_enforce_projection_node_limits() {
    type Row = (&'static str, serde_json::Value, usize);

    // Isolate the Python-free projection budget from live acquisition's larger
    // observation graph. Each fixture retains its complete IR at the exact limit.
    let rows: [Row; 3] = [
        (
            "enum variants and aliases",
            json!({
                "name": "pkg", "is_package": false,
                "classes": [{"name": "pkg.A"}, {"name": "pkg.B"}],
                "enums": [{"name": "pkg.Color", "kind": "Enum", "variants": [
                    {"py_name": "RED", "value_repr": "1"},
                    {"py_name": "BLUE", "value_repr": "2"}],
                    "aliases": [{"py_name": "CRIMSON", "target_py_name": "RED", "value_repr": "1"}]}]
            }),
            12,
        ),
        (
            "classes and direct bases",
            json!({
                "name": "pkg", "is_package": false,
                "classes": [{"name": "pkg.A"}, {"name": "pkg.B", "base_classes": ["pkg.A"]}]
            }),
            8,
        ),
        (
            "module prelude and imports",
            json!({
                "name": "pkg", "is_package": false,
                "classes": [{"name": "pkg.A"}, {"name": "pkg.B"}],
                "prelude": ["A", "B"],
                "imports": [{"origin": "pkg.A", "target": "pkg.Alias"}]
            }),
            10,
        ),
    ];
    for (case, value, nodes) in rows {
        let ir: ModuleIr = serde_json::from_value(value).expect("valid budget fixture");
        let projected = project_fixture(&ir, nodes, &BTreeMap::new())
            .expect("complete IR fits the exact projection budget");
        assert_eq!(
            projected.schema.modules.as_slice(),
            slice::from_ref(&ir),
            "{case}"
        );
        assert_eq!(projected.losses, [], "{case}");
        let failure = project_fixture(&ir, nodes - 1, &BTreeMap::new())
            .expect_err("one fewer node must reject the retained graph");
        let expected = crate::ResourceLimitExceeded {
            kind: ResourceKind::ModelNodes,
            phase: ResourcePhase::Normalization,
            observed: nodes as u128,
            limit: (nodes - 1) as u128,
        };
        assert!(
            matches!(&failure, crate::PyBindgenError::ResourceLimitExceeded(error) if *error == expected),
            "{case}: {failure}"
        );
    }
}

#[test]
fn class_backed_string_enums_keep_their_transport_with_open_string_sidefacts() {
    // Live acquisition currently rejects this rich family. At the projection
    // boundary, even supported sidefacts must not promote class-backed strings
    // to the external-IR-only bare-string transport.
    let ir: ModuleIr = serde_json::from_value(json!({
        "name": "pkg", "is_package": false,
        "enums": [{"name": "pkg.Label", "kind": "StrEnum", "variants": [
            {"py_name": "RED", "value_repr": "'red'"}]}]
    }))
    .expect("valid string enum fixture");
    let entries = BTreeMap::from([(
        "pkg.Label".into(),
        EnumValueEntry {
            path: "pkg.Label".into(),
            family: EnumFamily::OpenString,
            storage: EnumStorage::String,
            members: vec![EnumMember {
                name: "RED".into(),
                value: EnumValue::String("red".into()),
                alias_of: None,
            }],
            support: MetadataSupport::Supported,
        },
    )]);
    let projected = project_fixture(&ir, usize::MAX, &entries)
        .expect("class-backed string enum stays representable");
    assert_eq!(projected.schema.modules, [ir]);
    assert_eq!(projected.losses, []);
}

#[test]
fn getter_derived_setter_preserves_annotation_losses() {
    // The IR adapter allows an omitted setter annotation to inherit the getter.
    // Public capture accepts only live input, so test this through the projection helper.
    let ir: ModuleIr = serde_json::from_value(json!({
        "name": "pkg", "is_package": false,
        "properties": [{"name": "pkg.value", "py_type": "typing.Callable[[int], str]", "readonly": false}]
    }))
    .expect("valid getter-derived setter fixture");
    let projected =
        project_fixture(&ir, usize::MAX, &BTreeMap::new()).expect("project getter-derived setter");
    let property = &projected.schema.modules[0].properties[0];
    assert_eq!(property.name, "pkg.value");
    assert_eq!(property.py_type, "typing.Any");
    assert_eq!(property.setter_type.as_deref(), Some("typing.Any"));
    assert!(!property.readonly);
    for position in [Position::Getter, Position::Setter] {
        let expected = Loss {
            symbol: "pkg.value".into(),
            position,
            reason: LossReason::AnnotationNotRepresentable,
        };
        assert!(
            projected.losses.contains(&expected),
            "missing {expected:?}: {:?}",
            projected.losses
        );
    }
    assert_eq!(projected.losses.len(), 2);
}
