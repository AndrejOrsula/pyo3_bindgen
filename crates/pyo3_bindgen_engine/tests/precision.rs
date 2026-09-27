use pyo3_bindgen_engine::{
    Codegen, Config, SchemaIr,
    analysis::{PrecisionFailureKind, PrecisionPolicy, Reason},
};

fn codegen() -> Codegen {
    let schema: SchemaIr = serde_json::from_str(
        r#"{"modules":[{"name":"precision","is_package":false,"functions":[
          {"name":"precision.missing","kind":"Function","params":[
            {"name":"value","kind":"PositionalOrKeyword","annotation":""}
          ],"return_type":"int"},
          {"name":"precision.intentional","kind":"Function","params":[
            {"name":"value","kind":"PositionalOrKeyword","annotation":"Any"}
          ],"return_type":"Any"},
          {"name":"precision.address","kind":"Function","params":[
            {"name":"value","kind":"PositionalOrKeyword","annotation":"ipaddress.IPv4Address"}
          ],"return_type":"ipaddress.IPv4Address"}
        ]}]}"#,
    )
    .unwrap();
    Codegen::default().modules_from_ir(schema).unwrap()
}

#[test]
fn inclusive_precision_counts_separate_intentional_any_and_keep_rust() {
    let legacy = codegen().generate_artifact_with_report().unwrap();
    let accepted = codegen()
        .generate_artifact_with_precision(PrecisionPolicy::new(2))
        .unwrap();
    let assessment = accepted.assessment();
    assert_eq!(assessment.positions(), 6);
    assert_eq!(assessment.fallback_positions(), 2);
    assert_eq!(assessment.explicit_any_positions(), 2);
    assert_eq!(assessment.matching_positions(), 2);
    assert_eq!(assessment.policy().maximum(), 2);
    assert_eq!(
        legacy.artifact.bytes(),
        accepted.analyzed().generated().artifact.bytes()
    );
    assert!(accepted.analyzed().generated().report.complete);

    let rejected = codegen()
        .generate_artifact_with_precision(PrecisionPolicy::new(1))
        .unwrap_err();
    assert_eq!(rejected.kind(), PrecisionFailureKind::LimitExceeded);
    assert_eq!(rejected.code(), "precision_limit_exceeded");
    assert_eq!(rejected.assessment().unwrap().matching_positions(), 2);
    assert!(rejected.report().complete);
    assert!(rejected.generation_error().is_none());
    assert_eq!(
        rejected.report().operation_id.as_deref(),
        Some(rejected.analysis().unwrap().operation_id())
    );
}

#[test]
fn filters_scope_explanations_and_any_can_be_selected_explicitly() {
    let policy = PrecisionPolicy::new(0)
        .with_symbols(["precision.intentional"])
        .unwrap();
    let accepted = codegen()
        .generate_artifact_with_precision(policy.clone())
        .unwrap();
    assert_eq!(accepted.assessment().positions(), 2);
    assert_eq!(accepted.assessment().matching_positions(), 0);
    assert_eq!(accepted.assessment().fallback_positions(), 0);
    assert_eq!(accepted.assessment().explicit_any_positions(), 2);
    assert!(
        accepted
            .analyzed()
            .analysis()
            .positions()
            .iter()
            .all(|position| position.identity().symbol() == "precision.intentional")
    );
    assert_eq!(
        codegen()
            .generate_artifact_with_report()
            .unwrap()
            .artifact
            .bytes(),
        accepted.analyzed().generated().artifact.bytes()
    );

    let rejected = codegen()
        .generate_artifact_with_precision(policy.with_reasons([Reason::ExplicitAny]).unwrap())
        .unwrap_err();
    assert_eq!(rejected.assessment().unwrap().matching_positions(), 2);
    assert_eq!(rejected.kind(), PrecisionFailureKind::LimitExceeded);
}

#[test]
fn each_explicit_filter_must_match_and_empty_selection_precedes_limit() {
    let failure = codegen()
        .generate_artifact_with_precision(
            PrecisionPolicy::new(0)
                .with_symbols(["precision.*", "precision.typo"])
                .unwrap(),
        )
        .unwrap_err();
    assert_eq!(failure.kind(), PrecisionFailureKind::EmptySelection);
    assert_eq!(failure.code(), "precision_empty_selection");
    assert_eq!(failure.unmatched_symbols(), &["precision.typo"]);
    assert_eq!(failure.assessment().unwrap().matching_positions(), 2);
    assert!(failure.report().complete);
}

#[test]
fn malformed_patterns_and_non_precision_reasons_are_configuration_errors() {
    for pattern in ["", ".", "a..b", "a*", "a.?", "a.[b]", "a\\b", "a b", "a.\n"] {
        let error = PrecisionPolicy::new(0).with_symbols([pattern]).unwrap_err();
        assert_eq!(error.code(), "invalid_precision_policy");
    }
    assert!(
        PrecisionPolicy::new(0)
            .with_symbols(Vec::<String>::new())
            .is_err()
    );
    assert!(PrecisionPolicy::new(0).with_reasons([]).is_err());
    for reason in [Reason::Mapped, Reason::ConstructorSelf, Reason::SetterUnit] {
        assert!(PrecisionPolicy::new(0).with_reasons([reason]).is_err());
    }
    assert!(
        PrecisionPolicy::new(0)
            .with_symbols(["*", "α.member", "a.*"])
            .is_ok()
    );
}

#[test]
fn policy_sets_are_canonical_but_semantic_changes_have_distinct_identity() {
    let first = PrecisionPolicy::new(2)
        .with_symbols(["precision.*", "precision.missing", "precision.*"])
        .unwrap()
        .with_reasons([
            Reason::MissingAnnotation,
            Reason::IpAddressWidened,
            Reason::MissingAnnotation,
        ])
        .unwrap();
    let equivalent = PrecisionPolicy::new(2)
        .with_reasons([Reason::IpAddressWidened, Reason::MissingAnnotation])
        .unwrap()
        .with_symbols(["precision.missing", "precision.*"])
        .unwrap();
    assert_eq!(first, equivalent);
    let first = codegen().generate_artifact_with_precision(first).unwrap();
    let equivalent = codegen()
        .generate_artifact_with_precision(equivalent)
        .unwrap();
    assert_eq!(
        first.analyzed().analysis(),
        equivalent.analyzed().analysis()
    );
    for policy in [
        PrecisionPolicy::new(3)
            .with_symbols(["precision.*", "precision.missing"])
            .unwrap()
            .with_reasons([Reason::IpAddressWidened, Reason::MissingAnnotation])
            .unwrap(),
        PrecisionPolicy::new(2)
            .with_symbols(["precision.missing"])
            .unwrap()
            .with_reasons([Reason::IpAddressWidened, Reason::MissingAnnotation])
            .unwrap(),
        PrecisionPolicy::new(2)
            .with_symbols(["precision.*", "precision.missing"])
            .unwrap()
            .with_reasons([Reason::MissingAnnotation])
            .unwrap(),
    ] {
        let changed = codegen().generate_artifact_with_precision(policy).unwrap();
        assert_ne!(
            first.analyzed().analysis().operation_id(),
            changed.analyzed().analysis().operation_id()
        );
        assert_eq!(
            first.analyzed().generated().artifact.bytes(),
            changed.analyzed().generated().artifact.bytes()
        );
    }
    let ordinary = codegen().generate_artifact_with_analysis().unwrap();
    assert_ne!(
        ordinary.analysis().operation_id(),
        first.analyzed().analysis().operation_id()
    );
}

#[test]
fn prefix_boundaries_do_not_select_similarly_named_modules() {
    let extra: SchemaIr = serde_json::from_str(r#"{"modules":[{"name":"precision_extra","is_package":false,"functions":[{"name":"precision_extra.f","kind":"Function","return_type":""}]}]}"#).unwrap();
    let scoped = codegen()
        .modules_from_ir(extra.clone())
        .unwrap()
        .generate_artifact_with_precision(
            PrecisionPolicy::new(2)
                .with_symbols(["precision.*"])
                .unwrap(),
        )
        .unwrap();
    assert_eq!(scoped.assessment().positions(), 6);
    assert!(
        scoped
            .analyzed()
            .generated()
            .artifact
            .contents()
            .contains("mod precision_extra")
    );
    let all = codegen()
        .modules_from_ir(extra)
        .unwrap()
        .generate_artifact_with_precision(PrecisionPolicy::new(3).with_symbols(["*"]).unwrap())
        .unwrap();
    assert_eq!(all.assessment().positions(), 7);
    assert_eq!(all.assessment().matching_positions(), 3);
}

#[test]
fn nested_reasons_and_multiple_container_causes_count_once_per_position() {
    let schema: SchemaIr = serde_json::from_str(r#"{"modules":[{"name":"nested","is_package":false,"functions":[
      {"name":"nested.f","kind":"Function","params":[{"name":"value","kind":"PositionalOrKeyword","annotation":"tuple[list[Any], list[Missing]]"}],"return_type":"dict[list[int], Any]"}
    ]}]}"#).unwrap();
    let accepted = Codegen::default()
        .modules_from_ir(schema)
        .unwrap()
        .generate_artifact_with_precision(PrecisionPolicy::new(2))
        .unwrap();
    assert_eq!(accepted.assessment().positions(), 2);
    assert_eq!(accepted.assessment().fallback_positions(), 2);
    assert_eq!(accepted.assessment().explicit_any_positions(), 1);
    assert_eq!(accepted.assessment().matching_positions(), 2);
    assert!(
        accepted
            .analyzed()
            .analysis()
            .positions()
            .iter()
            .flat_map(|position| position.mappings())
            .flat_map(|mapping| mapping.components())
            .any(|component| component.owned_reasons().len() == 2)
    );
}

#[test]
fn aliases_and_inherited_forwarders_do_not_inflate_policy_counts() {
    let mut schema: SchemaIr =
        serde_json::from_str(include_str!("fixtures/compatibility/schema.json")).unwrap();
    let method = &mut schema.modules[0].classes[0].methods[1];
    method.params[1].annotation.clear();
    method.return_type = "list[Missing]".into();
    // An inherited inherent forwarder resolves a collision between two base traits.
    // A lone base method remains available through its trait without such a forwarder.
    let mut other = schema.modules[0].classes[0].clone();
    other.name = "compatibility.Other".into();
    other.methods = vec![other.methods[1].clone()];
    other.methods[0].name = "compatibility.Other.method".into();
    other.properties.clear();
    schema.modules[0].classes[1]
        .base_classes
        .push(other.name.clone());
    schema.modules[0].classes.push(other);
    for forwarders in [true, false] {
        let generator = Codegen::new(Config {
            generate_inherent_forwarders: forwarders,
            ..Config::default()
        })
        .modules_from_ir(schema.clone())
        .unwrap();
        let accepted = generator
            .clone()
            .generate_artifact_with_precision(
                PrecisionPolicy::new(2)
                    .with_symbols(["compatibility.Base.method"])
                    .unwrap(),
            )
            .unwrap();
        assert_eq!(accepted.assessment().positions(), 2);
        assert_eq!(accepted.assessment().matching_positions(), 2);
        assert_eq!(accepted.analyzed().analysis().exports().len(), 1);
        if forwarders {
            assert!(
                accepted
                    .analyzed()
                    .analysis()
                    .positions()
                    .iter()
                    .flat_map(|position| position.mappings())
                .flat_map(|mapping| mapping.locations())
                .any(|location| matches!(location.scope(), pyo3_bindgen_engine::analysis::RustScope::Inherent { class, delegate: Some(_) } if class == "Child"))
            );
        }
        let alias = generator
            .generate_artifact_with_precision(
                PrecisionPolicy::new(2)
                    .with_symbols(["compatibility_alias.Renamed.*"])
                    .unwrap(),
            )
            .unwrap_err();
        assert_eq!(alias.kind(), PrecisionFailureKind::EmptySelection);
    }
}

#[test]
fn live_policy_uses_only_the_selected_candidate_and_preserves_overrides() {
    for count in [1, 40] {
        let methods = (0..count).map(|index| format!("    def method_{index}(self, value, text: str) -> int:\n        \"\"\"Substantial inherited method for exact adaptive selection.\"\"\"\n        return 1\n")).collect::<String>();
        let source = format!(
            "class Base:\n{methods}\nclass Child(Base): pass\nclass Override(Base):\n    def method_0(self, value: int, text: str) -> int: return value\n"
        );
        let mut reference = None;
        for deduplicate in [true, false] {
            let generator = Codegen::new(Config {
                generate_dependencies: false,
                traverse_submodules: false,
                deduplicate_inherited_members: deduplicate,
                ..Config::default()
            })
            .with_analysis()
            .unwrap()
            .module_from_str(&source, "precision_inheritance")
            .unwrap();
            let accepted = generator
                .clone()
                .generate_artifact_with_precision(
                    PrecisionPolicy::new(count)
                        .with_symbols([
                            "precision_inheritance.Base.*",
                            "precision_inheritance.Override.*",
                        ])
                        .unwrap(),
                )
                .unwrap();
            assert_eq!(accepted.assessment().positions(), count * 3 + 3);
            assert_eq!(accepted.assessment().matching_positions(), count);
            assert_eq!(
                accepted.analyzed().analysis().selected_model(),
                if !deduplicate || count == 1 {
                    "single"
                } else {
                    "deduplicated"
                }
            );
            let positions = accepted
                .analyzed()
                .analysis()
                .positions()
                .iter()
                .map(|position| position.identity().clone())
                .collect::<Vec<_>>();
            if let Some(reference) = &reference {
                assert_eq!(&positions, reference);
            }
            reference = Some(positions);
            let rejected = generator
                .generate_artifact_with_precision(
                    PrecisionPolicy::new(count - 1)
                        .with_symbols([
                            "precision_inheritance.Base.*",
                            "precision_inheritance.Override.*",
                        ])
                        .unwrap(),
                )
                .unwrap_err();
            assert_eq!(rejected.kind(), PrecisionFailureKind::LimitExceeded);
            assert_eq!(rejected.assessment().unwrap().matching_positions(), count);
        }
    }
}

#[test]
fn generation_and_filter_state_budget_failures_keep_typed_errors() {
    use pyo3_bindgen_engine::{GenerationBudget, PyBindgenError, ResourceKind, ResourcePhase};
    let empty = Codegen::default()
        .generate_artifact_with_precision(PrecisionPolicy::new(0))
        .unwrap_err();
    assert_eq!(empty.kind(), PrecisionFailureKind::Generation);
    assert!(empty.generation_error().is_some());
    assert!(empty.analysis().is_none());
    assert_eq!(empty.report().operation_id.as_deref(), Some("unavailable"));
    let failure = codegen()
        .with_budget(GenerationBudget {
            max_model_nodes: 256,
            ..GenerationBudget::default()
        })
        .generate_artifact_with_precision(
            PrecisionPolicy::new(0)
                .with_symbols((0..257).map(|index| format!("precision.missing_{index}")))
                .unwrap(),
        )
        .unwrap_err();
    assert_eq!(failure.kind(), PrecisionFailureKind::Generation);
    assert!(
        matches!(failure.generation_error(), Some(PyBindgenError::ResourceLimitExceeded(error))
        if error.kind == ResourceKind::ModelNodes && error.phase == ResourcePhase::Emission && error.observed == 257)
    );
    assert!(
        failure
            .report()
            .operation_id
            .as_deref()
            .unwrap()
            .starts_with("op:")
    );
}
