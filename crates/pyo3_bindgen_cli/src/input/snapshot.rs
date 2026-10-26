//! Bounded byte acquisition and hashing for external IR snapshots.

use super::decode::decode_wire_document;
use super::{ExternalIrInputError, ExternalIrSnapshot};
use sha2::{Digest, Sha256};
use std::io::Read;

#[cfg(test)]
pub(crate) fn read_external_ir_snapshot<R: Read>(
    reader: R,
    limit: usize,
) -> Result<ExternalIrSnapshot, ExternalIrInputError> {
    read_external_ir_snapshot_with_policy(reader, limit, false)
}

pub(super) fn read_external_ir_snapshot_with_policy<R: Read>(
    reader: R,
    limit: usize,
    deny_warnings: bool,
) -> Result<ExternalIrSnapshot, ExternalIrInputError> {
    let mut raw_bytes = Vec::new();
    reader
        .take((limit as u64).saturating_add(1))
        .read_to_end(&mut raw_bytes)
        .map_err(ExternalIrInputError::Read)?;
    if raw_bytes.len() > limit {
        return Err(ExternalIrInputError::TooLarge { limit });
    }

    let decoded = decode_wire_document(&raw_bytes, deny_warnings)?;
    let digest = Sha256::digest(&raw_bytes);
    let sha256 = format!("sha256:{digest:x}");

    Ok(ExternalIrSnapshot {
        schema: decoded.schema,
        raw_bytes,
        sha256,
        byte_limit: limit,
        compatibility_warnings: decoded.warning_summary.paths.clone(),
        warning_summary: decoded.warning_summary,
        capture_metadata: decoded.capture_metadata,
        stub_metadata: decoded.stub_metadata,
        accepted_envelope: decoded.accepted_envelope,
    })
}
