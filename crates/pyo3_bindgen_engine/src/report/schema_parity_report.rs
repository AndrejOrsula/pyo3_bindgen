//! The report root remains extensible; typed report fields and nested records have exact parity.
use super::{
    DiagnosticSeverity, EnumAliasReport, EnumReport, EnumVariantReport, GeneratedCounts,
    GenerationDiagnostic, GenerationReport, GenerationReportDocument, GeneratorMetadata,
    ModuleReport, OutputMetadata, PythonMetadata,
};
use crate::schema_parity_support::schema as schema_support;
use serde_json::{Value, json};
use std::collections::BTreeMap;

fn report() -> GenerationReport {
    GenerationReport {
        operation_id: Some("unavailable".into()),
        complete: true,
        generator: GeneratorMetadata {
            name: "pyo3_bindgen".into(),
            version: "0.6.0".into(),
            pyo3_version: Some("0.30.1".into()),
        },
        python: Some(PythonMetadata {
            implementation: "CPython".into(),
            version: "3.12".into(),
            executable: Some("python3".into()),
        }),
        modules: vec![ModuleReport {
            name: "parity".into(),
            input_kind: "external_ir".into(),
            input_hash: "input".into(),
            source_hash: Some("source".into()),
            enums: vec![EnumReport {
                name: "Enum".into(),
                kind: "Enum".into(),
                variants: vec![EnumVariantReport {
                    python_name: "A".into(),
                    rust_name: "A".into(),
                    value_repr: "1".into(),
                }],
                aliases: vec![EnumAliasReport {
                    python_name: "B".into(),
                    rust_name: "B".into(),
                    target_python_name: "A".into(),
                    target_rust_name: "A".into(),
                    value_repr: "1".into(),
                }],
            }],
            counts: GeneratedCounts {
                imports: 1,
                submodules: 1,
                enums: 1,
                classes: 1,
                type_vars: 1,
                functions: 1,
                properties: 1,
            },
        }],
        diagnostics: [
            DiagnosticSeverity::Info,
            DiagnosticSeverity::Warning,
            DiagnosticSeverity::Error,
        ]
        .into_iter()
        .map(|severity| GenerationDiagnostic {
            code: match severity {
                DiagnosticSeverity::Info => "info",
                DiagnosticSeverity::Warning => "warning",
                DiagnosticSeverity::Error => "error",
            }
            .into(),
            severity,
            path: Some("parity".into()),
            message: "diagnostic".into(),
        })
        .collect(),
        outputs: vec![OutputMetadata {
            kind: "rust".into(),
            path: Some("bindings.rs".into()),
            hash: "fnv1a64:0000000000000000".into(),
            bytes: 1,
        }],
    }
}

#[test]
fn generation_report_wire_parity() {
    let full = report();
    let mut absent = full.clone();
    absent.python = None;
    let documents = [
        serde_json::to_value(&full).unwrap(),
        serde_json::to_value(absent).unwrap(),
    ];
    schema_support::check(
        include_str!("../../../../schemas/generation_report.json"),
        &documents,
        "",
        &[("", &["operation_id", "complete"])],
    );
    let schema: Value =
        serde_json::from_str(include_str!("../../../../schemas/generation_report.json")).unwrap();
    assert_eq!(
        schema["additionalProperties"], true,
        "root extensions remain allowed"
    );
    let extended = GenerationReportDocument {
        report: full,
        extensions: BTreeMap::from([("consumer".into(), json!({"version": 1}))]),
    };
    schema_support::assert_valid(&schema, &serde_json::to_value(extended).unwrap());
}
