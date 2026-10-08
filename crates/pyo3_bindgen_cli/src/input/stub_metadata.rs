//! Advisory provenance for static-stub IR. It never supplies replay configuration.

use pyo3_bindgen::{
    DiagnosticSeverity, GenerationDiagnostic, GenerationReport, SchemaIr, StubManifestError,
    read_stub_manifest,
};
use serde::{
    Deserialize,
    de::{MapAccess, Visitor},
};
use serde_json::value::RawValue;
use std::{
    collections::{BTreeMap, BTreeSet},
    fmt,
};

const EXTENSION: &str = "pyo3_bindgen.stub";
const PATH: &str = "extensions.pyo3_bindgen.stub";

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum StubMetadata {
    Absent,
    Recognized {
        python_major: u64,
        python_minor: u64,
        platform: String,
        source_files: usize,
        source_bytes: u64,
        complete: bool,
        diagnostic_count: usize,
        overload_count: usize,
        schema_sha256: String,
    },
    Invalid,
    SchemaMismatch,
}

impl StubMetadata {
    pub(crate) fn producer_assessment(
        &self,
    ) -> Result<pyo3_bindgen::selection::ProducerAssessment, String> {
        use pyo3_bindgen::selection::ProducerAssessment;
        Ok(match self {
            Self::Absent => ProducerAssessment::absent(),
            Self::Invalid => ProducerAssessment::invalid(),
            Self::SchemaMismatch => ProducerAssessment::schema_mismatch(),
            Self::Recognized {
                complete,
                schema_sha256,
                ..
            } => ProducerAssessment::recognized(*complete, *complete, schema_sha256.clone())
                .map_err(|error| error.to_string())?,
        })
    }

    pub(super) fn read(extensions: Option<&RawValue>, schema: &SchemaIr) -> Self {
        let Some(extensions) = extensions else {
            return Self::Absent;
        };
        let Ok(extensions) = serde_json::from_str::<UniqueRawMap>(extensions.get()) else {
            return Self::Invalid;
        };
        if extensions.duplicates.contains(EXTENSION) {
            return Self::Invalid;
        }
        let Some(raw) = extensions.fields.get(EXTENSION) else {
            return Self::Absent;
        };

        match read_stub_manifest(raw.get().as_bytes(), schema) {
            Ok(facts) => Self::Recognized {
                python_major: facts.python_major(),
                python_minor: facts.python_minor(),
                platform: facts.platform().to_owned(),
                source_files: facts.source_files(),
                source_bytes: facts.source_bytes(),
                complete: facts.complete(),
                diagnostic_count: facts.diagnostic_count(),
                overload_count: facts.overload_count(),
                schema_sha256: facts.schema_sha256().to_owned(),
            },
            Err(StubManifestError::SchemaMismatch) => Self::SchemaMismatch,
            Err(StubManifestError::Invalid | StubManifestError::SchemaTooDeep) => Self::Invalid,
        }
    }

    pub(crate) fn attach(&self, report: &mut GenerationReport) {
        report.diagnostics.extend(self.diagnostics());
    }

    pub(super) fn emit_events(&self) {
        if let Self::Recognized {
            python_major,
            python_minor,
            source_files,
            source_bytes,
            complete,
            diagnostic_count,
            overload_count,
            schema_sha256,
            ..
        } = self
        {
            tracing::info!(target: "pyo3_bindgen_cli::stub_replay",
                python_major, python_minor, source_files, source_bytes, complete,
                producer_diagnostics = diagnostic_count, overloads = overload_count,
                schema_sha256, "static-stub producer metadata recognized");
        }
        for diagnostic in self.diagnostics() {
            if diagnostic.severity == DiagnosticSeverity::Warning {
                tracing::warn!(target: "pyo3_bindgen_cli::stub_replay",
                    code = diagnostic.code.as_str(), message = diagnostic.message.as_str(),
                    "static-stub replay warning");
            }
        }
    }

    fn diagnostics(&self) -> Vec<GenerationDiagnostic> {
        let diagnostic = |severity, code: &str, message: String| GenerationDiagnostic {
            severity,
            code: code.to_owned(),
            path: Some(PATH.to_owned()),
            message,
        };
        let warning = |code, message| diagnostic(DiagnosticSeverity::Warning, code, message);
        match self {
            Self::Absent => Vec::new(),
            Self::Invalid => vec![warning(
                "stub_manifest_invalid",
                "static-stub producer metadata is invalid; producer completeness is unknown".to_owned(),
            )],
            Self::SchemaMismatch => vec![warning(
                "stub_schema_mismatch",
                "static-stub schema length or SHA-256 does not match the decoded schema; producer completeness is unknown".to_owned(),
            )],
            Self::Recognized {
                python_major,
                python_minor,
                platform,
                source_files,
                source_bytes,
                complete,
                diagnostic_count,
                overload_count,
                schema_sha256,
            } => {
                let mut result = vec![diagnostic(
                    DiagnosticSeverity::Info,
                    "stub_manifest",
                    format!("recognized static-stub manifest; target=Python {python_major}.{python_minor} (platform_bytes={}), sources={source_files} ({source_bytes} bytes), producer_diagnostics={diagnostic_count}, overloads={overload_count}, complete={complete}; checked schema sha256:{schema_sha256}", platform.len()),
                )];
                if !complete {
                    result.push(warning(
                        "stub_producer_incomplete",
                        format!("static-stub producer reports incomplete representation with {diagnostic_count} diagnostic(s); IR generation completeness is separate"),
                    ));
                }
                result
            }
        }
    }
}

struct UniqueRawMap {
    fields: BTreeMap<String, Box<RawValue>>,
    duplicates: BTreeSet<String>,
}

impl<'de> Deserialize<'de> for UniqueRawMap {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct UniqueRawMapVisitor;

        impl<'de> Visitor<'de> for UniqueRawMapVisitor {
            type Value = UniqueRawMap;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("an object with unique property names")
            }

            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut fields = BTreeMap::new();
                let mut duplicates = BTreeSet::new();
                while let Some((key, value)) = map.next_entry::<String, Box<RawValue>>()? {
                    if fields.insert(key.clone(), value).is_some() {
                        duplicates.insert(key);
                    }
                }
                Ok(UniqueRawMap { fields, duplicates })
            }
        }

        deserializer.deserialize_map(UniqueRawMapVisitor)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pyo3_bindgen::{ModuleIr, SchemaIr};
    use sha2::{Digest, Sha256};

    const ALGORITHM: &str = "pyo3_bindgen.schema_ir.serde_json";

    fn schema() -> SchemaIr {
        SchemaIr {
            modules: vec![ModuleIr {
                name: "pkg".into(),
                docstring: None,
                is_package: true,
                classes: Vec::new(),
                enums: Vec::new(),
                functions: Vec::new(),
                properties: Vec::new(),
                submodules: Vec::new(),
                prelude: Vec::new(),
                imports: Vec::new(),
                type_vars: Vec::new(),
            }],
        }
    }

    fn manifest(schema: &SchemaIr) -> serde_json::Value {
        let bytes = serde_json::to_vec(schema).unwrap();
        serde_json::json!({
            "producer_version": "0.6.0",
            "target": { "python_major": 3, "python_minor": 14, "platform": "linux" },
            "schema_identity": {
                "algorithm": ALGORITHM,
                "sha256": format!("{:x}", Sha256::digest(&bytes)),
                "bytes": bytes.len(),
            },
            "sources": [],
            "complete": true,
            "diagnostics": [],
            "overloads": [],
        })
    }

    fn read(value: &serde_json::Value, schema: &SchemaIr) -> StubMetadata {
        let extensions = serde_json::Map::from_iter([(EXTENSION.to_owned(), value.clone())]);
        let raw = RawValue::from_string(serde_json::to_string(&extensions).unwrap()).unwrap();
        StubMetadata::read(Some(&raw), schema)
    }

    #[test]
    fn recognizes_manifest_with_diagnostics_and_assessment() {
        let schema = schema();
        let metadata = read(&manifest(&schema), &schema);
        assert!(matches!(metadata, StubMetadata::Recognized { .. }));
        assert!(metadata.producer_assessment().is_ok());
        let diagnostic = &metadata.diagnostics()[0];
        assert!(
            diagnostic
                .message
                .contains("recognized static-stub manifest;")
        );
    }

    #[test]
    fn maps_duplicate_and_schema_mismatch_to_cli_states() {
        let schema = schema();

        let mut mismatch = manifest(&schema);
        mismatch["schema_identity"]["sha256"] = serde_json::json!("0".repeat(64));
        assert_eq!(read(&mismatch, &schema), StubMetadata::SchemaMismatch);

        let duplicate = format!(
            "{{\"producer_version\":\"0.6.0\",\"producer_version\":\"0.6.0\",{}}}",
            manifest(&schema)
                .as_object()
                .unwrap()
                .iter()
                .filter(|(key, _)| key.as_str() != "producer_version")
                .map(|(key, value)| format!("{key:?}:{value}"))
                .collect::<Vec<_>>()
                .join(",")
        );
        let extensions = format!("{{\"{EXTENSION}\":{duplicate}}}");
        let raw = RawValue::from_string(extensions).unwrap();
        assert_eq!(
            StubMetadata::read(Some(&raw), &schema),
            StubMetadata::Invalid
        );
    }
}
