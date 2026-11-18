use crate::SchemaIr;
use sha2::{Digest, Sha256};
use std::io;
use std::io::Write;

pub(crate) fn serialized_schema_identity(
    schema: &SchemaIr,
    overflow_message: &'static str,
) -> serde_json::Result<(u64, String)> {
    let mut sink = SchemaIdentitySink {
        hash: Sha256::new(),
        bytes: 0,
        overflow_message,
    };
    serde_json::to_writer(&mut sink, schema)?;
    Ok((sink.bytes, format!("{:x}", sink.hash.finalize())))
}

struct SchemaIdentitySink {
    hash: Sha256,
    bytes: u64,
    overflow_message: &'static str,
}

impl Write for SchemaIdentitySink {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let count =
            u64::try_from(bytes.len()).map_err(|_| io::Error::other(self.overflow_message))?;
        self.bytes = self
            .bytes
            .checked_add(count)
            .ok_or_else(|| io::Error::other(self.overflow_message))?;
        self.hash.update(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}
