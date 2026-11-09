//! Private state and policy shared by canonical emission and its report consumers.

use crate::generated_bindings::GeneratedBindings;
use crate::report::PythonMetadata;
use crate::syntax::common::function_definition::ModuleSignatures;
use std::collections::BTreeMap;
use std::sync::Arc;

pub(crate) struct EmittedBindings {
    pub(crate) generated: GeneratedBindings,
    pub(crate) artifact: crate::RustArtifact,
    pub(crate) selected_model: &'static str,
    pub(crate) canonical_renders: usize,
    pub(crate) module_tree_clones: usize,
    pub(crate) validation_lowering_passes: usize,
    pub(crate) normalization_passes: usize,
    pub(crate) decisions: EmissionDecisions,
    pub(crate) analysis: Option<crate::analysis::GenerationAnalysis>,
    pub(crate) precision: Option<crate::analysis::PrecisionAssessment>,
    pub(crate) analysis_output: Option<crate::TextArtifact>,
    pub(crate) selection: Option<crate::selection::source::SourceSelection>,
    pub(crate) semantic: Option<crate::selection::manifest::SemanticManifest>,
    pub(crate) semantic_bytes: Option<Vec<u8>>,
}

/// Observations from exactly one successfully emitted candidate.
pub(crate) struct EmissionDecisions {
    pub(crate) annotations: Arc<crate::annotation::AnnotationFacts>,
    pub(crate) modules: Vec<ModuleSignatures>,
    /// Source-derived overload declarations with locations from this emitted candidate.
    pub(crate) overloads: Option<Vec<OverloadAnalysisGroup>>,
    /// Async adapter decisions: `None` means disabled, `Some([])` means enabled.
    pub(crate) async_tasks: Option<Vec<AsyncTaskAnalysisDecision>>,
    /// Enum family decisions from exactly this selected emission candidate.
    pub(crate) enum_mappings: Option<Vec<EnumMappingDecision>>,
}

#[derive(Clone)]
pub(crate) struct AsyncTaskAnalysisDecision {
    /// Canonical acquired callable identity, unaffected by binding aliases.
    pub(crate) source: String,
    pub(crate) symbol_kind: crate::analysis::SymbolKind,
    pub(crate) bound_symbol: String,
    pub(crate) declaring_member: Option<String>,
    pub(crate) rust_module: String,
    pub(crate) awaited_type: crate::typing::Type,
    pub(crate) annotation: crate::annotation::AnnotationObservation,
    /// Final result conversion selected by the ordinary per-position planner.
    pub(crate) lowered_type: crate::typing::into_rs::LoweredType,
    pub(crate) helper_locations: Vec<AsyncTaskAnalysisLocation>,
}

#[derive(Clone)]
pub(crate) struct AsyncTaskAnalysisLocation {
    pub(crate) bound_symbol: String,
    pub(crate) rust_module: String,
    /// Allocated `<source>_task` spelling at this emitted location.
    pub(crate) helper_member: String,
    pub(crate) location: crate::syntax::common::function_definition::MemberLocation,
    /// Parameter names and finalized types, independent from raw return locations.
    pub(crate) parameters: Vec<AsyncTaskAnalysisParameter>,
}

#[derive(Clone)]
pub(crate) struct AsyncTaskAnalysisParameter {
    /// Original signature ordinal; synthetic wildcard replacements have no slot.
    pub(crate) source_ordinal: Option<usize>,
    /// Finalized helper argument ordinal, including synthetic wildcard replacements.
    pub(crate) parameter_ordinal: usize,
    /// Allocated identifier actually used by this helper, after collision handling.
    pub(crate) helper_ident: String,
    pub(crate) lowered_type: crate::typing::into_rs::LoweredType,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct EnumMappingDecision {
    pub(crate) symbol: String,
    pub(crate) family: &'static str,
    pub(crate) outcome: &'static str,
    pub(crate) reason: &'static str,
    pub(crate) rust_locations: Vec<OverloadAnalysisLocation>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct OverloadAnalysisGroup {
    pub(crate) symbol: String,
    pub(crate) symbol_kind: crate::analysis::SymbolKind,
    pub(crate) signatures: Vec<OverloadAnalysisSignature>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct OverloadAnalysisSignature {
    pub(crate) ordinal: usize,
    pub(crate) parameters: Vec<OverloadAnalysisParameter>,
    pub(crate) return_annotation: Option<String>,
    pub(crate) rust_locations: Vec<OverloadAnalysisLocation>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct OverloadAnalysisParameter {
    pub(crate) name: String,
    pub(crate) kind: &'static str,
    pub(crate) annotation: Option<String>,
    pub(crate) has_default: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct OverloadAnalysisLocation {
    pub(crate) bound_symbol: String,
    pub(crate) rust_module: String,
    pub(crate) scope: crate::analysis::RustScope,
    pub(crate) member: String,
}

pub(crate) struct PlanEmission {
    pub(crate) generated: GeneratedBindings,
    pub(crate) decisions: EmissionDecisions,
}

impl EmittedBindings {
    pub(crate) const fn work(&self) -> crate::GenerationWork {
        crate::GenerationWork {
            validation_lowering_passes: self.validation_lowering_passes,
            normalization_passes: self.normalization_passes,
            module_tree_clones: self.module_tree_clones,
            canonical_renders: self.canonical_renders,
        }
    }
}

/// Immutable choices that affect canonical emission or report metadata.
///
/// The policy contains no source adapter state, Python objects, wire DTOs, token streams, or
/// filesystem paths.  `Config` is copied at the phase boundary so a candidate cannot observe
/// later `Codegen` mutation.
#[must_use = "emission policy configuration must be passed to emission"]
#[derive(Debug, Clone)]
pub(crate) struct EmissionPolicy {
    generation_options: crate::GenerationOptions,
    overload_groups: Option<Arc<crate::overload::OverloadEmissionMap>>,
    enum_values: Option<Arc<BTreeMap<String, crate::enum_metadata::EnumValueEntry>>>,
    enum_value_observations:
        Option<Arc<BTreeMap<String, crate::live_enum_values::LiveEnumValuesResult>>>,
    token_stream_metadata: bool,
    python_metadata: Option<PythonMetadata>,
    operation_id: Option<String>,
    analysis: bool,
    precision: Option<Arc<crate::analysis::PrecisionPolicy>>,
    analysis_max_bytes: Option<usize>,
    selection: Option<Arc<crate::selection::Request>>,
    semantic_producer: Option<Arc<crate::selection::ProducerAssessment>>,
}

pub(crate) enum TokenStreamMetadata {
    Included,
    Omitted,
}

impl EmissionPolicy {
    pub(crate) const fn new(token_stream_metadata: TokenStreamMetadata) -> Self {
        Self {
            generation_options: crate::GenerationOptions::new(),
            overload_groups: None,
            enum_values: None,
            enum_value_observations: None,
            token_stream_metadata: matches!(token_stream_metadata, TokenStreamMetadata::Included),
            python_metadata: None,
            operation_id: None,
            analysis: false,
            precision: None,
            analysis_max_bytes: None,
            selection: None,
            semantic_producer: None,
        }
    }

    #[must_use = "the token-stream metadata decision controls report output"]
    pub(crate) fn token_stream_metadata(&self) -> bool {
        self.token_stream_metadata
    }

    pub(crate) fn with_semantic_producer(
        mut self,
        producer: crate::selection::ProducerAssessment,
    ) -> Self {
        self.semantic_producer = Some(Arc::new(producer));
        self
    }

    #[must_use = "the semantic producer assessment controls semantic report projection"]
    pub(crate) fn semantic_producer(&self) -> Option<&crate::selection::ProducerAssessment> {
        self.semantic_producer.as_deref()
    }

    pub(crate) fn with_generation_options(mut self, options: crate::GenerationOptions) -> Self {
        self.generation_options = options;
        self
    }

    pub(crate) fn resolve_precision_for_options(
        mut self,
    ) -> Result<Self, crate::analysis::PrecisionConfigError> {
        if let Some(precision) = self.precision.as_deref() {
            self.precision = Some(Arc::new(
                precision
                    .clone()
                    .resolve_for_options(&self.generation_options)?,
            ));
        }
        Ok(self)
    }

    #[must_use = "generation options control emitted bindings"]
    pub(crate) fn generation_options(&self) -> &crate::GenerationOptions {
        &self.generation_options
    }

    pub(crate) fn with_overload_groups(
        mut self,
        groups: crate::overload::OverloadEmissionMap,
    ) -> Self {
        self.overload_groups = Some(Arc::new(groups));
        self
    }

    #[must_use = "overload groups carry source declarations needed for emission"]
    pub(crate) fn overload_groups(&self) -> Option<&crate::overload::OverloadEmissionMap> {
        self.overload_groups.as_deref()
    }

    pub(crate) fn with_enum_values(
        mut self,
        entries: BTreeMap<String, crate::enum_metadata::EnumValueEntry>,
        observations: BTreeMap<String, crate::live_enum_values::LiveEnumValuesResult>,
    ) -> Self {
        self.enum_values = Some(Arc::new(entries));
        self.enum_value_observations = Some(Arc::new(observations));
        self
    }

    #[must_use = "enum values carry source facts needed for emitted enum members"]
    pub(crate) fn enum_values(
        &self,
    ) -> Option<&BTreeMap<String, crate::enum_metadata::EnumValueEntry>> {
        self.enum_values.as_deref()
    }

    #[must_use = "enum observations carry live values needed for emitted enum members"]
    pub(crate) fn enum_value_observations(
        &self,
    ) -> Option<&BTreeMap<String, crate::live_enum_values::LiveEnumValuesResult>> {
        self.enum_value_observations.as_deref()
    }

    pub(crate) const fn with_analysis(mut self) -> Self {
        self.analysis = true;
        self
    }

    #[must_use = "the analysis decision controls whether emission collects analysis facts"]
    pub(crate) const fn analysis(&self) -> bool {
        self.analysis
    }

    pub(crate) fn with_precision(mut self, precision: crate::analysis::PrecisionPolicy) -> Self {
        self.analysis = true;
        self.precision = Some(Arc::new(precision));
        self
    }

    #[must_use = "precision policy controls analysis classification"]
    pub(crate) fn precision(&self) -> Option<&Arc<crate::analysis::PrecisionPolicy>> {
        self.precision.as_ref()
    }

    pub(crate) fn with_analysis_output(
        mut self,
        options: crate::analysis::AnalysisOutputOptions,
    ) -> Self {
        let (maximum, precision) = options.into_parts();
        self.analysis = true;
        self.analysis_max_bytes = Some(maximum);
        self.precision = precision.map(Arc::new);
        self
    }

    #[must_use = "the byte limit controls analysis artifact delivery"]
    pub(crate) const fn analysis_max_bytes(&self) -> Option<usize> {
        self.analysis_max_bytes
    }

    pub(crate) fn with_selection(mut self, selection: Arc<crate::selection::Request>) -> Self {
        self.selection = Some(selection);
        self
    }

    #[must_use = "the selection request controls which declarations are emitted"]
    pub(super) fn selection(&self) -> Option<&crate::selection::Request> {
        self.selection.as_deref()
    }

    pub(crate) fn with_python_metadata(mut self, metadata: Option<PythonMetadata>) -> Self {
        self.python_metadata = metadata;
        self
    }

    #[must_use = "Python metadata is included in the generated report"]
    pub(crate) fn python_metadata(&self) -> Option<PythonMetadata> {
        self.python_metadata.clone()
    }

    pub(crate) fn with_operation_id(mut self, operation_id: impl Into<String>) -> Self {
        self.operation_id = Some(operation_id.into());
        self
    }

    #[must_use = "the operation identity correlates emitted artifacts and diagnostics"]
    pub(crate) fn operation_id(&self) -> &str {
        self.operation_id
            .as_deref()
            .expect("operation identity is attached before emission")
    }
}
