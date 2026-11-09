//! Canonical token generation from an immutable normalized plan.

use super::{EmissionDecisions, EmissionPolicy, EmittedBindings, PlanEmission};
use crate::Result;
use crate::generated_bindings::GeneratedBindings;
use crate::normalized::{Normalized, NormalizedPlan};
use crate::planning::ImportPrefixes;
use crate::resource::{BudgetTracker, ResourceKind, ResourcePhase};
use crate::syntax::{GenerationState, GenerationStats};

#[cfg(test)]
thread_local! {
    /// Selected fixpoint emission rounds on this thread.
    pub(crate) static SELECTED_ROUNDS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Plan and emit the single immutable normalized graph.
pub(crate) fn emit(
    normalized: &Normalized,
    live_import_prefixes: Option<ImportPrefixes>,
    policy: &EmissionPolicy,
    budget: &BudgetTracker,
) -> Result<EmittedBindings> {
    let selection_span = tracing::debug_span!(
        "pyo3_bindgen.generate.selection",
        operation_id = policy.operation_id(),
    );
    let _selection = selection_span.enter();
    let emitted = NormalizedPlan::build(
        normalized.graph(),
        normalized.config(),
        live_import_prefixes,
    )
    .and_then(|plan| {
        if let Some(request) = policy.selection() {
            return crate::selection::emission::emit_candidate(&plan, request, policy, budget)
                .map(|(emitted, selection)| (emitted, Some(selection)));
        }
        emit_plan(&plan, policy).map(|emitted| (emitted, None))
    })
    .and_then(|emission| {
        let (emission, selection) = emission;
        let PlanEmission {
            generated,
            decisions,
        } = emission;
        let artifact = crate::RustArtifact::from_tokens(generated.tokens.clone())?;
        budget.check_whole_resource(
            ResourceKind::OutputBytes,
            ResourcePhase::Emission,
            artifact.len() as u128,
        )?;
        Ok(EmittedBindings {
            generated,
            artifact,
            selected_model: normalized.model(),
            canonical_renders: 1,
            module_tree_clones: 0,
            validation_lowering_passes: 0,
            normalization_passes: 0,
            decisions,
            analysis: None,
            precision: None,
            analysis_output: None,
            selection,
            semantic: None,
            semantic_bytes: None,
        })
    });
    #[cfg(test)]
    super::candidate_observation::record(normalized.model(), &emitted);
    let emitted = emitted?;
    tracing::debug!(
        operation_id = policy.operation_id(),
        selected_candidate = emitted.selected_model,
        candidate_bytes = emitted.artifact.len(),
        "generation candidate selected"
    );
    Ok(emitted)
}

/// Emit deterministic tokens and a report from a fully validated immutable plan.
pub(crate) fn emit_plan(
    plan: &NormalizedPlan<'_>,
    policy: &EmissionPolicy,
) -> Result<PlanEmission> {
    emit_plan_with_selection(plan, policy, None)
}

pub(crate) fn emit_selected_plan(
    plan: &NormalizedPlan<'_>,
    policy: &EmissionPolicy,
    selected: &super::selected::SelectedEmission,
) -> Result<PlanEmission> {
    #[cfg(test)]
    SELECTED_ROUNDS.with(|rounds| rounds.set(rounds.get() + 1));
    emit_plan_with_selection(plan, policy, Some(selected))
}

fn emit_plan_with_selection(
    plan: &NormalizedPlan<'_>,
    policy: &EmissionPolicy,
    selected: Option<&super::selected::SelectedEmission>,
) -> Result<PlanEmission> {
    let graph = plan.graph();
    let cfg = plan.config();
    graph.source().trace(policy.operation_id());
    let source_kind = graph.source().kind().as_str();
    let candidate_span = tracing::debug_span!(
        "pyo3_bindgen.generate.candidate",
        operation_id = policy.operation_id(),
        source = source_kind,
        import_mode = plan.import_mode_name(),
        acquired_callable_count = graph.annotations().callable_count(),
    );
    let _candidate = candidate_span.enter();

    let mut generation_diagnostics = Vec::new();
    let mut generation_stats = GenerationStats::with_input_hashes(graph.input_hashes().clone());
    let module_tokens: proc_macro2::TokenStream = {
        let mut generation_state = GenerationState::new(
            &mut generation_diagnostics,
            &mut generation_stats,
            plan.inherited_members(),
        )
        .with_selection(selected)
        .with_annotation_policy(
            policy.generation_options().explicit_none(),
            cfg!(feature = "numpy") && policy.generation_options().typed_numpy(),
            policy.generation_options().literal_unions(),
            graph.annotations(),
        )
        .with_async_adapters(policy.generation_options().async_adapters())
        .with_enum_values(
            policy.enum_values(),
            policy.enum_value_observations(),
            policy.generation_options(),
        )
        .with_overload_groups(policy.overload_groups())
        .with_builder_names(policy.generation_options().call_builders().then(|| {
            crate::syntax::class::BuilderNames::build(
                cfg,
                plan.all_classes(),
                plan.import_mode(),
                Some(graph.annotations()),
            )
        }));
        graph
            .modules()
            .iter()
            .map(|module| {
                module.generate(
                    cfg,
                    graph.modules(),
                    plan.all_types(),
                    plan.all_classes(),
                    plan.non_newtype_paths(),
                    plan.emit_collection_wrapper(),
                    plan.import_mode(),
                    &mut generation_state,
                )
            })
            .collect::<Result<_>>()?
    };

    // Deduplicated object-model support is generation-global and remains in exactly the same
    // position as before: before the top-level module tokens.
    let tokens = if plan.emit_root_support() {
        let mut tokens =
            crate::syntax::class::generate_root_trait(policy.generation_options().nested_classes());
        if plan.emit_collection_wrapper() {
            tokens.extend(crate::syntax::class::generate_collection_wrapper());
        }
        tokens.extend(module_tokens);
        tokens
    } else {
        module_tokens
    };

    let report = super::report::report_for_tokens(
        plan,
        policy,
        &tokens,
        generation_diagnostics,
        &generation_stats,
    )?;
    let overload_decisions = policy.generation_options().overloads().then(|| {
        super::report::overload_analysis_decisions(
            &generation_stats.signatures,
            graph.annotations(),
        )
    });
    let enum_mappings = (policy.generation_options().flag_enum_values()
        || policy.generation_options().open_enum_values())
    .then(|| generation_stats.enum_mappings.clone());
    Ok(PlanEmission {
        generated: GeneratedBindings { tokens, report },
        decisions: EmissionDecisions {
            annotations: graph.shared_annotations(),
            modules: generation_stats.signatures,
            overloads: overload_decisions,
            async_tasks: policy
                .generation_options()
                .async_adapters()
                .then_some(generation_stats.async_tasks),
            enum_mappings,
        },
    })
}
