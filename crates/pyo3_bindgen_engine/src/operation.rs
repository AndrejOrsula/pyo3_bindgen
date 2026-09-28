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
        #[derive(serde::Serialize)]
        struct AnalysisSeed<'a> {
            algorithm: &'static str,
            generation: Seed<'a>,
            mode: &'static str,
            effective_features: Vec<&'static str>,
            observations: &'a crate::annotation::AnnotationFacts,
            #[serde(skip_serializing_if = "Option::is_none")]
            precision: Option<crate::analysis::PrecisionIdentity<'a>>,
            #[serde(skip_serializing_if = "Option::is_none")]
            generation_options: Option<crate::codegen::GenerationIdentity>,
        }
        let seed = AnalysisSeed {
            algorithm: "pyo3_bindgen.operation",
            generation: Seed::new(graph, config),
            mode: "observed",
            effective_features: crate::analysis::effective_features(),
            observations: graph.annotations(),
            precision: precision.map(crate::analysis::PrecisionPolicy::identity),
            generation_options: options.identity(),
        };
        Ok(Self(format!("op:{}", hash_observations(&seed, budget)?)))
    }

    pub(crate) fn as_str(&self) -> &str {
        &self.0
    }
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
}
