//! External wire-input acquisition.
//!
//! Publication owns path identity and revalidation; these private modules own the JSON
//! transport edge and return the engine's transport-neutral `SchemaIr` value.

mod capture_metadata;
pub(crate) use capture_metadata::CaptureMetadata;
mod decode;
mod load;
mod snapshot;
mod stub_metadata;
pub(crate) use stub_metadata::StubMetadata;
mod types;

#[cfg(test)]
use decode::decode_bare_schema;
#[cfg(test)]
use decode::decode_wire_document;
use decode::{UniqueRawMap, json_unsigned_integer};
#[cfg(test)]
pub(crate) use load::external_ir_open_failure;
pub(crate) use load::{
    IrInputSession, load_external_schema_snapshot, read_external_schema_snapshot_with_policy,
};
#[cfg(test)]
pub(crate) use snapshot::read_external_ir_snapshot;
use snapshot::read_external_ir_snapshot_with_policy;
#[cfg(test)]
use types::BARE_WARNING_PATH_LIMIT;
pub(crate) use types::{
    BareWarningSummary, ExternalIrInputError, ExternalIrProvenance, ExternalIrSnapshot,
};

#[cfg(test)]
mod tests {
    use super::*;
    use jsonschema::draft202012;
    use pyo3_bindgen::SchemaIr;
    use serde_json::Value;
    #[cfg(unix)]
    use std::env;
    use std::io::Cursor;
    #[cfg(unix)]
    use std::process;
    #[cfg(unix)]
    use std::thread;

    const VALID_IR: &[u8] = b"{\"modules\":[]}\n";

    fn envelope(schema: Value) -> Vec<u8> {
        serde_json::to_vec(&serde_json::json!({
            "schema": schema,
            "extensions": {},
        }))
        .unwrap()
    }

    #[test]
    fn bare_decode_is_byte_equivalent_and_authoritative() {
        let raw_bytes = br#"{"modules":[]}
"#
        .to_vec();

        let snapshot = read_external_ir_snapshot(Cursor::new(raw_bytes.clone()), raw_bytes.len())
            .expect("bare IR input should decode");

        assert_eq!(snapshot.raw_bytes, raw_bytes);
        assert_eq!(snapshot.schema, serde_json::from_slice(&raw_bytes).unwrap());
        assert_eq!((snapshot.warnings()).len(), 0);
    }

    #[test]
    fn envelope_and_bare_schema_structs_and_enums_require_schema_shapes() {
        let malformed = [
            r"[[]]",
            r#"{"modules":[["module",false]]}"#,
            r#"{"modules":[{"name":"m","functions":[{"name":"f","kind":"Function","params":[{"name":"p","kind":{"PositionalOnly":null}}]}]}]}"#,
        ];
        for raw in malformed {
            assert!(decode_bare_schema(raw.as_bytes(), false).is_err(), "{raw}");
            let envelope = envelope(serde_json::from_str::<Value>(raw).unwrap_or(Value::Null));
            assert!(decode_wire_document(&envelope, false).is_err(), "{raw}");
        }
    }

    #[test]
    fn bare_unknown_fields_still_warn_after_shape_validation() {
        let input = br#"{"modules":[],"bare_extra":true}"#;
        let decoded = decode_bare_schema(input, false).unwrap();
        assert_eq!(decoded.warning_summary.paths, ["bare_extra"]);
    }

    #[test]
    fn bare_unknown_nested_field_returns_path_qualified_warning() {
        let raw_bytes = br#"{
            "modules": [{
                "name": "mymod",
                "is_package": false,
                "classes": [{
                    "name": "mymod.MyClass",
                    "bare_typo": true
                }]
            }]
        }"#;

        let snapshot = read_external_ir_snapshot(Cursor::new(raw_bytes), raw_bytes.len())
            .expect("bare unknown fields remain compatible");

        assert_eq!(
            snapshot.warnings(),
            ["modules.0.classes.0.bare_typo".to_owned()]
        );
    }

    #[test]
    fn bare_unknown_field_warnings_retain_a_bounded_prefix_and_an_exact_count() {
        let unknown_fields = (0..(BARE_WARNING_PATH_LIMIT + 17))
            .map(|index| format!(r#""bare_{index}":true"#))
            .collect::<Vec<_>>()
            .join(",");
        let raw_bytes = format!(r#"{{"modules":[],{unknown_fields}}}"#);

        let snapshot =
            read_external_ir_snapshot(Cursor::new(raw_bytes.as_bytes()), raw_bytes.len())
                .expect("bare unknown fields beyond the retention cap remain compatible");

        let summary = &snapshot.warning_summary;
        assert_eq!(summary.count, BARE_WARNING_PATH_LIMIT + 17);
        assert_eq!(summary.paths.len(), BARE_WARNING_PATH_LIMIT);
        assert!(summary.truncated);
        assert_eq!(summary.paths[0], "bare_0");
        assert_eq!(snapshot.warnings().len(), BARE_WARNING_PATH_LIMIT);
    }

    #[test]
    fn deny_warnings_stops_bare_input_before_generation() {
        let raw_bytes = br#"{"modules":[],"bare_typo":true}"#;

        let error =
            read_external_ir_snapshot_with_policy(Cursor::new(raw_bytes), raw_bytes.len(), true)
                .expect_err("deny-warnings must reject bare input during decoding");

        assert!(matches!(
            error,
            ExternalIrInputError::BareWarningPolicy { ref path }
                if path == "bare_typo"
        ));
    }

    #[test]
    fn bare_extensions_metadata_does_not_claim_the_envelope() {
        let raw_bytes = br#"{
            "modules": [],
            "extensions": "producer-metadata"
        }"#;

        let snapshot = read_external_ir_snapshot(Cursor::new(raw_bytes), raw_bytes.len())
            .expect("a bare unknown field named extensions remains compatible");

        assert_eq!(snapshot.schema.modules.len(), 0);
        assert_eq!(snapshot.warnings(), ["extensions".to_owned()]);
    }

    fn duplicate_key_error(raw_bytes: &[u8]) -> String {
        let error = read_external_ir_snapshot(Cursor::new(raw_bytes), raw_bytes.len())
            .expect_err("repeated object keys must be rejected");
        assert_eq!(error.code(), "ir_parse_failed");
        assert!(matches!(error, ExternalIrInputError::Parse(_)));
        error.to_string()
    }

    #[test]
    fn envelope_rejects_duplicate_keys_at_every_schema_depth() {
        let class = br#"{"schema":{"modules":[{"name":"m","is_package":false,
            "classes":[{"name":"m.A","name":"m.B"}]}]},"extensions":{}}"#;
        assert!(
            duplicate_key_error(class)
                .contains("duplicate object key at JSON pointer /schema/modules/0/classes/0/name")
        );

        let parameter = br#"{"schema":{"modules":[{"name":"m","is_package":false,
            "functions":[{"name":"m.f","kind":"function","params":[{"name":"a","kind":"positional_or_keyword","name":"b"}]}]}]}}"#;
        assert!(duplicate_key_error(parameter).contains(
            "duplicate object key at JSON pointer /schema/modules/0/functions/0/params/0/name"
        ));

        let schema_root = br#"{"schema":{"modules":[],"modules":[]}}"#;
        assert!(
            duplicate_key_error(schema_root)
                .contains("duplicate object key at JSON pointer /schema/modules")
        );

        let escaped = br#"{"schema":{"modules":[{"a/b~c":1,"a/b~c":2}]}}"#;
        assert!(
            duplicate_key_error(escaped)
                .contains("duplicate object key at JSON pointer /schema/modules/0/a~1b~0c")
        );

        // The parser's nesting limit applies before any key check, in both input forms.
        let deep = format!("{}{{\"k\":1,\"k\":2}}{}", "[".repeat(200), "]".repeat(200));
        for document in [
            format!(r#"{{"schema":{{"modules":{deep}}}}}"#),
            format!(r#"{{"modules":{deep}}}"#),
        ] {
            let error = read_external_ir_snapshot(Cursor::new(document.as_bytes()), document.len())
                .expect_err("over-deep input must be rejected");
            assert_eq!(error.code(), "ir_parse_failed");
            assert!(error.to_string().contains("recursion limit"), "{error}");
        }
    }

    #[test]
    fn bare_form_rejects_duplicate_keys_at_every_depth() {
        let nested = br#"{"modules":[{"name":"m","is_package":false,"is_package":true}]}"#;
        assert!(
            duplicate_key_error(nested)
                .contains("duplicate object key at JSON pointer /modules/0/is_package")
        );

        let ignored = br#"{"modules":[],"producer":{"tag":1,"tag":2}}"#;
        assert!(
            duplicate_key_error(ignored)
                .contains("duplicate object key at JSON pointer /producer/tag")
        );
    }

    #[test]
    fn envelope_extensions_keep_their_namespace_owned_duplicate_handling() {
        let raw_bytes = br#"{"schema":{"modules":[]},
            "extensions":{"vendor.example":{"tag":1,"tag":2}}}"#;

        let snapshot = read_external_ir_snapshot(Cursor::new(raw_bytes), raw_bytes.len())
            .expect("foreign extension payloads are opaque to schema decoding");

        assert_eq!(snapshot.schema.modules.len(), 0);
        assert!(snapshot.accepted_envelope);
    }

    #[test]
    fn envelope_rejects_unknown_fields_inside_schema() {
        let schema = serde_json::json!({
            "modules": [{
                "name": "mymod",
                "is_package": false,
                "envelope_typo": true
            }]
        });
        let raw_bytes = envelope(schema);

        let error = read_external_ir_snapshot(Cursor::new(raw_bytes), usize::MAX)
            .expect_err("envelope must reject unknown schema fields");

        assert_eq!(error.code(), "ir_unknown_field");
        assert!(matches!(
            error,
            ExternalIrInputError::UnknownField { path }
                if path == "schema.modules.0.envelope_typo"
        ));
    }

    #[test]
    fn envelope_accepts_arbitrary_extension_values() {
        let raw_bytes = serde_json::to_vec(&serde_json::json!({
            "schema": {"modules": []},
            "extensions": {
                "producer": {
                    "nested": [null, true, {"unknown": "is allowed here"}]
                }
            }
        }))
        .unwrap();

        let snapshot = read_external_ir_snapshot(Cursor::new(raw_bytes), usize::MAX)
            .expect("extension values are intentionally unconstrained");

        assert_eq!(snapshot.schema.modules.len(), 0);
        assert_eq!((snapshot.warnings()).len(), 0);
    }

    #[test]
    fn envelope_and_bare_decode_to_equal_schemas() {
        let bare = serde_json::json!({
            "modules": [{"name": "mymod", "is_package": false}]
        });
        let bare_bytes = serde_json::to_vec(&bare).unwrap();
        let envelope_bytes = envelope(bare);

        let bare_snapshot = read_external_ir_snapshot(Cursor::new(bare_bytes), usize::MAX).unwrap();
        let envelope_snapshot =
            read_external_ir_snapshot(Cursor::new(envelope_bytes), usize::MAX).unwrap();

        assert_eq!(bare_snapshot.schema, envelope_snapshot.schema);
    }

    #[derive(Debug, serde::Deserialize)]
    #[serde(rename_all = "snake_case")]
    enum GenerationExpectation {
        Accepted,
        TypedCodegenError,
        NotReached,
    }

    #[derive(Debug, serde::Deserialize)]
    struct ExternalIrConformanceCase {
        name: String,
        raw: String,
        schema_valid: bool,
        cli_accepts: bool,
        cli_error_code: Option<String>,
        dto_accepts: bool,
        schema_dto_accepts: bool,
        generation_expectation: GenerationExpectation,
        warning_paths: Vec<String>,
    }

    #[test]
    fn external_ir_hand_authored_corpus_cross_checks_schema_cli_and_dto() {
        let checked_schema: Value = serde_json::from_str(include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../schemas/schema_ir.json"
        )))
        .expect("checked external IR schema is JSON");
        let validator = draft202012::new(&checked_schema)
            .expect("checked external IR schema should compile independently");
        let cases: Vec<ExternalIrConformanceCase> = serde_json::from_str(include_str!(
            "../tests/fixtures/external_ir_conformance.json"
        ))
        .expect("external IR conformance fixture is JSON");
        assert!(
            cases.len() >= 8,
            "the conformance corpus should cover envelope, bare, and DTO boundaries"
        );
        assert!(
            cases.iter().any(|case| {
                case.cli_accepts
                    && matches!(
                        &case.generation_expectation,
                        GenerationExpectation::TypedCodegenError
                    )
            }),
            "the conformance corpus must exercise a CLI-accepted semantic generation rejection"
        );

        for case in cases {
            let raw_value: Value = serde_json::from_str(&case.raw)
                .unwrap_or_else(|error| panic!("{} is not valid JSON: {error}", case.name));
            assert_eq!(
                validator.is_valid(&raw_value),
                case.schema_valid,
                "checked schema result differs for {}",
                case.name
            );

            let cli_result =
                read_external_ir_snapshot(Cursor::new(case.raw.as_bytes()), case.raw.len());
            let decoded_schema = match (case.cli_accepts, case.cli_error_code.as_deref()) {
                (true, None) => {
                    let snapshot = cli_result
                        .unwrap_or_else(|error| panic!("{} should decode: {error}", case.name));
                    assert_eq!(snapshot.raw_bytes, case.raw.as_bytes(), "{}", case.name);
                    assert_eq!(snapshot.warnings(), case.warning_paths, "{}", case.name);
                    Some(snapshot.schema)
                }
                (false, Some(expected_code)) => {
                    let error = cli_result
                        .expect_err("a rejected corpus case must fail in the CLI decoder");
                    assert_eq!(error.code(), expected_code, "{}", case.name);
                    assert!(case.warning_paths.is_empty(), "{}", case.name);
                    None
                }
                (true, Some(_)) | (false, None) => {
                    panic!("{} has an inconsistent CLI expectation", case.name)
                }
            };

            // Envelope documents wrap `schema`; bare documents are bare SchemaIr values.
            // Keep this full-document DTO result distinct from the inner schema payload below.
            let dto_result = serde_json::from_str::<SchemaIr>(&case.raw);
            assert_eq!(
                dto_result.is_ok(),
                case.dto_accepts,
                "public SchemaIr DTO result differs for {}",
                case.name
            );

            let schema_dto_result = raw_value.get("schema").map_or_else(
                || serde_json::from_str::<SchemaIr>(&case.raw),
                |schema| serde_json::from_value::<SchemaIr>(schema.clone()),
            );
            assert_eq!(
                schema_dto_result.is_ok(),
                case.schema_dto_accepts,
                "inner SchemaIr DTO result differs for {}",
                case.name
            );

            match (decoded_schema, case.generation_expectation) {
                (Some(schema), GenerationExpectation::Accepted) => {
                    let generation_result = pyo3_bindgen::Codegen::default()
                        .modules_from_ir(schema)
                        .expect("CLI-accepted SchemaIr must register with Codegen")
                        .generate();
                    assert!(
                        generation_result.is_ok(),
                        "CLI-accepted semantically valid SchemaIr must generate for {}: {:?}",
                        case.name,
                        generation_result
                    );
                }
                (Some(schema), GenerationExpectation::TypedCodegenError) => {
                    let error = pyo3_bindgen::Codegen::default()
                        .modules_from_ir(schema)
                        .expect("CLI-accepted SchemaIr must register with Codegen")
                        .generate()
                        .expect_err("the semantic-invalid case must fail at terminal generation");
                    assert!(
                        matches!(
                            &error,
                            pyo3_bindgen::PyBindgenError::CodegenError(message)
                                if message.contains("does not resolve to a class in external IR")
                        ),
                        "semantic-invalid case must preserve the typed CodegenError: {error:?}"
                    );
                }
                (None, GenerationExpectation::NotReached) => {}
                (Some(_), GenerationExpectation::NotReached)
                | (
                    None,
                    GenerationExpectation::Accepted | GenerationExpectation::TypedCodegenError,
                ) => {
                    panic!("{} has an inconsistent generation expectation", case.name)
                }
            }
        }
    }

    #[test]
    fn external_ir_snapshot_accepts_input_at_exact_limit() {
        let snapshot = read_external_ir_snapshot(Cursor::new(VALID_IR), VALID_IR.len())
            .expect("input at the configured limit should succeed");

        assert_eq!(snapshot.raw_bytes, VALID_IR);
        assert_eq!(snapshot.byte_limit, VALID_IR.len());
    }

    #[test]
    fn external_ir_snapshot_rejects_input_over_limit_with_typed_error() {
        let limit = VALID_IR.len();
        let oversized = [VALID_IR, b" "].concat();

        let error = read_external_ir_snapshot(Cursor::new(oversized), limit)
            .expect_err("input over the configured limit should fail");

        assert!(matches!(
            error,
            ExternalIrInputError::TooLarge { limit: error_limit } if error_limit == limit
        ));
    }

    #[test]
    fn external_ir_snapshot_hash_is_exact_lowercase_sha256() {
        let snapshot = read_external_ir_snapshot(Cursor::new(VALID_IR), VALID_IR.len()).unwrap();

        assert_eq!(
            snapshot.sha256,
            "sha256:4489b472b977b07cbc2d63195abc8d4842e592bdeeac2aadb2ddf59805a19ce0"
        );
    }

    #[test]
    fn external_ir_snapshot_parses_and_hashes_the_retained_owned_bytes() {
        let raw_bytes = VALID_IR.to_vec();
        let snapshot =
            read_external_ir_snapshot(Cursor::new(raw_bytes.clone()), raw_bytes.len()).unwrap();

        assert_eq!(snapshot.raw_bytes, raw_bytes);
        assert_eq!(
            snapshot.schema,
            serde_json::from_slice(&snapshot.raw_bytes).unwrap()
        );
        assert_eq!(snapshot.sha256.len(), "sha256:".len() + 64);
        assert!(
            snapshot.sha256[7..]
                .bytes()
                .all(|byte| byte.is_ascii_hexdigit())
        );
        assert_eq!(
            snapshot.sha256,
            "sha256:4489b472b977b07cbc2d63195abc8d4842e592bdeeac2aadb2ddf59805a19ce0"
        );
    }

    #[cfg(unix)]
    #[test]
    fn same_inode_rewrites_during_and_after_read_cannot_change_captured_bytes() {
        use std::fs::{self, File, OpenOptions};
        use std::io::{self, Read, Write};
        use std::os::unix::fs::MetadataExt;
        use std::path::PathBuf;

        struct RewriteDuringRead {
            file: File,
            path: PathBuf,
            replacement: &'static [u8],
            first_chunk: usize,
            rewritten: bool,
        }

        impl Read for RewriteDuringRead {
            fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
                if !self.rewritten {
                    let count = self.first_chunk.min(buffer.len());
                    let read = self.file.read(&mut buffer[..count])?;
                    let mut replacement = OpenOptions::new()
                        .write(true)
                        .truncate(true)
                        .open(&self.path)?;
                    replacement.write_all(self.replacement)?;
                    replacement.sync_all()?;
                    self.rewritten = true;
                    return Ok(read);
                }
                self.file.read(buffer)
            }
        }

        let path = env::temp_dir().join(format!(
            "pyo3_bindgen_same_inode_snapshot_{}_{}",
            process::id(),
            thread::current().name().unwrap_or("unnamed")
        ));
        let original = b"{\"modules\":[],\"padding\":\"old\"}\n";
        let during_rewrite = b"{\"modules\":[],\"padding\":\"new\"}\n";
        let after_rewrite = b"{\"modules\":[],\"padding\":\"end\"}\n";
        fs::write(&path, original).unwrap();
        let inode = fs::metadata(&path).unwrap().ino();
        let first_chunk = original
            .iter()
            .position(|byte| *byte == b'o')
            .expect("fixture contains the old value");

        let snapshot = read_external_ir_snapshot(
            RewriteDuringRead {
                file: File::open(&path).unwrap(),
                path: path.clone(),
                replacement: during_rewrite,
                first_chunk,
                rewritten: false,
            },
            original.len(),
        )
        .unwrap();

        assert_eq!(fs::metadata(&path).unwrap().ino(), inode);
        assert_eq!(snapshot.raw_bytes, during_rewrite);
        assert_eq!(
            snapshot.sha256,
            "sha256:795a690c6b0321f6c0bb75e4b23326eb248eab51110b128477792e4bed6bb971"
        );

        fs::write(&path, after_rewrite).unwrap();
        assert_eq!(fs::metadata(&path).unwrap().ino(), inode);
        assert_eq!(snapshot.raw_bytes, during_rewrite);
        assert_eq!(snapshot.schema.modules.len(), 0);
        let _ = fs::remove_file(path);
    }
}
