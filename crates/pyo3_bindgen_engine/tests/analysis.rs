#![allow(clippy::unwrap_used)]
use pyo3_bindgen_engine::analysis::{
    AnnotationStatus, GenerationAnalysis, PositionKind, Reason, TypeOrigin,
};
use pyo3_bindgen_engine::{Codegen, Config, SchemaIr};
use std::fmt::Write as _;

#[path = "test_support/analysis_syntax.rs"]
mod analysis_syntax;

fn schema() -> SchemaIr {
    serde_json::from_str(
        r#"{"modules":[{"name":"explain","is_package":false,
      "functions":[
        {"name":"explain.choose","kind":"Function","params":[
          {"name":"value","kind":"PositionalOrKeyword","annotation":"Any"},
          {"name":"other","kind":"PositionalOrKeyword","annotation":""}
        ],"return_type":"None"},
        {"name":"explain.address","kind":"Function","params":[
          {"name":"value","kind":"PositionalOrKeyword","annotation":"ipaddress.IPv4Address"}
        ],"return_type":"list[ipaddress.IPv4Address]"}
      ],
      "properties":[{"name":"explain.value","py_type":"int","readonly":false}]
    }]}"#,
    )
    .unwrap()
}

fn position<'a>(
    analysis: &'a GenerationAnalysis,
    symbol: &str,
    kind: PositionKind,
) -> &'a pyo3_bindgen_engine::analysis::TypePosition {
    analysis
        .positions()
        .iter()
        .find(|position| {
            position.identity().symbol() == symbol && position.identity().kind() == &kind
        })
        .unwrap_or_else(|| panic!("missing position {symbol} {kind:?}"))
}

#[test]
fn observed_analysis_preserves_rust_and_explains_actual_direction() {
    let codegen = Codegen::default().modules_from_ir(schema()).unwrap();
    let legacy = codegen.clone().generate_artifact_with_report().unwrap();
    let analyzed = codegen.generate_artifact_with_analysis().unwrap();
    assert_eq!(
        legacy.artifact.bytes(),
        analyzed.generated().artifact.bytes()
    );
    assert_eq!(legacy.work, analyzed.generated().work);
    let analysis = analyzed.analysis();
    assert_eq!(analysis.selected_model(), "single");
    assert!(analysis.operation_id().starts_with("op:fnv1a64:"));
    assert_eq!(
        analyzed.generated().report.operation_id.as_deref(),
        Some(analysis.operation_id())
    );
    let mut report = analyzed.generated().report.clone();
    report.operation_id = legacy.report.operation_id.clone();
    assert_eq!(
        serde_json::to_vec(&report).unwrap(),
        serde_json::to_vec(&legacy.report).unwrap()
    );

    let any = position(
        analysis,
        "explain.choose",
        PositionKind::Parameter { ordinal: 0 },
    );
    assert!(!any.has_fallback());
    assert_eq!(
        any.mappings()[0].components()[0].parameter_reasons(),
        &[Reason::ExplicitAny]
    );
    let missing = position(
        analysis,
        "explain.choose",
        PositionKind::Parameter { ordinal: 1 },
    );
    assert!(missing.has_fallback());
    assert_eq!(
        missing.mappings()[0].annotation().status(),
        AnnotationStatus::Absent
    );
    assert_eq!(
        missing.mappings()[0].components()[0].parameter_reasons(),
        &[Reason::MissingAnnotation]
    );
    assert_eq!(
        position(analysis, "explain.choose", PositionKind::Return).mappings()[0].components()[0]
            .owned_reasons(),
        &[Reason::NoneDynamic]
    );

    let ip = position(
        analysis,
        "explain.address",
        PositionKind::Parameter { ordinal: 0 },
    );
    assert!(!ip.has_fallback());
    assert_eq!(
        ip.mappings()[0].components()[0].owned_reasons(),
        &[Reason::IpAddressWidened]
    );
    assert_eq!(
        ip.mappings()[0].components()[0].parameter_reasons(),
        &[Reason::Mapped]
    );
    let list = position(analysis, "explain.address", PositionKind::Return);
    assert!(list.has_fallback());
    assert_eq!(list.mappings()[0].components()[1].path(), &[0]);
    assert_eq!(
        list.mappings()[0].components()[1].parameter_reasons(),
        &[Reason::IpAddressWidened]
    );

    let setter = position(analysis, "explain.value", PositionKind::Setter);
    assert_eq!(setter.mappings()[0].origin(), TypeOrigin::Getter);
    assert_eq!(
        setter.mappings()[0].annotation().status(),
        AnnotationStatus::Absent
    );
    assert_eq!(
        setter.mappings()[0].effective_annotation().spelling(),
        Some("int")
    );
    assert!(!setter.has_fallback());
}

#[test]
fn analysis_identity_is_deterministic_and_canonicalizes_config_sets() {
    let generate = |names: Vec<String>| {
        Codegen::new(Config {
            blocklist_names: names,
            ..Config::default()
        })
        .modules_from_ir(schema())
        .unwrap()
        .generate_artifact_with_analysis()
        .unwrap()
    };
    let first = generate(vec!["z".into(), "a".into(), "z".into()]);
    let second = generate(vec!["a".into(), "z".into()]);
    assert_eq!(first.analysis(), second.analysis());
    assert_ne!(
        first.analysis().operation_id(),
        generate(vec!["b".into()]).analysis().operation_id()
    );
}

#[test]
fn analysis_identity_retains_ordered_roots_and_live_acquisition_option() {
    let mut roots: SchemaIr = serde_json::from_str(
        r#"{"modules":[{"name":"first","is_package":false},{"name":"second","is_package":false}]}"#,
    )
    .unwrap();
    let first = Codegen::default()
        .modules_from_ir(roots.clone())
        .unwrap()
        .generate_artifact_with_analysis()
        .unwrap();
    roots.modules.reverse();
    let second = Codegen::default()
        .modules_from_ir(roots)
        .unwrap()
        .generate_artifact_with_analysis()
        .unwrap();
    assert_ne!(
        first.analysis().operation_id(),
        second.analysis().operation_id()
    );
    let config = Config {
        traverse_submodules: false,
        ..Config::default()
    };
    let plain = Codegen::new(config.clone())
        .module_from_str("def f(): return 1\n", "analysis_option_identity")
        .unwrap()
        .generate_artifact_with_analysis()
        .unwrap();
    let opted_in = Codegen::new(config)
        .with_analysis()
        .unwrap()
        .module_from_str("def f(): return 1\n", "analysis_option_identity")
        .unwrap()
        .generate_artifact_with_analysis()
        .unwrap();
    assert_ne!(
        plain.analysis().operation_id(),
        opted_in.analysis().operation_id()
    );
    assert_eq!(
        plain.generated().artifact.bytes(),
        opted_in.generated().artifact.bytes()
    );
}

#[test]
fn analysis_budget_is_independent_correlated_and_inclusive() {
    use pyo3_bindgen_engine::{GenerationBudget, PyBindgenError, ResourceKind, ResourcePhase};
    let codegen = Codegen::default().modules_from_ir(schema()).unwrap();
    let analyzed = codegen.clone().generate_artifact_with_analysis().unwrap();
    analysis_syntax::assert_matches(&analyzed);
    let nodes = analyzed.analysis().model_nodes();
    let budget = GenerationBudget {
        max_model_nodes: nodes - 1,
        ..GenerationBudget::default()
    };
    codegen
        .clone()
        .with_budget(budget)
        .generate_artifact_with_report()
        .unwrap();
    let failure = codegen
        .clone()
        .with_budget(budget)
        .generate_artifact_with_analysis_detailed()
        .unwrap_err();
    assert!(
        matches!(failure.error(), PyBindgenError::ResourceLimitExceeded(error)
        if error.kind == ResourceKind::ModelNodes && error.phase == ResourcePhase::Emission
            && error.observed == nodes as u128 && error.limit == (nodes - 1) as u128)
    );
    assert_eq!(
        failure.report().operation_id.as_deref(),
        Some(analyzed.analysis().operation_id())
    );
    let exact = codegen
        .with_budget(GenerationBudget {
            max_model_nodes: nodes,
            ..budget
        })
        .generate_artifact_with_analysis()
        .unwrap();
    assert_eq!(exact.analysis(), analyzed.analysis());
}

#[test]
fn ir_inheritance_aliases_and_suppression_match_independent_rust_syntax() {
    let schema: SchemaIr =
        serde_json::from_str(include_str!("fixtures/compatibility/schema.json")).unwrap();
    let mut reference = None;
    for forwarders in [true, false] {
        let analyzed = Codegen::new(Config {
            generate_inherent_forwarders: forwarders,
            ..Config::default()
        })
        .modules_from_ir(schema.clone())
        .unwrap()
        .generate_artifact_with_analysis()
        .unwrap();
        analysis_syntax::assert_matches(&analyzed);
        let positions = analyzed
            .analysis()
            .positions()
            .iter()
            .map(|position| (position.identity().clone(), position.has_fallback()))
            .collect::<Vec<_>>();
        if let Some(reference) = &reference {
            assert_eq!(&positions, reference);
        }
        reference = Some(positions);
        assert!(!analyzed.analysis().positions().iter().any(|position| {
            position
                .identity()
                .symbol()
                .starts_with("compatibility.Child.")
        }));
        let parameter = position(
            analyzed.analysis(),
            "compatibility.Base.method",
            PositionKind::Parameter { ordinal: 1 },
        );
        assert_eq!(parameter.mappings()[0].python_parameter(), Some("extra"));
        assert_eq!(analyzed.analysis().exports().len(), 1);
    }
}

#[test]
fn maintained_live_corpus_and_default_surface_have_complete_syntax_coverage() {
    let source = include_str!("fixtures/compatibility/module.py");
    let aliases = include_str!("fixtures/compatibility/aliases.py");
    for enums in [true, false] {
        let config = Config {
            generate_dependencies: false,
            traverse_submodules: false,
            generate_provenance: false,
            generate_enums: enums,
            ..Config::default()
        };
        let source_codegen = Codegen::new(config.clone())
            .module_from_str(source, "compatibility")
            .unwrap()
            .module_from_str(aliases, "compatibility_alias")
            .unwrap();
        let imported_codegen = pyo3::Python::attach(|py| {
            Codegen::new(config)
                .module(&py.import("compatibility").unwrap())
                .unwrap()
                .module(&py.import("compatibility_alias").unwrap())
                .unwrap()
        });
        for codegen in [source_codegen, imported_codegen] {
            let legacy = codegen.clone().generate_artifact_with_report().unwrap();
            let analyzed = codegen.generate_artifact_with_analysis().unwrap();
            assert_eq!(
                legacy.artifact.bytes(),
                analyzed.generated().artifact.bytes()
            );
            analysis_syntax::assert_matches(&analyzed);
        }
    }
    let analyzed = Codegen::default()
        .module_from_str(
            include_str!("fixtures/compatibility/default.py"),
            "analysis_default_corpus",
        )
        .unwrap()
        .generate_artifact_with_analysis()
        .unwrap();
    analysis_syntax::assert_matches(&analyzed);
}

#[test]
fn type_aliases_and_collision_selected_preludes_match_rust() {
    let schema: SchemaIr = serde_json::from_str(
        r#"{"modules":[{"name":"edges","is_package":false,
        "type_vars":["edges.T","edges.type"], "classes":[{"name":"edges.prelude"}],
        "functions":[{"name":"edges.answer","kind":"Function","return_type":"int"}],
        "imports":[{"origin":"edges.answer","target":"edges.gen"}],
        "prelude":["T","type","answer","gen","prelude"]
    }]}"#,
    )
    .unwrap();
    for (imports, preludes, aliases) in [
        (true, true, true),
        (false, true, true),
        (true, false, true),
        (true, true, false),
    ] {
        let mut schema = schema.clone();
        schema.modules[0].prelude.retain(|name| {
            (imports || name != "gen") && (aliases || !matches!(name.as_str(), "T" | "type"))
        });
        let analyzed = Codegen::new(Config {
            generate_imports: imports,
            generate_preludes: preludes,
            generate_type_vars: aliases,
            ..Config::default()
        })
        .modules_from_ir(schema)
        .unwrap()
        .generate_artifact_with_analysis()
        .unwrap();
        analysis_syntax::assert_matches(&analyzed);
        let positions = analyzed
            .analysis()
            .positions()
            .iter()
            .filter(|position| position.identity().kind() == &PositionKind::TypeAlias)
            .collect::<Vec<_>>();
        assert_eq!(positions.len(), if aliases { 2 } else { 0 });
        for position in positions {
            assert!(position.has_fallback());
            assert_eq!(
                position.mappings()[0].components()[0].owned_reasons(),
                &[Reason::TypeVariable]
            );
        }
        if preludes {
            assert!(
                analyzed
                    .analysis()
                    .exports()
                    .iter()
                    .any(|edge| edge.target() == "edges::prelude1::prelude")
            );
        }
    }
}

#[test]
fn container_and_missing_declaration_reasons_follow_selected_branches() {
    let schema: SchemaIr = serde_json::from_str(
        r#"{"modules":[{"name":"reasons","is_package":false,
      "classes":[{"name":"reasons.Known"}], "type_vars":["reasons.T"],
      "functions":[
        {"name":"reasons.dict","kind":"Function","return_type":"dict[list[int], Any]"},
        {"name":"reasons.frozen","kind":"Function","return_type":"frozenset[int]"},
        {"name":"reasons.set","kind":"Function","return_type":"set[list[int]]"},
        {"name":"reasons.tuple","kind":"Function","return_type":"tuple[int, ...]"},
        {"name":"reasons.mixed","kind":"Function","return_type":"tuple[Any, Sequence[int]]"},
        {"name":"reasons.known","kind":"Function","return_type":"reasons.Known"},
        {"name":"reasons.unknown","kind":"Function","return_type":"Missing"},
        {"name":"reasons.variable","kind":"Function","return_type":"reasons.T"},
        {"name":"reasons.numpy","kind":"Function","return_type":"numpy.ndarray"},
        {"name":"reasons.complex","kind":"Function","return_type":"complex"}
      ]}]}"#,
    )
    .unwrap();
    let analyzed = Codegen::new(Config {
        generate_classes: false,
        ..Config::default()
    })
    .modules_from_ir(schema)
    .unwrap()
    .generate_artifact_with_analysis()
    .unwrap();
    analysis_syntax::assert_matches(&analyzed);
    let returned = |name| {
        position(
            analyzed.analysis(),
            &format!("reasons.{name}"),
            PositionKind::Return,
        )
    };
    for (name, reasons) in [
        (
            "dict",
            vec![
                Reason::DictionaryUnhashableKey,
                Reason::DictionaryDynamicValue,
            ],
        ),
        ("frozen", vec![Reason::FrozenSetElementErased]),
        ("set", vec![Reason::SetElementErased]),
        ("tuple", vec![Reason::TupleElementsErased]),
        ("known", vec![Reason::KnownTypeUnavailable]),
        ("unknown", vec![Reason::UnresolvedReference]),
        ("variable", vec![Reason::TypeVariable]),
    ] {
        assert_eq!(
            returned(name).mappings()[0].components()[0].owned_reasons(),
            reasons,
            "{name}"
        );
        assert_eq!(returned(name).mappings()[0].components().len(), 1);
        assert!(returned(name).has_fallback());
    }
    let mixed = &returned("mixed").mappings()[0];
    assert_eq!(
        mixed
            .effective_annotation()
            .causes()
            .iter()
            .map(|cause| cause.code())
            .collect::<Vec<_>>(),
        ["explicit_any", "sequence"]
    );
    for component in &mixed.components()[1..] {
        assert_eq!(component.owned_reasons(), &[Reason::DynamicAnnotation]);
    }
    assert_eq!(
        returned("numpy").mappings()[0].components()[0].owned_reasons(),
        &[if cfg!(feature = "numpy") {
            Reason::NumpyUntyped
        } else {
            Reason::UnresolvedReference
        }]
    );
    assert!(!returned("complex").has_fallback());
    assert_eq!(
        returned("complex").mappings()[0]
            .owned_type()
            .contains("Complex64"),
        cfg!(feature = "num-complex")
    );
}

#[test]
fn live_inherited_positions_are_canonical_across_deduplicated_and_flat_emission() {
    let methods = (0..40).fold(String::new(), |mut methods, index| {
        writeln!(methods, "    def method_{index}(self, value, text: str) -> int:\n        \"\"\"Substantial inherited method for exact adaptive selection.\"\"\"\n        return 1").unwrap();
        methods
    });
    let source = format!(
        "class Base:\n{methods}\nclass Child(Base):\n    pass\nclass Override(Base):\n    def method_0(self, value: int, text: str) -> int: return value\n"
    );
    let mut reference: Option<Vec<_>> = None;
    for deduplicate in [true, false] {
        let analyzed = Codegen::new(Config {
            traverse_submodules: false,
            generate_dependencies: false,
            deduplicate_inherited_members: deduplicate,
            ..Config::default()
        })
        .with_analysis()
        .unwrap()
        .module_from_str(&source, "analysis_inheritance")
        .unwrap()
        .generate_artifact_with_analysis()
        .unwrap();
        analysis_syntax::assert_matches(&analyzed);
        assert_eq!(
            analyzed.analysis().selected_model(),
            if deduplicate { "deduplicated" } else { "flat" }
        );
        let positions = analyzed
            .analysis()
            .positions()
            .iter()
            .map(|position| (position.identity().clone(), position.has_fallback()))
            .collect::<Vec<_>>();
        if let Some(reference) = &reference {
            assert_eq!(positions.len(), reference.len());
            for (actual, expected) in positions.iter().zip(reference) {
                assert_eq!(actual, expected);
            }
        }
        reference = Some(positions);
        assert!(!analyzed.analysis().positions().iter().any(|position| {
            position
                .identity()
                .symbol()
                .starts_with("analysis_inheritance.Child.")
        }));
        assert!(
            position(
                analyzed.analysis(),
                "analysis_inheritance.Base.method_0",
                PositionKind::Parameter { ordinal: 1 }
            )
            .has_fallback()
        );
        assert!(
            !position(
                analyzed.analysis(),
                "analysis_inheritance.Override.method_0",
                PositionKind::Parameter { ordinal: 1 }
            )
            .has_fallback()
        );
    }
}

#[test]
fn flat_ownership_opt_in_precedes_registration_and_preserves_legacy_generation() {
    use pyo3::types::PyAnyMethods;

    let config = Config {
        deduplicate_inherited_members: false,
        generate_dependencies: false,
        traverse_submodules: false,
        ..Config::default()
    };
    let source = indoc::indoc! {r#"
        _owner_reads = []
        class _Meta(type):
            def __getattribute__(cls, name):
                if name == "__mro__":
                    _owner_reads.append(name)
                return super().__getattribute__(name)
        class Base(metaclass=_Meta):
            def f(self, value): return value
        class Child(Base): pass
    "#};
    let owner_reads = || {
        pyo3::Python::attach(|py| {
            py.import("analysis_flat_option")
                .unwrap()
                .getattr("_owner_reads")
                .unwrap()
                .len()
                .unwrap()
        })
    };
    let plain = Codegen::new(config.clone())
        .module_from_str(source, "analysis_flat_option")
        .unwrap();
    let original_reads = owner_reads();
    assert!(
        plain
            .clone()
            .with_analysis()
            .unwrap_err()
            .to_string()
            .contains("must precede source registration")
    );
    let failure = plain
        .clone()
        .generate_artifact_with_analysis_detailed()
        .unwrap_err();
    assert!(
        failure
            .to_string()
            .contains("requires Codegen::with_analysis")
    );
    assert_eq!(
        failure.report().operation_id.as_deref(),
        Some("unavailable")
    );
    assert_eq!(
        owner_reads(),
        original_reads,
        "rejected opt-ins must not reacquire ownership"
    );
    let prepared = Codegen::new(config)
        .with_analysis()
        .unwrap()
        .module_from_str(source, "analysis_flat_option")
        .unwrap();
    let prepared_reads = owner_reads();
    assert!(
        prepared_reads > original_reads,
        "explicit ownership is acquired during registration"
    );
    let baseline = plain.generate_artifact_with_report().unwrap();
    let prepared_legacy = prepared.clone().generate_artifact_with_report().unwrap();
    assert_eq!(baseline.artifact.bytes(), prepared_legacy.artifact.bytes());
    assert_eq!(
        serde_json::to_vec(&baseline.report).unwrap(),
        serde_json::to_vec(&prepared_legacy.report).unwrap()
    );
    let analyzed = prepared.generate_artifact_with_analysis().unwrap();
    assert_eq!(
        owner_reads(),
        prepared_reads,
        "terminal generation must not reacquire ownership"
    );
    assert_eq!(
        baseline.artifact.bytes(),
        analyzed.generated().artifact.bytes()
    );
    analysis_syntax::assert_matches(&analyzed);
    let inherited = position(
        analyzed.analysis(),
        "analysis_flat_option.Base.f",
        PositionKind::Parameter { ordinal: 1 },
    );
    assert_eq!(inherited.mappings().len(), 2);
    assert!(
        inherited
            .mappings()
            .iter()
            .all(|mapping| mapping.declaring_member() == Some("analysis_flat_option.Base.f"))
    );
}

#[test]
fn live_async_inference_and_class_declarations_preserve_observed_status() {
    let source = indoc::indoc! {r#"
        import typing as _typing
        inferred = 1
        T = _typing.TypeVar("T")
        class Protocol(_typing.Protocol):
            def method(self) -> int: ...
        async def fetch(value: int) -> str: return str(value)
        def broken(value: "tuple[Any, dict[int]]") -> "tuple[Any, dict[int]]": return value
        class Fields:
            value: "int"
            @property
            def value(self): return 1
            @value.setter
            def value(self, value): pass
    "#};
    let analyzed = Codegen::new(Config {
        traverse_submodules: false,
        generate_dependencies: false,
        ..Config::default()
    })
    .module_from_str(source, "analysis_live")
    .unwrap()
    .generate_artifact_with_analysis()
    .unwrap();
    analysis_syntax::assert_matches(&analyzed);
    let get = |symbol, kind| position(analyzed.analysis(), symbol, kind);
    let fetched = &get("analysis_live.fetch", PositionKind::Return).mappings()[0];
    assert_eq!(fetched.annotation().status(), AnnotationStatus::Uninspected);
    assert_eq!(
        fetched.components()[0].owned_reasons(),
        &[Reason::AsyncHandle]
    );
    let inferred = &get("analysis_live.inferred", PositionKind::Getter).mappings()[0];
    assert_eq!(
        inferred.effective_annotation().status(),
        AnnotationStatus::Inferred
    );
    assert_eq!(inferred.owned_type(), ":: core :: primitive :: i64");
    let getter = &get("analysis_live.Fields.value", PositionKind::Getter).mappings()[0];
    assert_eq!(getter.annotation().status(), AnnotationStatus::Absent);
    assert_eq!(getter.origin(), TypeOrigin::ClassDeclaration);
    assert_eq!(getter.effective_annotation().spelling(), Some("int"));
    assert_eq!(getter.owned_type(), ":: core :: primitive :: i64");
    assert_eq!(
        get("analysis_live.Protocol", PositionKind::TypeAlias).mappings()[0].components()[0]
            .owned_reasons(),
        &[Reason::NonRuntimeProtocol]
    );
    assert_eq!(
        get("analysis_live.broken", PositionKind::Return).mappings()[0].components()[0]
            .owned_reasons(),
        &[Reason::InvalidAnnotation]
    );
}

#[test]
fn unreadable_untrusted_opaque_and_renamed_inputs_keep_their_provenance() {
    let source = format!(
        "{}\n{}",
        include_str!("fixtures/compatibility/eager.py"),
        indoc::indoc! {r#"
        import inspect as _inspect
        def untrusted(value): return value
        untrusted.__signature__ = _inspect.Signature([
            _inspect.Parameter("value", _inspect.Parameter.POSITIONAL_OR_KEYWORD, annotation="int"),
        ], return_annotation="int")
        def renamed(self: int, _: str, __unknown_self__: int = 1): pass
    "#}
    );
    let generate = || {
        Codegen::new(Config {
            traverse_submodules: false,
            ..Config::default()
        })
        .module_from_str(&source, "analysis_observations")
        .unwrap()
        .generate_artifact_with_analysis()
        .unwrap()
    };
    let analyzed = generate();
    analysis_syntax::assert_matches(&analyzed);
    let missing = position(
        analyzed.analysis(),
        "analysis_observations.signatureless",
        PositionKind::Return,
    );
    assert_eq!(
        missing.mappings()[0].components()[0].owned_reasons(),
        &[Reason::UnreadableAnnotation]
    );
    for ordinal in 0..2 {
        let synthetic = position(
            analyzed.analysis(),
            "analysis_observations.signatureless",
            PositionKind::SyntheticParameter { ordinal },
        );
        assert_eq!(
            synthetic.mappings()[0].annotation().status(),
            AnnotationStatus::Uninspected
        );
    }
    let untrusted = position(
        analyzed.analysis(),
        "analysis_observations.untrusted",
        PositionKind::Return,
    );
    assert_eq!(
        untrusted.mappings()[0].components()[0].owned_reasons(),
        &[Reason::UntrustedAnnotation]
    );
    let underscore = position(
        analyzed.analysis(),
        "analysis_observations.renamed",
        PositionKind::Parameter { ordinal: 1 },
    );
    assert_eq!(underscore.mappings()[0].python_parameter(), Some("_"));
    assert_eq!(
        underscore.mappings()[0].locations()[0].parameter(),
        Some("p__arg1")
    );
    let opaque = position(
        analyzed.analysis(),
        "analysis_observations.opaque",
        PositionKind::Return,
    );
    assert!(
        !opaque.mappings()[0]
            .annotation()
            .spelling()
            .is_some_and(|text| text.contains("0x"))
    );
    assert_eq!(analyzed.analysis(), generate().analysis());
}
