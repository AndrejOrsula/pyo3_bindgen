use std::io::Write;

use serde::Serialize;
use sha2::{Digest, Sha256};

use super::{
    CaptureAssessment, CaptureByteLimitExceeded, CaptureDiscovery, CaptureFailure, CaptureLoss,
    CaptureManifest, CaptureOptions, CaptureOutput, CapturePackage, CapturePolicy, CaptureRuntime,
    FailureData, SchemaIdentity,
};
use crate::resource::{BudgetTracker, ResourceKind, ResourcePhase};
use crate::{Config, PyBindgenError, SchemaIr, TextArtifact};

impl Serialize for CaptureAssessment {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        #[derive(Serialize)]
        struct Representation<'a> {
            complete: bool,
            losses: &'a [CaptureLoss],
        }
        #[derive(Serialize)]
        struct Assessment<'a> {
            discovery: &'a CaptureDiscovery,
            representation: Representation<'a>,
            complete: bool,
        }
        Assessment {
            discovery: &self.discovery,
            representation: Representation {
                complete: self.representation_complete(),
                losses: &self.losses,
            },
            complete: self.complete(),
        }
        .serialize(serializer)
    }
}

fn checkpoint(budget: &BudgetTracker) -> crate::PyBindgenResult<()> {
    budget.checkpoint_wall(ResourcePhase::Emission)?;
    budget.checkpoint_peak_rss_delta(ResourcePhase::Emission)
}

struct Sink<'a> {
    bytes: Option<Vec<u8>>,
    hash: Sha256,
    length: usize,
    maximum: usize,
    budget: &'a BudgetTracker,
    since_checkpoint: usize,
    failure: Option<FailureData>,
}

impl<'a> Sink<'a> {
    fn new(retain: bool, maximum: usize, budget: &'a BudgetTracker) -> Self {
        Self {
            bytes: retain.then(Vec::new),
            hash: Sha256::new(),
            length: 0,
            maximum,
            budget,
            since_checkpoint: 0,
            failure: None,
        }
    }
    fn serialize(&mut self, value: &impl Serialize, newline: bool) -> Result<(), FailureData> {
        checkpoint(self.budget).map_err(FailureData::Engine)?;
        let result = serde_json::to_writer(&mut *self, value).and_then(|()| {
            if newline {
                self.write_all(b"\n").map_err(serde_json::Error::io)
            } else {
                Ok(())
            }
        });
        if let Some(failure) = self.failure.take() {
            return Err(failure);
        }
        result.map_err(|error| {
            FailureData::Engine(PyBindgenError::CodegenError(format!(
                "failed to serialize capture: {error}"
            )))
        })?;
        checkpoint(self.budget).map_err(FailureData::Engine)
    }
}

impl Write for Sink<'_> {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        let observed = self.length as u128 + bytes.len() as u128;
        if observed > self.maximum as u128 {
            self.failure = Some(FailureData::ByteLimit(CaptureByteLimitExceeded {
                observed,
                limit: self.maximum,
            }));
            return Err(std::io::Error::other("capture byte limit exceeded"));
        }
        if let Err(error) = self.budget.check_whole_resource(
            ResourceKind::OutputBytes,
            ResourcePhase::Emission,
            observed,
        ) {
            self.failure = Some(FailureData::Engine(error));
            return Err(std::io::Error::other("capture output budget exceeded"));
        }
        let mut remaining = bytes;
        while !remaining.is_empty() {
            let count = remaining.len().min(65_536 - self.since_checkpoint);
            let chunk = &remaining[..count];
            if let Some(retained) = &mut self.bytes {
                retained.extend_from_slice(chunk);
            }
            self.hash.update(chunk);
            self.length += count;
            remaining = &remaining[count..];
            self.since_checkpoint += count;
            if self.since_checkpoint == 65_536 {
                if let Err(error) = checkpoint(self.budget) {
                    self.failure = Some(FailureData::Engine(error));
                    return Err(std::io::Error::other("capture resource check failed"));
                }
                self.since_checkpoint = 0;
            }
        }
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

pub(crate) fn finish(
    projection: crate::syntax::capture::Projection,
    mut cfg: Config,
    options: CaptureOptions,
    runtime: CaptureRuntime,
    packages: Vec<CapturePackage>,
    budget: &BudgetTracker,
) -> Result<CaptureOutput, CaptureFailure> {
    let assessment = CaptureAssessment {
        discovery: projection.discovery,
        losses: projection.losses,
    };
    if !options.allow_partial && !assessment.complete() {
        return Err(CaptureFailure::incomplete(assessment));
    }
    let mut schema_sink = Sink::new(false, options.max_bytes, budget);
    if let Err(inner) = schema_sink.serialize(&projection.schema, false) {
        return Err(CaptureFailure {
            inner,
            assessment: Some(Box::new(assessment)),
        });
    }
    let schema_identity = SchemaIdentity {
        algorithm: "pyo3_bindgen.schema_ir.serde_json",
        sha256: format!("{:x}", schema_sink.hash.finalize()),
        bytes: schema_sink.length,
    };
    cfg.blocklist_names.sort();
    cfg.blocklist_names.dedup();
    cfg.enum_raw_fallback_paths.sort();
    cfg.enum_raw_fallback_paths.dedup();
    let manifest = CaptureManifest {
        generator_version: env!("CARGO_PKG_VERSION"),
        effective_features: crate::analysis::effective_features(),
        runtime,
        packages,
        options: CapturePolicy {
            acquisition: cfg,
            allow_partial: options.allow_partial,
        },
        schema: schema_identity,
        assessment,
        provenance: options.provenance,
    };
    #[derive(Serialize)]
    struct Extensions<'a> {
        #[serde(rename = "pyo3_bindgen.capture")]
        capture: &'a CaptureManifest,
    }
    #[derive(Serialize)]
    struct Envelope<'a> {
        schema: &'a SchemaIr,
        extensions: Extensions<'a>,
    }
    let envelope = Envelope {
        schema: &projection.schema,
        extensions: Extensions { capture: &manifest },
    };
    let mut sink = Sink::new(true, options.max_bytes, budget);
    if let Err(inner) = sink.serialize(&envelope, true) {
        return Err(CaptureFailure {
            inner,
            assessment: Some(Box::new(manifest.assessment)),
        });
    }
    let raw_sha256 = format!("{:x}", sink.hash.finalize());
    let contents =
        String::from_utf8(sink.bytes.unwrap_or_default()).map_err(|error| CaptureFailure {
            inner: FailureData::Engine(PyBindgenError::CodegenError(format!(
                "invalid capture UTF-8: {error}"
            ))),
            assessment: Some(Box::new(manifest.assessment.clone())),
        })?;
    checkpoint(budget).map_err(|error| CaptureFailure {
        inner: FailureData::Engine(error),
        assessment: Some(Box::new(manifest.assessment.clone())),
    })?;
    Ok(CaptureOutput {
        schema: projection.schema,
        manifest,
        artifact: TextArtifact::new(contents),
        raw_sha256,
    })
}
