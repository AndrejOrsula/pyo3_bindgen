//! Deterministic operation correlation identity.

use crate::{Config, Result, normalized::NormalizedGraph};
use std::hash::Hasher;

// Reuse the complete graph seed in analysis identities rather than treating the
// module 64-bit fingerprint as source identity.
#[derive(serde::Serialize)]
struct Seed<'a> {
    algorithm: &'static str,
    generator_version: &'static str,
    source_kind: &'static str,
    roots: Vec<String>,
    input_hashes: Vec<(String, String)>,
    transport_sha256: Option<&'a str>,
    transport_bytes: Option<usize>,
    transport_byte_limit: Option<usize>,
    provenance: &'a [String],
    config: Config,
}

#[derive(Debug, serde::Serialize)]
struct SelectionIdentity {
    roots: Vec<String>,
    referenced_types: &'static str,
}

#[derive(serde::Serialize)]
struct AnalysisSeed<'a, 'p> {
    algorithm: &'static str,
    generation: Seed<'a>,
    mode: &'static str,
    effective_features: Vec<&'static str>,
    observations: &'a crate::annotation::AnnotationFacts,
    #[serde(skip_serializing_if = "Option::is_none")]
    precision: Option<crate::analysis::PrecisionIdentity<'p>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    generation_options: Option<crate::codegen::GenerationIdentity>,
    #[serde(skip_serializing_if = "Option::is_none")]
    selection: Option<SelectionIdentity>,
}

impl<'a, 'p> AnalysisSeed<'a, 'p> {
    fn new(
        graph: &'a NormalizedGraph,
        config: &Config,
        precision: Option<&'p crate::analysis::PrecisionPolicy>,
        options: &crate::GenerationOptions,
        selection: Option<SelectionIdentity>,
    ) -> Self {
        Self {
            algorithm: "pyo3_bindgen.operation",
            generation: Seed::new(graph, config),
            mode: "observed",
            effective_features: crate::analysis::effective_features(),
            observations: graph.annotations(),
            precision: precision.map(crate::analysis::PrecisionPolicy::identity),
            generation_options: options.identity(),
            selection,
        }
    }
}

impl<'a> Seed<'a> {
    fn new(graph: &'a NormalizedGraph, config: &Config) -> Self {
        let mut config = config.clone();
        config.enum_raw_fallback_paths.sort();
        config.enum_raw_fallback_paths.dedup();
        config.blocklist_names.sort();
        config.blocklist_names.dedup();
        let source = graph.source();
        Self {
            algorithm: "pyo3_bindgen.operation",
            generator_version: env!("CARGO_PKG_VERSION"),
            source_kind: source.kind().as_str(),
            roots: graph.operation_roots(),
            input_hashes: graph.operation_input_hashes(),
            transport_sha256: source.transport_sha256(),
            transport_bytes: source.transport_bytes(),
            transport_byte_limit: source.transport_byte_limit(),
            provenance: source.provenance(),
            config,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) struct OperationId(String);

impl OperationId {
    pub(crate) fn for_graph(graph: &NormalizedGraph, config: &Config) -> Result<Self> {
        let seed = Seed::new(graph, config);
        let bytes = serde_json::to_vec(&seed).map_err(|error| {
            crate::PyBindgenError::CodegenError(format!(
                "failed to derive operation correlation identity: {error}"
            ))
        })?;
        Ok(Self(format!("op:{}", crate::stable_hash(bytes))))
    }

    pub(crate) fn for_graph_with_analysis(
        graph: &NormalizedGraph,
        config: &Config,
        precision: Option<&crate::analysis::PrecisionPolicy>,
        options: &crate::GenerationOptions,
        budget: &crate::resource::BudgetTracker,
    ) -> Result<Self> {
        let seed = AnalysisSeed::new(graph, config, precision, options, None);
        Ok(Self(format!("op:{}", hash_observations(&seed, budget)?)))
    }

    /// Derive the private selection-enabled operation identity.
    pub(crate) fn for_graph_with_selection(
        graph: &NormalizedGraph,
        config: &Config,
        precision: Option<&crate::analysis::PrecisionPolicy>,
        options: &crate::GenerationOptions,
        request: &crate::selection::Request,
        budget: &crate::resource::BudgetTracker,
    ) -> Result<Self> {
        let selection = selection_identity(request, budget)?;
        let seed = AnalysisSeed::new(graph, config, precision, options, Some(selection));
        Ok(Self(format!("op:{}", hash_observations(&seed, budget)?)))
    }

    pub(crate) fn as_str(&self) -> &str {
        &self.0
    }
}

fn selection_identity(
    request: &crate::selection::Request,
    budget: &crate::resource::BudgetTracker,
) -> Result<SelectionIdentity> {
    use crate::{planning::Path, resource::ResourcePhase};

    let root_count = request.roots.len();
    if root_count == 0 {
        return Err(crate::PyBindgenError::CodegenError(
            "selected source: Kernel(NoRoots)".to_owned(),
        ));
    }
    budget.check_whole_resource(
        crate::ResourceKind::ModelNodes,
        ResourcePhase::Normalization,
        root_count as u128,
    )?;
    budget.checkpoint_wall(ResourcePhase::Normalization)?;
    budget.checkpoint_peak_rss_delta(ResourcePhase::Normalization)?;

    // Keep the raw request bounded before allocating the borrowed canonical set. Sorting
    // borrowed spellings preserves exact Python identities and lets validation follow the same
    // deterministic order as source selection. Only unique roots are cloned for the seed.
    let mut roots = Vec::with_capacity(root_count);
    for (index, root) in request.roots.iter().enumerate() {
        if index != 0 && index % 128 == 0 {
            budget.checkpoint_wall(ResourcePhase::Normalization)?;
            budget.checkpoint_peak_rss_delta(ResourcePhase::Normalization)?;
        }
        roots.push(root.as_str());
    }
    roots.sort_unstable();
    roots.dedup();
    for (index, root) in roots.iter().enumerate() {
        if index != 0 && index % 128 == 0 {
            budget.checkpoint_wall(ResourcePhase::Normalization)?;
            budget.checkpoint_peak_rss_delta(ResourcePhase::Normalization)?;
        }
        if Path::from_live_module(root).is_err() {
            return Err(crate::PyBindgenError::CodegenError(format!(
                "selected source: InvalidRoot({root:?})"
            )));
        }
    }
    let roots = roots.into_iter().map(str::to_owned).collect();
    budget.checkpoint_wall(ResourcePhase::Normalization)?;
    budget.checkpoint_peak_rss_delta(ResourcePhase::Normalization)?;

    Ok(SelectionIdentity {
        roots,
        referenced_types: match request.referenced_types {
            crate::selection::ReferencedTypes::Include => "include",
            crate::selection::ReferencedTypes::Dynamic => "dynamic",
        },
    })
}

/// Stream the canonical seed without materializing annotation strings a second time.
fn hash_observations(
    value: &impl serde::Serialize,
    budget: &crate::resource::BudgetTracker,
) -> Result<String> {
    use crate::resource::ResourcePhase;
    struct Sink<'a> {
        hasher: crate::report::StableFnv1a64,
        budget: &'a crate::resource::BudgetTracker,
        since_checkpoint: usize,
        failure: Option<crate::PyBindgenError>,
    }
    impl Sink<'_> {
        fn checkpoint(&mut self) -> std::io::Result<()> {
            let result = self
                .budget
                .checkpoint_wall(ResourcePhase::Normalization)
                .and_then(|()| {
                    self.budget
                        .checkpoint_peak_rss_delta(ResourcePhase::Normalization)
                });
            if let Err(error) = result {
                self.failure = Some(error);
                return Err(std::io::Error::other(
                    "operation identity resource check failed",
                ));
            }
            self.since_checkpoint = 0;
            Ok(())
        }
    }
    impl std::io::Write for Sink<'_> {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            for chunk in bytes.chunks(65_536) {
                self.hasher.write(chunk);
                self.since_checkpoint += chunk.len();
                if self.since_checkpoint >= 65_536 {
                    self.checkpoint()?;
                }
            }
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    budget.checkpoint_wall(ResourcePhase::Normalization)?;
    budget.checkpoint_peak_rss_delta(ResourcePhase::Normalization)?;
    let mut sink = Sink {
        hasher: crate::report::StableFnv1a64::default(),
        budget,
        since_checkpoint: 0,
        failure: None,
    };
    let result = serde_json::to_writer(&mut sink, value);
    if let Some(error) = sink.failure {
        return Err(error);
    }
    result.map_err(|error| {
        crate::PyBindgenError::CodegenError(format!(
            "failed to derive operation correlation identity: {error}"
        ))
    })?;
    budget.checkpoint_wall(ResourcePhase::Normalization)?;
    budget.checkpoint_peak_rss_delta(ResourcePhase::Normalization)?;
    Ok(format!("fnv1a64:{:016x}", sink.hasher.finish()))
}

#[cfg(test)]
mod tests {
    use super::*;

    // These independent DTOs mirror the wire projection and deliberately do not reuse the
    // production seed types, so selection-off parity cannot pass by merely omitting the
    // optional field.
    #[derive(serde::Serialize)]
    struct MirrorSeed<'a> {
        algorithm: &'static str,
        generator_version: &'static str,
        source_kind: &'static str,
        roots: Vec<String>,
        input_hashes: Vec<(String, String)>,
        transport_sha256: Option<&'a str>,
        transport_bytes: Option<usize>,
        transport_byte_limit: Option<usize>,
        provenance: &'a [String],
        config: crate::Config,
    }

    #[derive(serde::Serialize)]
    struct HistoricalPrecisionIdentity<'a> {
        maximum: usize,
        reasons: Vec<&'static str>,
        symbols: &'a [String],
    }

    #[derive(serde::Serialize)]
    struct HistoricalGenerationIdentity {
        call_builders: bool,
    }

    #[derive(serde::Serialize)]
    struct MirrorAnalysisSeed<'a, 'p> {
        algorithm: &'static str,
        generation: MirrorSeed<'a>,
        mode: &'static str,
        effective_features: Vec<&'static str>,
        observations: &'a crate::annotation::AnnotationFacts,
        #[serde(skip_serializing_if = "Option::is_none")]
        precision: Option<HistoricalPrecisionIdentity<'p>>,
        #[serde(skip_serializing_if = "Option::is_none")]
        generation_options: Option<HistoricalGenerationIdentity>,
    }

    fn historical_seed<'a>(graph: &'a NormalizedGraph, config: &crate::Config) -> MirrorSeed<'a> {
        let mut config = config.clone();
        config.enum_raw_fallback_paths.sort();
        config.enum_raw_fallback_paths.dedup();
        config.blocklist_names.sort();
        config.blocklist_names.dedup();
        let source = graph.source();
        MirrorSeed {
            algorithm: "pyo3_bindgen.operation",
            generator_version: env!("CARGO_PKG_VERSION"),
            source_kind: source.kind().as_str(),
            roots: graph.operation_roots(),
            input_hashes: graph.operation_input_hashes(),
            transport_sha256: source.transport_sha256(),
            transport_bytes: source.transport_bytes(),
            transport_byte_limit: source.transport_byte_limit(),
            provenance: source.provenance(),
            config,
        }
    }

    fn historical_precision(
        precision: Option<&crate::analysis::PrecisionPolicy>,
    ) -> Option<HistoricalPrecisionIdentity<'_>> {
        precision.map(|precision| HistoricalPrecisionIdentity {
            maximum: precision.maximum(),
            reasons: precision
                .reasons()
                .iter()
                .map(|reason| reason.code())
                .collect(),
            symbols: precision.symbols(),
        })
    }

    fn historical_generation(
        options: &crate::GenerationOptions,
    ) -> Option<HistoricalGenerationIdentity> {
        options
            .call_builders()
            .then_some(HistoricalGenerationIdentity {
                call_builders: true,
            })
    }

    fn mirror_analysis_identity(
        graph: &NormalizedGraph,
        config: &crate::Config,
        precision: Option<&crate::analysis::PrecisionPolicy>,
        options: &crate::GenerationOptions,
    ) -> String {
        let seed = MirrorAnalysisSeed {
            algorithm: "pyo3_bindgen.operation",
            generation: historical_seed(graph, config),
            mode: "observed",
            effective_features: crate::analysis::effective_features(),
            observations: graph.annotations(),
            precision: historical_precision(precision),
            generation_options: historical_generation(options),
        };
        format!(
            "op:{}",
            crate::stable_hash(serde_json::to_vec(&seed).unwrap())
        )
    }

    fn historical_graph() -> NormalizedGraph {
        let schema = crate::SchemaIr {
            modules: vec![crate::ModuleIr {
                name: "operation_historical_fixture".to_owned(),
                docstring: None,
                is_package: false,
                classes: Vec::new(),
                enums: Vec::new(),
                functions: Vec::new(),
                properties: Vec::new(),
                submodules: Vec::new(),
                prelude: Vec::new(),
                imports: Vec::new(),
                type_vars: Vec::new(),
            }],
        };
        let finish = crate::external_ir::ExternalIrState::register(None, schema)
            .finish(&crate::Config::default())
            .unwrap();
        let module = finish.modules.into_iter().next().unwrap();
        let mut input_hashes = rustc_hash::FxHashMap::default();
        input_hashes.insert(module.name.clone(), module.input_hash().unwrap());
        NormalizedGraph::from_external_ir(
            vec![module],
            input_hashes,
            Vec::new(),
            vec!["operation_historical_fixture".to_owned()],
        )
        .unwrap()
    }

    #[test]
    fn correlation_prefix_is_canonical() {
        let value = format!("op:{}", crate::stable_hash(b"seed"));
        assert!(value.starts_with("op:fnv1a64:"));
        assert_eq!(value.len(), "op:fnv1a64:".len() + 16);
    }

    #[test]
    fn streaming_identity_matches_canonical_json_across_chunk_boundaries() {
        let value = serde_json::json!({"unicode":"λ\n\"".repeat(100_000), "ordered":[3, 2, 1]});
        let tracker = crate::resource::BudgetTracker::new(crate::GenerationBudget::default());
        assert_eq!(
            super::hash_observations(&value, &tracker).unwrap(),
            crate::stable_hash(serde_json::to_vec(&value).unwrap())
        );
        let exhausted = crate::resource::BudgetTracker::new(crate::GenerationBudget {
            max_wall_time: std::time::Duration::ZERO,
            ..crate::GenerationBudget::default()
        });
        assert!(
            matches!(super::hash_observations(&value, &exhausted), Err(crate::PyBindgenError::ResourceLimitExceeded(error)) if error.kind == crate::ResourceKind::WallTime && error.phase == crate::ResourcePhase::Normalization)
        );
    }

    #[test]
    fn selection_identity_preserves_exact_canonical_roots_and_policy() {
        let request = crate::selection::Request {
            roots: vec![
                "pkg.second".to_owned(),
                "pkg.first".to_owned(),
                "pkg.second".to_owned(),
            ],
            referenced_types: crate::selection::ReferencedTypes::Dynamic,
        };
        let budget = crate::resource::BudgetTracker::new(crate::GenerationBudget::default());
        let identity = selection_identity(&request, &budget).unwrap();
        assert_eq!(
            serde_json::to_value(identity).unwrap(),
            serde_json::json!({
                "roots": ["pkg.first", "pkg.second"],
                "referenced_types": "dynamic",
            })
        );
    }

    #[test]
    fn selection_identity_rejects_empty_roots_before_hashing() {
        let request = crate::selection::Request {
            roots: Vec::new(),
            referenced_types: crate::selection::ReferencedTypes::Include,
        };
        let budget = crate::resource::BudgetTracker::new(crate::GenerationBudget::default());
        let error = selection_identity(&request, &budget).unwrap_err();
        assert!(error.to_string().contains("NoRoots"), "{error}");
    }

    #[test]
    fn selection_identity_charges_input_root_cardinality() {
        let request = crate::selection::Request {
            roots: vec!["pkg.first".to_owned(), "pkg.first".to_owned()],
            referenced_types: crate::selection::ReferencedTypes::Include,
        };
        let budget = crate::resource::BudgetTracker::new(crate::GenerationBudget {
            max_model_nodes: 1,
            ..crate::GenerationBudget::default()
        });
        assert!(matches!(
            selection_identity(&request, &budget),
            Err(crate::PyBindgenError::ResourceLimitExceeded(error))
                if error.kind == crate::ResourceKind::ModelNodes
                    && error.phase == crate::ResourcePhase::Normalization
                    && error.observed == 2
                    && error.limit == 1
        ));
    }

    #[test]
    fn selection_identity_accepts_the_inclusive_root_budget() {
        let request = crate::selection::Request {
            roots: vec!["pkg.first".to_owned(), "pkg.second".to_owned()],
            referenced_types: crate::selection::ReferencedTypes::Include,
        };
        let budget = crate::resource::BudgetTracker::new(crate::GenerationBudget {
            max_model_nodes: request.roots.len(),
            ..crate::GenerationBudget::default()
        });
        assert!(selection_identity(&request, &budget).is_ok());
    }

    #[test]
    fn selection_identity_validates_invalid_roots_in_canonical_order() {
        let make_request = |roots: &[&str]| crate::selection::Request {
            roots: roots.iter().map(|root| (*root).to_owned()).collect(),
            referenced_types: crate::selection::ReferencedTypes::Include,
        };
        let budget = crate::GenerationBudget::default();
        let first = selection_identity(
            &make_request(&["pkg.valid", "pkg..invalid"]),
            &crate::resource::BudgetTracker::new(budget),
        )
        .unwrap_err()
        .to_string();
        let second = selection_identity(
            &make_request(&["pkg..invalid", "pkg.valid"]),
            &crate::resource::BudgetTracker::new(budget),
        )
        .unwrap_err()
        .to_string();
        assert_eq!(first, second);
        assert!(first.contains("InvalidRoot(\"pkg..invalid\")"), "{first}");
    }

    #[test]
    fn selection_off_identity_matches_the_mirror_seed_for_all_opt_ins() {
        let graph = historical_graph();
        let config = crate::Config::default();
        let precision_zero = crate::analysis::PrecisionPolicy::new(0);
        let precision_one = crate::analysis::PrecisionPolicy::new(1);
        let policies = [
            ("none", None),
            ("zero", Some(&precision_zero)),
            ("one", Some(&precision_one)),
        ];
        for builders in [false, true] {
            let options = crate::GenerationOptions::new().with_call_builders(builders);
            for (precision_label, precision) in policies {
                let budget =
                    crate::resource::BudgetTracker::new(crate::GenerationBudget::default());
                let actual = OperationId::for_graph_with_analysis(
                    &graph, &config, precision, &options, &budget,
                )
                .unwrap();
                assert_eq!(
                    actual.as_str(),
                    mirror_analysis_identity(&graph, &config, precision, &options),
                    "builders={builders}, precision={precision_label}"
                );
            }
        }
    }
}
