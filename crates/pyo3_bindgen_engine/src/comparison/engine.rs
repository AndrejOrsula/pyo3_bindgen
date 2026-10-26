use super::diff;
use super::types::{
    Change, Comparison, ComparisonError, ComparisonOptions, FailurePolicy, InputIdentity, Manifest,
};
use super::writer::{BoundedWriter, output_limit};
use crate::TextArtifact;
use serde::Serialize;
use std::io::Write;

impl Comparison {
    /// Closed comparison JSON, with a final newline and an inclusive byte cap.
    ///
    /// # Errors
    ///
    /// The error reports failure to stay within the bounded output size.
    pub fn json(&self, policy: FailurePolicy) -> Result<TextArtifact, ComparisonError> {
        #[derive(Serialize)]
        struct Document<'a> {
            status: &'static str,
            code: Option<&'static str>,
            policy: FailurePolicy,
            scope: &'static str,
            old: &'a InputIdentity,
            new: &'a InputIdentity,
            changes: &'a [Change],
        }
        let rejected = policy.rejects(self);
        let document = Document {
            status: if rejected { "rejected" } else { "accepted" },
            code: rejected.then_some("comparison_policy_rejected"),
            policy,
            scope: "observed_api_only",
            old: &self.old,
            new: &self.new,
            changes: &self.changes,
        };
        let mut sink = BoundedWriter::new(self.max_output_bytes);
        serde_json::to_writer(&mut sink, &document).map_err(|_| output_limit())?;
        sink.write_all(b"\n").map_err(|_| output_limit())?;
        sink.artifact()
    }

    /// Human text escapes document-controlled paths and values onto single lines.
    ///
    /// # Errors
    ///
    /// The error reports failure to stay within the bounded output size.
    pub fn human(&self, policy: FailurePolicy) -> Result<TextArtifact, ComparisonError> {
        let mut sink = BoundedWriter::new(self.max_output_bytes);
        writeln!(
            sink,
            "Observed API comparison: {}; {} change(s).",
            if policy.rejects(self) {
                "rejected"
            } else {
                "accepted"
            },
            self.changes.len()
        )
        .map_err(|_| output_limit())?;
        writeln!(
            sink,
            "Producer assessments: old={}, new={}. Runtime behavior is outside this comparison.",
            self.old.producer_status, self.new.producer_status
        )
        .map_err(|_| output_limit())?;
        for change in &self.changes {
            writeln!(
                sink,
                "{} {:?}: {:?} (Rust: {}, Python: {})",
                change.category,
                change.path,
                change.detail,
                change.rust.as_str(),
                change.python.as_str()
            )
            .map_err(|_| output_limit())?;
            // Values are JSON escaped, including embedded newlines and terminal controls.
            sink.write_all(b"  before: ").map_err(|_| output_limit())?;
            serde_json::to_writer(&mut sink, &change.before).map_err(|_| output_limit())?;
            sink.write_all(b"\n  after: ").map_err(|_| output_limit())?;
            serde_json::to_writer(&mut sink, &change.after).map_err(|_| output_limit())?;
            sink.write_all(b"\n").map_err(|_| output_limit())?;
        }
        sink.artifact()
    }
}

/// Compare equal-policy manifests, rejecting explicitly incomplete or incompatible inputs.
///
/// # Errors
///
/// The error reports invalid input, incompatible policies, or bounded output failure.
pub fn compare(
    old: &Manifest,
    new: &Manifest,
    options: &ComparisonOptions,
) -> Result<Comparison, ComparisonError> {
    for input in [old, new] {
        if input.value["acquisition"]["complete"] == false
            || input.value["producer"]["source_complete"] == false
            || input.value["producer"]["representation_complete"] == false
        {
            return Err(ComparisonError::new(
                "comparison_incomplete",
                "explicitly incomplete acquisition or producer assessment cannot establish an API comparison",
            ));
        }
    }
    for field in ["requested", "effective_features"] {
        if old.value[field] != new.value[field] {
            return Err(ComparisonError::new(
                "comparison_incompatible",
                format!("semantic inputs have different {field}"),
            ));
        }
    }
    if old.value["acquisition"]["source_kind"] != new.value["acquisition"]["source_kind"] {
        return Err(ComparisonError::new(
            "comparison_incompatible",
            "semantic inputs have different source kinds",
        ));
    }
    let changes = diff::compare(&old.value, &new.value, options)?;
    let result = Comparison {
        old: old.into(),
        new: new.into(),
        changes,
        max_output_bytes: options.max_output_bytes,
    };
    // The caller enforces its selected renderer’s output limit; this preflight only
    // protects the canonical Breaking JSON representation.
    result.json(FailurePolicy::Breaking)?;
    Ok(result)
}
