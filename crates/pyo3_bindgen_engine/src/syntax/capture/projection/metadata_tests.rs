use super::super::{Projection, project, project_metered, project_with_diagnostics};
use super::*;
use crate::annotation::{AsyncCallableFact, AsyncRole, ParseFacts};
#[cfg(test)]
use crate::async_metadata;
use crate::resource::{BudgetTracker, ResourceKind, ResourcePhase};
use crate::schema::ModuleIr;
use crate::syntax::IrSchemaAnnotations;
use crate::{GenerationBudget, PyBindgenError};
use std::slice;

// Construct source-neutral acquired models at the Python-free projection boundary.
// This permits exact budget and annotation-state cases without depending on Python's
// version, installed NumPy, or incidental live-discovery observations.
fn acquired_module(ir: serde_json::Value, facts: &mut AnnotationFacts) -> Module {
    let ir: ModuleIr = serde_json::from_value(ir).expect("valid acquired-model fixture");
    Module::from_ir_in_schema(
        &Config::default(),
        &ir,
        &IrSchemaAnnotations::new(slice::from_ref(&ir)),
        facts,
    )
    .expect("construct acquired module and annotation observations")
}

fn callable_module(path: &str, facts: &mut AnnotationFacts) -> Module {
    acquired_module(
        serde_json::json!({
            "name": "pkg", "is_package": false,
            "functions": [{"name": path, "kind": "Function", "return_type": "int"}]
        }),
        facts,
    )
}

fn async_fact(path: &str, observation: AnnotationObservation) -> AsyncCallableFact {
    AsyncCallableFact {
        source_path: path.to_owned(),
        source_module: "pkg".to_owned(),
        role: AsyncRole::Callable,
        awaited_type: Type::PyInt,
        observation,
        source_spelling: None,
    }
}

fn bounded_projection(
    modules: &[Module],
    facts: &AnnotationFacts,
    diagnostics: &[DomainDiagnostic],
    max_model_nodes: usize,
) -> Result<Projection> {
    project_metered(
        modules,
        facts,
        &Config::default(),
        diagnostics,
        &BudgetTracker::new(GenerationBudget {
            max_model_nodes,
            ..GenerationBudget::default()
        }),
        false,
        false,
        &BTreeMap::new(),
        &BTreeMap::new(),
        false,
        false,
        false,
    )
}

fn assert_model_limit(error: PyBindgenError, limit: u128, observed: u128) {
    let PyBindgenError::ResourceLimitExceeded(error) = error else {
        panic!("expected model-node limit, got {error}");
    };
    assert_eq!(error.kind, ResourceKind::ModelNodes);
    assert_eq!(error.phase, ResourcePhase::Normalization);
    assert_eq!((error.limit, error.observed), (limit, observed));
}

#[test]
fn acquisition_observations_charge_unique_keys_and_count_repetitions() {
    type Row = (&'static [&'static str], bool);

    let mut facts = AnnotationFacts::default();
    let modules = ["pkg", "other"].map(|name| {
        acquired_module(
            serde_json::json!({"name": name, "is_package": false}),
            &mut facts,
        )
    });
    // Two module nodes leave room for one distinct acquisition observation.
    // Input diagnostics are independently bounded, including repetitions.
    let rows: [Row; 2] = [
        (&["pkg.A", "pkg.A", "pkg.A"], true),
        (&["pkg.A", "pkg.B"], false),
    ];
    for (paths, fits) in rows {
        let diagnostics = paths
            .iter()
            .map(|path| DomainDiagnostic::info("class_subclass_skipped", *path, "private text"))
            .collect::<Vec<_>>();
        let projected = bounded_projection(&modules, &facts, &diagnostics, 3);
        if !fits {
            assert_model_limit(projected.unwrap_err(), 3, 4);
            continue;
        }
        let projected = projected.expect("repeated observations share one budgeted record");
        assert_eq!(projected.schema.modules.len(), 2);
        assert_eq!(projected.schema.modules[0].name, "pkg");
        assert_eq!(projected.schema.modules[1].name, "other");
        assert_eq!(projected.losses, []);
        assert!(projected.discovery.complete);
        assert_eq!(projected.discovery.observations.len(), 1);
        let observation = &projected.discovery.observations[0];
        assert_eq!(observation.code, "class_subclass_skipped");
        assert_eq!(observation.path.as_deref(), Some("pkg.A"));
        assert_eq!(observation.occurrences, 3);
    }
}

#[test]
fn only_warning_diagnostics_add_representation_losses() {
    let mut facts = AnnotationFacts::default();
    let module = callable_module("pkg.fetch", &mut facts);
    for severity in [DomainSeverity::Info, DomainSeverity::Warning] {
        for path in [None, Some("pkg.fetch")] {
            let diagnostic = DomainDiagnostic {
                severity,
                code: "class_subclass_skipped".into(),
                path: path.map(str::to_owned),
                message: "private text".into(),
            };
            let projected = project_with_diagnostics(
                slice::from_ref(&module),
                &facts,
                &Config::default(),
                &[diagnostic],
            )
            .expect("project both diagnostic severities");
            assert_eq!(
                projected.schema.modules[0].functions[0].return_type,
                "builtins.int"
            );
            assert!(projected.discovery.complete);
            assert_eq!(projected.discovery.observations.len(), 1);
            assert_eq!(projected.discovery.observations[0].path.as_deref(), path);
            let expected = if severity == DomainSeverity::Warning {
                vec![super::super::Loss {
                    symbol: path.unwrap_or("<dependency>").to_owned(),
                    position: Position::Diagnostic("class_subclass_skipped".into()),
                    reason: LossReason::AcquisitionDiagnostic,
                }]
            } else {
                Vec::new()
            };
            assert_eq!(projected.losses, expected, "{severity:?}, {path:?}");
        }
    }
}

#[test]
fn async_typed_numpy_spelling_requires_opt_in_and_a_parsed_declaration() {
    type Row = (bool, AnnotationOutcome, Option<&'static str>);
    let rows: [Row; 5] = [
        (
            true,
            AnnotationOutcome::Parsed,
            Some("numpy.ndarray[numpy.float64]"),
        ),
        (true, AnnotationOutcome::Unmapped, None),
        (true, AnnotationOutcome::ParseFailed, None),
        (true, AnnotationOutcome::UntrustedSource, None),
        (false, AnnotationOutcome::Parsed, Some("builtins.int")),
    ];
    for (enabled, outcome, expected) in rows {
        let mut facts = AnnotationFacts::default();
        let module = callable_module("pkg.fetch", &mut facts);
        facts.set_async_normalization(true);
        facts.set_typed_numpy_normalization(enabled);
        let mut fact = async_fact(
            "pkg.fetch",
            AnnotationObservation::Declared {
                form: AnnotationForm::Text,
                spelling: Some("numpy.ndarray[numpy.float64]".into()),
                typed_numpy_spelling: enabled.then(|| "numpy.ndarray[numpy.float64]".into()),
                literal_union_spelling: None,
                literal_union_fallback: None,
                outcome,
                parse_facts: ParseFacts::default(),
            },
        );
        if outcome != AnnotationOutcome::Parsed {
            fact.awaited_type = Type::Unknown;
        }
        facts.record_async_callable(fact);
        let projected = project(&[module], &facts, &Config::default()).unwrap();
        assert_eq!(projected.schema.modules[0].functions[0].name, "pkg.fetch");
        assert_eq!(
            projected.schema.modules[0].functions[0].return_type,
            "builtins.int"
        );
        if let Some(expected) = expected {
            let records = projected
                .async_callables
                .expect("representable async record");
            assert_eq!(records.len(), 1);
            assert_eq!(records[0].path, "pkg.fetch");
            assert_eq!(records[0].awaited_return.as_deref(), Some(expected));
            assert_eq!(projected.losses, []);
        } else {
            assert_eq!(projected.async_callables, None);
            assert_eq!(
                projected.losses,
                vec![super::super::Loss {
                    symbol: "pkg.fetch".into(),
                    position: Position::Return,
                    reason: LossReason::AnnotationUnavailable,
                }]
            );
        }
    }
}

#[test]
fn async_metadata_budget_counts_shared_sites_once() {
    let mut facts = AnnotationFacts::default();
    let module = callable_module("pkg.fetch", &mut facts);
    facts.set_async_normalization(true);
    facts.record_async_callable(async_fact("pkg.fetch", AnnotationObservation::Absent));
    // Six acquired fact nodes plus four derived metadata nodes. The source and
    // emitted site coincide and must not be charged again during metadata projection.
    for limit in [9, 10] {
        let projected = bounded_projection(slice::from_ref(&module), &facts, &[], limit);
        if limit == 9 {
            assert_model_limit(projected.unwrap_err(), 9, 10);
        } else {
            let projected = projected.expect("exact async metadata budget must fit");
            assert_eq!(projected.schema.modules[0].functions[0].name, "pkg.fetch");
            let records = projected.async_callables.expect("retained async metadata");
            assert_eq!(records.len(), 1);
            assert_eq!(records[0].path, "pkg.fetch");
            assert_eq!(records[0].role, async_metadata::AsyncRole::Callable);
            assert_eq!(records[0].awaited_return, None);
            assert_eq!(projected.losses, []);
        }
    }
}

#[test]
fn async_paths_accept_the_byte_limit_and_report_only_longer_paths() {
    for length in [
        async_metadata::MAX_PATH_BYTES - 1,
        async_metadata::MAX_PATH_BYTES,
        async_metadata::MAX_PATH_BYTES + 1,
    ] {
        let path = format!("pkg.{}", "f".repeat(length - "pkg.".len()));
        let mut facts = AnnotationFacts::default();
        let module = callable_module(&path, &mut facts);
        facts.set_async_normalization(true);
        facts.record_async_callable(async_fact(&path, AnnotationObservation::Absent));
        let projected = project(&[module], &facts, &Config::default()).unwrap();
        assert_eq!(projected.schema.modules[0].functions[0].name, path);
        assert_eq!(
            projected.schema.modules[0].functions[0].return_type,
            "builtins.int"
        );
        if length <= async_metadata::MAX_PATH_BYTES {
            let records = projected
                .async_callables
                .expect("path within async metadata byte cap");
            assert_eq!(records.len(), 1);
            assert_eq!(records[0].path, path);
            assert_eq!(records[0].awaited_return, None);
            assert_eq!(projected.losses, []);
        } else {
            assert_eq!(projected.async_callables, None);
            assert_eq!(
                projected.losses,
                vec![super::super::Loss {
                    symbol: path,
                    position: Position::Return,
                    reason: LossReason::AnnotationNotRepresentable,
                }]
            );
        }
    }
}
