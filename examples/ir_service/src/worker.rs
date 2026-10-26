use pyo3_bindgen::analysis::{AnalysisOutputFailureKind, AnalysisOutputOptions};
use pyo3_bindgen::{
    Codegen, Config, ExternalIrMetadata, GenerationBudget, PyBindgenError, SchemaIr,
};
use serde::de::{self, MapAccess, SeqAccess, Visitor};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use serde_json::value::RawValue;
use std::collections::HashSet;
use std::io::{self, Read, Write};
use std::process::ExitCode;
use std::time::Duration;

pub(crate) use crate::limits::MAX_REQUEST_BYTES;
pub(crate) const MAX_RUST_BYTES: usize = 8 * 1024 * 1024;
pub(crate) const MAX_RESPONSE_BYTES: usize = 16 * 1024 * 1024;
const MAX_DEFINITIONS: usize = 5_000;
const MAX_MODEL_NODES: usize = 100_000;
const MAX_DEPTH: usize = 32;

const SCHEMA: &str = include_str!("../../../schemas/schema_ir.json");

#[derive(Serialize)]
struct ErrorEnvelope<'a> {
    error: ErrorBody<'a>,
}

#[derive(Serialize)]
struct ErrorBody<'a> {
    code: &'a str,
    message: &'a str,
}

#[derive(Serialize)]
struct SuccessEnvelope<'a> {
    rust: &'a str,
    analysis: &'a RawValue,
    report: &'a pyo3_bindgen::GenerationReport,
}

/// Process one request inside the fixed worker. All failures have fixed public text.
#[must_use]
pub(crate) fn process(input: &[u8]) -> Vec<u8> {
    match process_inner(input) {
        Ok(response) => response,
        Err(code) => error_response(code),
    }
}

fn process_inner(input: &[u8]) -> Result<Vec<u8>, &'static str> {
    if input.len() > MAX_REQUEST_BYTES {
        return Err("request_too_large");
    }
    reject_duplicate_keys(input)?;
    let document: Value = serde_json::from_slice(input).map_err(|_| "invalid_request")?;
    let schema_document: Value =
        serde_json::from_str(SCHEMA).expect("checked-in IR schema is valid");
    let validator =
        jsonschema::validator_for(&schema_document).expect("checked-in IR schema compiles");
    if validator.iter_errors(&document).next().is_some() {
        return Err("invalid_request");
    }
    let schema_value = document.get("schema").cloned().ok_or("invalid_request")?;
    let schema: SchemaIr = serde_json::from_value(schema_value).map_err(|_| "invalid_request")?;
    let metadata =
        ExternalIrMetadata::from_envelope_json(&schema, input).map_err(|_| "generation_failed")?;

    let budget = GenerationBudget {
        max_definitions: MAX_DEFINITIONS,
        max_recursion_depth: MAX_DEPTH,
        max_model_nodes: MAX_MODEL_NODES,
        max_output_bytes: MAX_RUST_BYTES,
        max_wall_time: Duration::from_secs(10),
        // Process memory is enforced by the backend cgroup, not an RSS delta estimate.
        max_peak_rss_delta_bytes: None,
    };
    let output = Codegen::new(Config::default())
        .with_external_ir_metadata(metadata)
        .map_err(|error| generation_error_code(&error))?
        .with_budget(budget)
        .modules_from_ir(schema)
        .map_err(|error| generation_error_code(&error))?
        .generate_artifact_with_analysis_output(
            AnalysisOutputOptions::default().with_max_bytes(MAX_RESPONSE_BYTES),
        )
        .map_err(|failure| {
            if failure.kind() == AnalysisOutputFailureKind::ByteLimit {
                "generation_limit_exceeded"
            } else {
                failure
                    .generation_error()
                    .map_or("generation_failed", generation_error_code)
            }
        })?;

    let analyzed = output.analyzed();
    let generated = analyzed.generated();
    let rust = generated.artifact.contents();
    if rust.len() > MAX_RUST_BYTES {
        return Err("generation_limit_exceeded");
    }
    let analysis_json = output.sidecar().contents();
    let analysis =
        RawValue::from_string(analysis_json.to_owned()).map_err(|_| "generation_failed")?;
    let envelope = SuccessEnvelope {
        rust,
        analysis: &analysis,
        report: &generated.report,
    };
    let mut response = LimitedVec::new(MAX_RESPONSE_BYTES);
    serde_json::to_writer(&mut response, &envelope).map_err(|_| "response_too_large")?;
    response.finish()
}

fn generation_error_code(error: &PyBindgenError) -> &'static str {
    match error {
        PyBindgenError::ResourceLimitExceeded(_) => "generation_limit_exceeded",
        _ => "generation_failed",
    }
}

fn reject_duplicate_keys(input: &[u8]) -> Result<(), &'static str> {
    let mut deserializer = serde_json::Deserializer::from_slice(input);
    NoDuplicateJson::deserialize(&mut deserializer).map_err(|_| "invalid_request")?;
    deserializer.end().map_err(|_| "invalid_request")
}

/// Recursively scan JSON object keys without materializing request values.
/// Serde decodes escaped key spellings before this visitor compares them.
struct NoDuplicateJson;

impl<'de> serde::Deserialize<'de> for NoDuplicateJson {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        deserializer.deserialize_any(NoDuplicateVisitor)
    }
}

struct NoDuplicateVisitor;

impl<'de> Visitor<'de> for NoDuplicateVisitor {
    type Value = NoDuplicateJson;

    fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("a JSON value without duplicate object keys")
    }

    fn visit_bool<E>(self, _value: bool) -> Result<Self::Value, E> {
        Ok(NoDuplicateJson)
    }

    fn visit_i64<E>(self, _value: i64) -> Result<Self::Value, E> {
        Ok(NoDuplicateJson)
    }

    fn visit_u64<E>(self, _value: u64) -> Result<Self::Value, E> {
        Ok(NoDuplicateJson)
    }

    fn visit_i128<E>(self, _value: i128) -> Result<Self::Value, E> {
        Ok(NoDuplicateJson)
    }

    fn visit_u128<E>(self, _value: u128) -> Result<Self::Value, E> {
        Ok(NoDuplicateJson)
    }

    fn visit_f64<E>(self, _value: f64) -> Result<Self::Value, E> {
        Ok(NoDuplicateJson)
    }

    fn visit_str<E>(self, _value: &str) -> Result<Self::Value, E> {
        Ok(NoDuplicateJson)
    }

    fn visit_string<E>(self, _value: String) -> Result<Self::Value, E> {
        Ok(NoDuplicateJson)
    }

    fn visit_unit<E>(self) -> Result<Self::Value, E> {
        Ok(NoDuplicateJson)
    }

    fn visit_none<E>(self) -> Result<Self::Value, E> {
        Ok(NoDuplicateJson)
    }

    fn visit_seq<A>(self, mut sequence: A) -> Result<Self::Value, A::Error>
    where
        A: SeqAccess<'de>,
    {
        while sequence.next_element::<NoDuplicateJson>()?.is_some() {}
        Ok(NoDuplicateJson)
    }

    fn visit_map<A>(self, mut object: A) -> Result<Self::Value, A::Error>
    where
        A: MapAccess<'de>,
    {
        let mut keys = HashSet::new();
        while let Some(key) = object.next_key::<String>()? {
            if !keys.insert(key) {
                return Err(de::Error::custom("duplicate object key"));
            }
            object.next_value::<NoDuplicateJson>()?;
        }
        Ok(NoDuplicateJson)
    }
}

fn error_response(code: &'static str) -> Vec<u8> {
    let message = match code {
        "request_too_large" => "The request exceeds the service limit.",
        "generation_limit_exceeded" => "The IR exceeds a generation resource limit.",
        "response_too_large" => "The generated response exceeds the service limit.",
        "invalid_request" => "The request is not a valid external IR envelope.",
        _ => "The generator could not process this request.",
    };
    serde_json::to_vec(&ErrorEnvelope {
        error: ErrorBody { code, message },
    })
    .expect("fixed service error serializes")
}

struct LimitedVec {
    bytes: Vec<u8>,
    limit: usize,
}

impl LimitedVec {
    fn new(limit: usize) -> Self {
        Self {
            bytes: Vec::with_capacity(limit.min(64 * 1024)),
            limit,
        }
    }

    fn finish(self) -> Result<Vec<u8>, &'static str> {
        Ok(self.bytes)
    }
}

impl Write for LimitedVec {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let attempted = self.bytes.len().saturating_add(bytes.len());
        if attempted > self.limit {
            return Err(io::Error::new(io::ErrorKind::WriteZero, "response limit"));
        }
        self.bytes.extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Read one bounded worker request, then write exactly one bounded JSON response.
pub fn run_worker_stdio() -> ExitCode {
    if !crate::worker_sandbox::install_worker_seccomp() {
        return ExitCode::FAILURE;
    }
    let mut input = Vec::new();
    if io::stdin()
        .take((MAX_REQUEST_BYTES as u64) + 1)
        .read_to_end(&mut input)
        .is_err()
    {
        let _ = io::stdout().write_all(&error_response("invalid_request"));
        return ExitCode::from(1);
    }
    let response = process(&input);
    if io::stdout().write_all(&response).is_err() || io::stdout().flush().is_err() {
        return ExitCode::from(1);
    }
    ExitCode::SUCCESS
}

/// The sandbox backend verifies this fixed evidence protocol before enabling requests.
pub fn run_sandbox_probe_stdio() -> ExitCode {
    if !crate::worker_sandbox::install_worker_seccomp() {
        return ExitCode::FAILURE;
    }
    let evidence = crate::worker_sandbox::evidence();
    let mut stdout = io::stdout().lock();
    if serde_json::to_writer(&mut stdout, &evidence).is_err()
        || stdout.write_all(b"\n").is_err()
        || stdout.flush().is_err()
    {
        return ExitCode::from(1);
    }
    // Keep the transient service and its cgroup alive until the parent has read the
    // evidence and explicitly closes stdin.
    let mut stdin = io::stdin().lock();
    let mut discard = [0_u8; 1];
    while matches!(stdin.read(&mut discard), Ok(count) if count != 0) {}
    ExitCode::SUCCESS
}

#[cfg(test)]
mod tests {
    use super::*;

    fn error_code(response: &[u8]) -> String {
        serde_json::from_slice::<Value>(response).unwrap()["error"]["code"]
            .as_str()
            .unwrap()
            .to_owned()
    }

    #[test]
    fn accepts_the_strict_envelope_and_returns_the_artifact_manifest() {
        let response =
            process(br#"{"schema":{"modules":[{"name":"example","is_package":false}]}}"#);
        let value: Value = serde_json::from_slice(&response).unwrap();
        assert!(value.get("error").is_none(), "worker returned {value}");
        assert!(!value["rust"].as_str().unwrap().is_empty());
        assert!(value["analysis"].is_object());
        assert!(value["report"].is_object());
    }

    #[test]
    fn preserves_complete_stub_overloads_as_unconsumed_generation_metadata() {
        let request = serde_json::json!({
            "schema": {"modules": [{"name": "example", "is_package": false}]},
            "extensions": {
                "pyo3_bindgen.stub": {
                    "producer_version": "0.1.0",
                    "target": {"python_major": 3, "python_minor": 12, "platform": "linux"},
                    "schema_identity": {
                        "algorithm": "pyo3_bindgen.schema_ir.serde_json",
                        "sha256": "e85cb5e0ec798d2980982c9c51559f7e31778bb2bbc01567ce31e3eab2afff4c",
                        "bytes": 51
                    },
                    "sources": [],
                    "complete": true,
                    "diagnostics": [],
                    "overloads": [{
                        "path": "example.lookup",
                        "kind": "Function",
                        "signatures": [
                            {"parameters": [], "return_type": "int"},
                            {"parameters": [{
                                "name": "key",
                                "kind": "positional_or_keyword",
                                "annotation": "str",
                                "has_default": false
                            }], "return_type": "str"}
                        ]
                    }]
                }
            }
        });
        let request = serde_json::to_vec(&request).unwrap();
        let response = process(&request);
        let value: Value = serde_json::from_slice(&response).unwrap();
        assert!(value.get("error").is_none(), "worker returned {value}");
        assert!(value["rust"].as_str().unwrap().contains("pub mod example"));
        assert_eq!(value["report"]["complete"], true);
        assert!(
            value["report"]["diagnostics"]
                .as_array()
                .unwrap()
                .iter()
                .any(|diagnostic| diagnostic["code"] == "overload_unconsumed"),
            "recognized complete metadata must report the omitted overload: {}",
            value["report"]
        );
        assert!(
            !value["rust"].as_str().unwrap().contains("lookup"),
            "service must not enable overload generation"
        );
    }

    #[test]
    fn unknown_extensions_do_not_change_default_replay() {
        let ordinary =
            process(br#"{"schema":{"modules":[{"name":"example","is_package":false}]} }"#);
        let extended = process(
            br#"{"schema":{"modules":[{"name":"example","is_package":false}]},"extensions":{"future.vendor":{"version":9,"data":[1,2,3]}}}"#,
        );
        let ordinary: Value = serde_json::from_slice(&ordinary).unwrap();
        let extended: Value = serde_json::from_slice(&extended).unwrap();
        assert_eq!(ordinary["rust"], extended["rust"]);
        assert_eq!(
            ordinary["report"]["diagnostics"],
            extended["report"]["diagnostics"]
        );
    }

    #[test]
    fn rejects_bare_ir_and_unknown_fields_at_every_envelope_level() {
        assert_eq!(
            error_code(&process(br#"{"modules":[]}"#)),
            "invalid_request"
        );
        assert_eq!(
            error_code(&process(br#"{"schema":{"modules":[]},"oops":true}"#)),
            "invalid_request"
        );
        assert_eq!(
            error_code(&process(
                br#"{"schema":{"modules":[{"name":"x","is_package":false,"surprise":0}]}}"#
            )),
            "invalid_request"
        );
    }

    #[test]
    fn rejects_duplicate_keys_even_when_escaped_or_in_extensions() {
        for request in [
            br#"{"schema":{"modules":[]},"schema":{"modules":[]}}"#.as_slice(),
            br#"{"schema":{"modules":[{"name":"x","name":"x","is_package":false}]}}"#.as_slice(),
            br#"{"schema":{"modules":[]},"extensions":{"x":{"a":1,"a":2}}}"#.as_slice(),
            br#"{"schema":{"modules":[]},"extensions":{"x":{"$serde_json::private::Number":{"nested":1,"nested":2}}}}"#.as_slice(),
            br#"{"schema":{"modules":[]},"extensions":{"k\u0065y":1,"key":1}}"#.as_slice(),
        ] {
            assert_eq!(error_code(&process(request)), "invalid_request");
        }
    }

    #[test]
    fn rejects_oversized_requests_before_schema_lowering() {
        assert_eq!(
            error_code(&process(&vec![b' '; MAX_REQUEST_BYTES + 1])),
            "request_too_large"
        );
    }

    #[test]
    fn reports_definition_budget_excess_with_a_stable_limit_code() {
        let functions: Vec<_> = (0..=MAX_DEFINITIONS)
            .map(|index| {
                serde_json::json!({
                    "name": format!("budgeted.f{index}"),
                    "kind": "Function"
                })
            })
            .collect();
        let request = serde_json::json!({
            "schema": {
                "modules": [{
                    "name": "budgeted",
                    "is_package": false,
                    "functions": functions
                }]
            }
        });
        let bytes = serde_json::to_vec(&request).unwrap();
        assert!(bytes.len() < MAX_REQUEST_BYTES);
        assert_eq!(error_code(&process(&bytes)), "generation_limit_exceeded");
    }
}
