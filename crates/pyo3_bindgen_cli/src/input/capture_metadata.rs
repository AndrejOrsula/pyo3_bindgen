//! Advisory capture provenance. It never supplies replay configuration or Python input.

use pyo3_bindgen::{Config, DiagnosticSeverity, GenerationDiagnostic, GenerationReport, SchemaIr};
use serde::{Deserialize, Deserializer};
use serde_json::{Value, value::RawValue};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    io::{self, Write},
};

const EXTENSION: &str = "pyo3_bindgen.capture";
const PATH: &str = "extensions.pyo3_bindgen.capture";
const ALGORITHM: &str = "pyo3_bindgen.schema_ir.serde_json";

#[cfg(test)]
mod tests;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum CaptureMetadata {
    Absent,
    Recognized {
        source_complete: bool,
        representation_complete: bool,
        observations: usize,
        losses: usize,
        schema_sha256: String,
    },
    Invalid,
    SchemaMismatch,
}

impl CaptureMetadata {
    pub(crate) fn producer_assessment(
        &self,
    ) -> Result<pyo3_bindgen::selection::ProducerAssessment, String> {
        use pyo3_bindgen::selection::ProducerAssessment;
        Ok(match self {
            Self::Absent => ProducerAssessment::absent(),
            Self::Invalid => ProducerAssessment::invalid(),
            Self::SchemaMismatch => ProducerAssessment::schema_mismatch(),
            Self::Recognized {
                source_complete,
                representation_complete,
                schema_sha256,
                ..
            } => ProducerAssessment::recognized(
                *source_complete,
                *representation_complete,
                schema_sha256.clone(),
            )
            .map_err(|error| error.to_string())?,
        })
    }

    pub(super) fn read(extensions: Option<&RawValue>, schema: &SchemaIr) -> Self {
        let Some(extensions) = extensions else {
            return Self::Absent;
        };
        let Ok(extensions) =
            serde_json::from_str::<BTreeMap<String, Box<RawValue>>>(extensions.get())
        else {
            return Self::Invalid;
        };
        let Some(raw) = extensions.get(EXTENSION) else {
            return Self::Absent;
        };
        let Ok(manifest) = serde_json::from_str::<Manifest>(raw.get()) else {
            return Self::Invalid;
        };
        if !manifest.valid() {
            return Self::Invalid;
        }
        let mut sink = SchemaHash {
            hash: Sha256::new(),
            bytes: 0,
        };
        if serde_json::to_writer(&mut sink, schema).is_err() {
            return Self::Invalid;
        }
        let sha256 = format!("{:x}", sink.hash.finalize());
        if sink.bytes != manifest.schema.bytes.0 || sha256 != manifest.schema.sha256 {
            return Self::SchemaMismatch;
        }
        Self::Recognized {
            source_complete: manifest.assessment.discovery.complete,
            representation_complete: manifest.assessment.representation.complete,
            observations: manifest.assessment.discovery.observations.len(),
            losses: manifest.assessment.representation.losses.len(),
            schema_sha256: sha256,
        }
    }

    pub(crate) fn attach(&self, report: &mut GenerationReport) {
        report.diagnostics.extend(self.diagnostics());
    }

    pub(super) fn emit_events(&self) {
        if let Self::Recognized {
            source_complete,
            representation_complete,
            observations,
            losses,
            schema_sha256,
        } = self
        {
            tracing::info!(target: "pyo3_bindgen_cli::capture_replay",
                source_complete, representation_complete, observation_groups = observations,
                representation_losses = losses, schema_sha256, "capture manifest recognized");
        }
        for diagnostic in self.diagnostics() {
            if diagnostic.severity == DiagnosticSeverity::Warning {
                tracing::warn!(target: "pyo3_bindgen_cli::capture_replay",
                    code = diagnostic.code.as_str(), message = diagnostic.message.as_str(),
                    "capture replay warning");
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
            Self::Invalid => vec![warning("capture_manifest_invalid", "capture manifest metadata is invalid; producer completeness is unknown".to_owned())],
            Self::SchemaMismatch => vec![warning("capture_schema_mismatch", "capture manifest schema length or SHA-256 does not match the decoded schema; producer completeness is unknown".to_owned())],
            Self::Recognized { source_complete, representation_complete, observations, losses, schema_sha256 } => {
                let mut diagnostics = vec![diagnostic(DiagnosticSeverity::Info, "capture_manifest", format!("recognized capture manifest; producer reports source_complete={source_complete}, representation_complete={representation_complete}, observation_groups={observations}, representation_losses={losses}; checked schema sha256:{schema_sha256}"))];
                if !source_complete {
                    diagnostics.push(warning("capture_source_incomplete", format!("capture producer reports incomplete source discovery; {observations} observation group(s); IR generation completeness is separate")));
                }
                if !representation_complete {
                    diagnostics.push(warning("capture_representation_loss", format!("capture producer reports {losses} representation loss(es); successful IR generation does not recover the original API")));
                }
                diagnostics
            }
        }
    }
}

struct SchemaHash {
    hash: Sha256,
    bytes: u64,
}
impl Write for SchemaHash {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.bytes = self
            .bytes
            .checked_add(
                u64::try_from(bytes.len())
                    .map_err(|_| io::Error::other("schema length overflow"))?,
            )
            .ok_or_else(|| io::Error::other("schema length overflow"))?;
        self.hash.update(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn unsigned_value(raw: &str) -> Option<u64> {
    super::json_unsigned_integer(raw).or_else(|| {
        // JSON Schema integer semantics also consider negative zero equal to zero.
        raw.strip_prefix('-')
            .and_then(super::json_unsigned_integer)
            .filter(|value| *value == 0)
    })
}

struct Unsigned(u64);
impl<'de> Deserialize<'de> for Unsigned {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = Box::<RawValue>::deserialize(deserializer)?;
        unsigned_value(raw.get())
            .map(Self)
            .ok_or_else(|| serde::de::Error::custom("expected an unsigned integer"))
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    #[serde(rename = "generator_version")]
    _generator_version: String,
    effective_features: Vec<String>,
    runtime: Runtime,
    packages: Vec<Package>,
    options: Options,
    schema: SchemaIdentity,
    assessment: Assessment,
    provenance: BTreeMap<String, String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Runtime {
    implementation: String,
    version: Vec<Unsigned>,
    // Value keeps required null fields required; Option<T> would also accept absence.
    suffix: Value,
    #[serde(rename = "free_threaded_build")]
    _free_threaded_build: bool,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Package {
    distribution: String,
    version: Value,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Options {
    acquisition: Value,
    allow_partial: bool,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SchemaIdentity {
    algorithm: String,
    sha256: String,
    bytes: Unsigned,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Assessment {
    discovery: Discovery,
    representation: Representation,
    complete: bool,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Discovery {
    complete: bool,
    observations: Vec<Observation>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Observation {
    code: String,
    path: Value,
    owner: Value,
    occurrences: Unsigned,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Representation {
    complete: bool,
    losses: Vec<Loss>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Loss {
    #[serde(rename = "symbol")]
    _symbol: String,
    position: Box<RawValue>,
    reason: String,
}

impl Manifest {
    fn valid(&self) -> bool {
        let mut features = BTreeSet::new();
        if !self.effective_features.iter().all(|name| {
            matches!(
                name.as_str(),
                "numpy"
                    | "num-complex"
                    | "limited-api"
                    | "pypy"
                    | "graalpy"
                    | "free-threaded"
                    | "python>=3.8"
                    | "python>=3.9"
                    | "python>=3.10"
                    | "python>=3.11"
                    | "python>=3.12"
                    | "python>=3.13"
                    | "python>=3.14"
            ) && features.insert(name)
        }) {
            return false;
        }
        let runtime = &self.runtime;
        if !matches!(
            runtime.implementation.as_str(),
            "cpython" | "pypy" | "graalpy"
        ) || runtime.version.len() != 3
            || runtime.version.iter().any(|part| part.0 > 255)
            || !nullable_string(&runtime.suffix, |suffix| {
                suffix.len() <= 64 && ascii_metadata(suffix, b".+_-")
            })
        {
            return false;
        }
        let mut packages = BTreeSet::new();
        if self.packages.len() > 256
            || !self.packages.iter().all(|package| {
                let distribution = &package.distribution;
                !distribution.is_empty()
                    && distribution.len() <= 256
                    && distribution.split('-').all(|part| {
                        !part.is_empty()
                            && part
                                .bytes()
                                .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit())
                    })
                    && nullable_string(&package.version, |version| {
                        !version.is_empty()
                            && version.len() <= 4096
                            && ascii_metadata(version, b".!+_-")
                    })
                    && packages.insert((distribution, package.version.as_str()))
            })
        {
            return false;
        }
        if !valid_config(&self.options.acquisition)
            || self.provenance.len() > 256
            || self
                .provenance
                .iter()
                .any(|(key, value)| key.is_empty() || key.len() > 256 || value.len() > 4096)
            || self.schema.algorithm != ALGORITHM
            || self.schema.sha256.len() != 64
            || !self
                .schema
                .sha256
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
        {
            return false;
        }
        let assessment = &self.assessment;
        if assessment.complete
            != (assessment.discovery.complete && assessment.representation.complete)
            || assessment.representation.complete != assessment.representation.losses.is_empty()
            || (!self.options.allow_partial && !assessment.complete)
        {
            return false;
        }
        assessment.discovery.observations.iter().all(|observation| {
            observation.occurrences.0 > 0
                && observation
                    .code
                    .bytes()
                    .next()
                    .is_some_and(|byte| byte.is_ascii_lowercase())
                && observation
                    .code
                    .bytes()
                    .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_')
                && nullable_string(&observation.path, |_| true)
                && nullable_string(&observation.owner, |_| true)
        }) && assessment.representation.losses.iter().all(|loss| {
            valid_position(&loss.position)
                && matches!(
                    loss.reason.as_str(),
                    "missing_observation"
                        | "signature_unavailable"
                        | "parameter_rewritten"
                        | "async_semantics"
                        | "annotation_unavailable"
                        | "annotation_not_representable"
                        | "annotation_context_changed"
                        | "flag_enum"
                        | "getter_unavailable"
                        | "missing_base"
                        | "type_variable_semantics"
                        | "nested_ownership"
                        | "ownership_unavailable"
                        | "overloads"
                        | "overloads_unavailable"
                        | "overloads_unreadable"
                        | "missing_import"
                        | "missing_prelude"
                        | "acquisition_diagnostic"
                )
        })
    }
}

fn ascii_metadata(value: &str, punctuation: &[u8]) -> bool {
    value
        .bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || punctuation.contains(&byte))
}

fn nullable_string(value: &Value, valid: impl FnOnce(&str) -> bool) -> bool {
    value.is_null() || value.as_str().is_some_and(valid)
}

fn valid_config(value: &Value) -> bool {
    let Ok(expected) = serde_json::to_value(Config::default()) else {
        return false;
    };
    let (Some(actual), Some(expected)) = (value.as_object(), expected.as_object()) else {
        return false;
    };
    actual.len() == expected.len()
        && expected.iter().all(|(key, exemplar)| {
            let Some(value) = actual.get(key) else {
                return false;
            };
            if exemplar.is_boolean() {
                return value.is_boolean();
            }
            let Some(values) = value.as_array() else {
                return false;
            };
            let mut distinct = BTreeSet::new();
            values
                .iter()
                .all(|value| value.as_str().is_some_and(|text| distinct.insert(text)))
        })
}

fn valid_position(raw: &RawValue) -> bool {
    let Ok(fields) = serde_json::from_str::<BTreeMap<String, Box<RawValue>>>(raw.get()) else {
        return false;
    };
    let Some(kind) = fields
        .get("kind")
        .and_then(|value| serde_json::from_str::<String>(value.get()).ok())
    else {
        return false;
    };
    match kind.as_str() {
        "definition" | "return" | "getter" | "setter" | "prelude" => fields.len() == 1,
        "parameter" => {
            fields.len() == 2
                && fields
                    .get("value")
                    .is_some_and(|value| unsigned_value(value.get()).is_some())
        }
        "base" | "import" | "diagnostic" => {
            fields.len() == 2
                && fields
                    .get("value")
                    .is_some_and(|value| serde_json::from_str::<String>(value.get()).is_ok())
        }
        _ => false,
    }
}
