use super::{BuildUpdate, Codegen, GenerationReport};
use crate::emission::{EmissionPolicy, TokenStreamMetadata};
use crate::report::OutputMetadata;
use crate::{ArtifactUpdate, PyBindgenError, Result};

#[derive(Clone, Copy)]
enum OutputMode {
    Always,
    IfChanged,
}

impl Codegen {
    /// Generate the Rust FFI bindings and atomically write their canonical formatting.
    ///
    /// # Errors
    ///
    /// The error reports a source, configuration, acquisition, generation, or output failure.
    pub fn build(self, output_path: impl AsRef<std::path::Path>) -> Result<()> {
        self.build_with_report(output_path)?;
        Ok(())
    }

    /// Generate the Rust FFI bindings, atomically write their canonical formatting,
    /// and report the exact bytes written to the caller-provided path.
    ///
    /// # Errors
    ///
    /// The error reports a source, configuration, acquisition, generation, or output failure.
    pub fn build_with_report(
        self,
        output_path: impl AsRef<std::path::Path>,
    ) -> Result<GenerationReport> {
        self.build_with_update(output_path.as_ref(), OutputMode::Always)
            .map(BuildUpdate::into_report)
    }

    /// Generate bindings and replace the destination only when its bytes differ.
    ///
    /// Equal files retain their identity, modification time, and permissions, but are still
    /// synchronized under the publication locks. Directory-sync failure is an error; unsupported
    /// directory sync keeps the same compatibility behavior as [`Self::build`]. This operation
    /// does not skip generation or claim that Cargo will skip recompiling the consumer.
    ///
    /// # Errors
    ///
    /// The error reports a source, configuration, acquisition, generation, or output failure.
    pub fn build_if_changed(
        self,
        output_path: impl AsRef<std::path::Path>,
    ) -> Result<ArtifactUpdate> {
        self.build_if_changed_with_report(output_path)
            .map(|result| result.update())
    }

    /// Generate and deliver bindings conditionally, retaining both the report and update kind.
    ///
    /// # Errors
    ///
    /// The error reports a source, configuration, acquisition, generation, or output failure.
    pub fn build_if_changed_with_report(
        self,
        output_path: impl AsRef<std::path::Path>,
    ) -> Result<BuildUpdate> {
        self.build_with_update(output_path.as_ref(), OutputMode::IfChanged)
    }

    fn build_with_update(
        self,
        output_path: &std::path::Path,
        mode: OutputMode,
    ) -> Result<BuildUpdate> {
        let mut publication = crate::PublicationPlan::snapshot(
            crate::PublicationPolicy::codegen(),
            None,
            Some(output_path),
            None,
        )
        .map_err(PyBindgenError::CodegenError)?
        .acquire()
        .map_err(PyBindgenError::CodegenError)?;
        // `report.outputs` is replaced with the written-file entry below, so the
        // token-stream hash would be computed only to be thrown away.
        let policy = EmissionPolicy::new(TokenStreamMetadata::Omitted);
        let emitted = self.generate_with_report_inner_tracking(policy, None)?;
        publication.set_operation_id(emitted.generated.report.operation_id.as_deref());
        let mut report = emitted.generated.report;
        let (publication_attempt, update) = match mode {
            OutputMode::IfChanged => publication.publish_output_if_changed(&emitted.artifact),
            OutputMode::Always => (
                publication.publish_output(&emitted.artifact),
                Some(ArtifactUpdate::Replaced),
            ),
        };
        if let Some(failure) = publication_attempt.failure {
            return Err(PyBindgenError::CodegenError(failure.message));
        }
        report.outputs = vec![OutputMetadata::from_path_bytes(
            "file",
            Some(output_path),
            emitted.artifact.bytes(),
        )];
        Ok(BuildUpdate {
            report,
            update: update.ok_or_else(|| {
                PyBindgenError::CodegenError(
                    "successful output delivery did not identify its filesystem update".to_owned(),
                )
            })?,
        })
    }
}
