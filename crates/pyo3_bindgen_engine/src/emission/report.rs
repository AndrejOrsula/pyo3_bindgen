//! Report assembly and analysis of emitted overload locations.

use super::{
    EmissionPolicy, OverloadAnalysisGroup, OverloadAnalysisLocation, OverloadAnalysisParameter,
    OverloadAnalysisSignature,
};
use crate::Result;
use crate::normalized::NormalizedPlan;
use crate::report::{
    DiagnosticCode, DiscoveryOutcome, DiscoverySubject, DomainDiagnostic, GenerationDiagnostic,
    GenerationReport, ModuleReport, OutputMetadata,
};
use crate::syntax::GenerationStats;
use crate::syntax::common::function_definition::{EmittedSignature, ModuleSignatures};
use std::collections::BTreeMap;

#[cfg(test)]
use super::tests;

/// One emitted overload signature and the Rust module that contains it.
pub(super) type EmittedOverload<'a> = (&'a ModuleSignatures, &'a EmittedSignature);

/// Emitted overload signatures by source path and ordinal, each in module traversal order.
pub(super) struct OverloadSignatures<'a>(
    BTreeMap<String, BTreeMap<usize, Vec<EmittedOverload<'a>>>>,
);

impl<'a> OverloadSignatures<'a> {
    pub(super) fn new(modules: &'a [ModuleSignatures]) -> Self {
        let mut index = BTreeMap::<String, BTreeMap<_, Vec<_>>>::new();
        for module in modules {
            for emitted in &module.signatures {
                #[cfg(test)]
                tests::count_overload_probe();
                if let Some(ordinal) = emitted.signature.signature_ordinal {
                    index
                        .entry(emitted.signature.member.to_py())
                        .or_default()
                        .entry(ordinal)
                        .or_default()
                        .push((module, emitted));
                }
            }
        }
        Self(index)
    }

    pub(super) fn get(&self, path: &str, ordinal: usize) -> &[EmittedOverload<'a>] {
        #[cfg(test)]
        tests::count_overload_probe();
        self.0
            .get(path)
            .and_then(|ordinals| ordinals.get(&ordinal))
            .map_or(&[], Vec::as_slice)
    }
}

pub(super) fn overload_analysis_decisions(
    modules: &[ModuleSignatures],
    facts: &crate::annotation::AnnotationFacts,
) -> Vec<OverloadAnalysisGroup> {
    use crate::analysis::RustScope;

    let emitted_overloads = OverloadSignatures::new(modules);
    let mut groups = Vec::new();
    for group in facts.overload_emission_groups() {
        let symbol_kind = match &group.kind {
            crate::schema::FunctionKindIr::Function => crate::analysis::SymbolKind::Function,
            crate::schema::FunctionKindIr::Closure => crate::analysis::SymbolKind::Closure,
            crate::schema::FunctionKindIr::Method { .. } => crate::analysis::SymbolKind::Method,
        };
        let mut signatures = Vec::new();
        for overload in &group.signatures {
            let mut locations = Vec::new();
            for &(module, emitted) in emitted_overloads.get(&group.path, overload.ordinal) {
                for location in &emitted.locations {
                    let scope = match location {
                        crate::syntax::common::function_definition::MemberLocation::Module => {
                            RustScope::Module
                        }
                        crate::syntax::common::function_definition::MemberLocation::Inherent {
                            class,
                            delegate,
                        } => RustScope::Inherent {
                            class: class.to_string(),
                            delegate: delegate.as_ref().map(ToString::to_string),
                        },
                        crate::syntax::common::function_definition::MemberLocation::Trait(
                            name,
                        ) => RustScope::Trait {
                            name: name.to_string(),
                        },
                        crate::syntax::common::function_definition::MemberLocation::TraitImplementation {
                            class,
                            trait_ident,
                        } => RustScope::TraitImplementation {
                            class: class.to_string(),
                            trait_name: trait_ident.to_string(),
                        },
                    };
                    locations.push(OverloadAnalysisLocation {
                        bound_symbol: emitted.bound_member.to_py(),
                        rust_module: module.module.to_py(),
                        scope,
                        member: emitted.signature.ident.to_string(),
                    });
                }
            }
            locations.sort();
            locations.dedup();
            if locations.is_empty() {
                continue;
            }
            let parameters = overload
                .observations
                .parameters
                .iter()
                .map(|parameter| OverloadAnalysisParameter {
                    name: parameter.python_name.clone(),
                    kind: match parameter.kind {
                        crate::syntax::function::ParameterKind::PositionalOnly => "positional_only",
                        crate::syntax::function::ParameterKind::PositionalOrKeyword => {
                            "positional_or_keyword"
                        }
                        crate::syntax::function::ParameterKind::VarPositional => "var_positional",
                        crate::syntax::function::ParameterKind::KeywordOnly => "keyword_only",
                        crate::syntax::function::ParameterKind::VarKeyword => "var_keyword",
                    },
                    annotation: crate::annotation::AnnotationFacts::declared_spelling(
                        &parameter.annotation,
                    )
                    .map(str::to_owned),
                    has_default: parameter.has_default,
                })
                .collect();
            signatures.push(OverloadAnalysisSignature {
                ordinal: overload.ordinal,
                parameters,
                return_annotation: crate::annotation::AnnotationFacts::declared_spelling(
                    &overload.observations.return_annotation,
                )
                .map(str::to_owned),
                rust_locations: locations,
            });
        }
        if signatures.is_empty() {
            continue;
        }
        groups.push(OverloadAnalysisGroup {
            symbol: group.path.clone(),
            symbol_kind,
            signatures,
        });
    }
    groups.sort_by(|left, right| {
        (&left.symbol, &left.symbol_kind).cmp(&(&right.symbol, &right.symbol_kind))
    });
    groups
}

pub(crate) fn discovery_counts(
    diagnostics: &[GenerationDiagnostic],
    subject: DiscoverySubject,
) -> [usize; 5] {
    let mut counts = [0; 5];
    for diagnostic in diagnostics {
        let DiagnosticCode::Discovery {
            subject: diagnostic_subject,
            outcome,
        } = diagnostic.typed_code()
        else {
            continue;
        };
        if diagnostic_subject != subject {
            continue;
        }
        match outcome {
            DiscoveryOutcome::Attempted => counts[0] += 1,
            DiscoveryOutcome::Emitted => counts[1] += 1,
            DiscoveryOutcome::Skipped => counts[2] += 1,
            DiscoveryOutcome::Failed => {
                counts[2] += 1;
                counts[3] += 1;
            }
            DiscoveryOutcome::Truncated => {
                counts[2] += 1;
                counts[4] += 1;
            }
            DiscoveryOutcome::Summary => {}
        }
    }
    counts
}

pub(crate) fn discovery_summary_message(counts: [usize; 5]) -> String {
    format!(
        "attempted={};emitted={};skipped={};failed={};truncated={}",
        counts[0], counts[1], counts[2], counts[3], counts[4]
    )
}

pub(super) fn report_for_tokens(
    plan: &NormalizedPlan<'_>,
    policy: &EmissionPolicy,
    tokens: &proc_macro2::TokenStream,
    mut generation_diagnostics: Vec<DomainDiagnostic>,
    generation_stats: &GenerationStats,
) -> Result<GenerationReport> {
    let graph = plan.graph();
    let cfg = plan.config();
    let mut modules = Vec::<ModuleReport>::new();
    let mut diagnostics = Vec::<DomainDiagnostic>::new();
    for module in graph.modules() {
        module.collect_report_entries(
            cfg,
            generation_stats,
            true,
            &mut modules,
            &mut diagnostics,
        )?;
    }
    if let Some(sha256) = graph.source().transport_sha256() {
        for module in &mut modules {
            if module.input_kind == "external_ir" {
                module.source_hash = Some(sha256.to_owned());
            }
        }
    }
    diagnostics.append(&mut generation_diagnostics);
    diagnostics.extend(graph.diagnostics().iter().cloned());
    let diagnostics = diagnostics.into_iter().map(GenerationDiagnostic::from);
    // Recursive submodule parsing stores facts on each owning module, while dependency facts
    // are generation-global. Normalize only these additive facts by full origin so report order
    // is independent of tree depth; preserve every pre-existing diagnostic's relative order.
    let (mut discovery_facts, mut ordinary_diagnostics): (Vec<_>, Vec<_>) =
        diagnostics.into_iter().partition(|diagnostic| {
            matches!(diagnostic.typed_code(), DiagnosticCode::Discovery { .. })
        });
    discovery_facts.sort_by(|left, right| {
        left.path
            .cmp(&right.path)
            .then_with(|| {
                let order = |diagnostic: &GenerationDiagnostic| {
                    u8::from(!matches!(
                        diagnostic.typed_code(),
                        DiagnosticCode::Discovery {
                            outcome: DiscoveryOutcome::Attempted,
                            ..
                        }
                    ))
                };
                order(left).cmp(&order(right))
            })
            .then_with(|| left.code.cmp(&right.code))
    });
    ordinary_diagnostics.append(&mut discovery_facts);
    let mut diagnostics = ordinary_diagnostics;
    let submodule_counts = discovery_counts(&diagnostics, DiscoverySubject::Submodule);
    let dependency_counts = discovery_counts(&diagnostics, DiscoverySubject::Dependency);
    if submodule_counts[0] > 0 {
        diagnostics.push(GenerationDiagnostic::info(
            DiagnosticCode::discovery(DiscoverySubject::Submodule, DiscoveryOutcome::Summary),
            "generation",
            discovery_summary_message(submodule_counts),
        ));
    }
    if dependency_counts[0] > 0 {
        diagnostics.push(GenerationDiagnostic::info(
            DiagnosticCode::discovery(DiscoverySubject::Dependency, DiscoveryOutcome::Summary),
            "generation",
            discovery_summary_message(dependency_counts),
        ));
    }

    // Streamed, not materialized: the hash and byte count are identical to those of
    // `tokens.to_string()`, without allocating that (multi-megabyte) rendering.
    let outputs = if policy.token_stream_metadata() {
        let public_tokens = super::strip_safety_comment_markers(tokens.clone());
        vec![OutputMetadata::from_display(
            "token_stream",
            None,
            &public_tokens,
        )]
    } else {
        Vec::new()
    };
    let mut report =
        GenerationReport::new_with_python(modules, diagnostics, outputs, policy.python_metadata());
    report.operation_id = Some(policy.operation_id().to_owned());
    report.complete = graph.completeness().is_complete();
    Ok(report)
}
