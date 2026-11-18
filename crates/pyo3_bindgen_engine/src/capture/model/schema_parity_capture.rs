//! Capture-manifest parity; `SchemaIr` and acquisition options have their own wire suites.
use super::*;
use crate::resource::BudgetTracker;
use crate::schema_parity_support::{config as config_fixture, schema as schema_support};
use crate::syntax::capture::Projection;
use serde_json::Value;

fn losses() -> Vec<CaptureLoss> {
    let reasons = [
        CaptureLossReason::MissingObservation,
        CaptureLossReason::SignatureUnavailable,
        CaptureLossReason::ParameterRewritten,
        CaptureLossReason::AsyncSemantics,
        CaptureLossReason::AnnotationUnavailable,
        CaptureLossReason::AnnotationNotRepresentable,
        CaptureLossReason::AnnotationContextChanged,
        CaptureLossReason::FlagEnum,
        CaptureLossReason::GetterUnavailable,
        CaptureLossReason::MissingBase,
        CaptureLossReason::TypeVariableSemantics,
        CaptureLossReason::NestedOwnership,
        CaptureLossReason::OwnershipUnavailable,
        CaptureLossReason::Overloads,
        CaptureLossReason::OverloadsUnavailable,
        CaptureLossReason::OverloadsUnreadable,
        CaptureLossReason::MissingImport,
        CaptureLossReason::MissingPrelude,
        CaptureLossReason::AcquisitionDiagnostic,
    ];
    let positions = [
        CapturePosition::Definition,
        CapturePosition::Parameter(0),
        CapturePosition::Return,
        CapturePosition::Getter,
        CapturePosition::Setter,
        CapturePosition::Base("parity.Base".into()),
        CapturePosition::Import("parity.Import".into()),
        CapturePosition::Prelude,
        CapturePosition::Diagnostic("parity".into()),
    ];
    reasons
        .into_iter()
        .enumerate()
        .map(|(index, reason)| CaptureLoss {
            symbol: "parity".into(),
            position: exhaustive_position(positions[index % positions.len()].clone()),
            reason: exhaustive_reason(reason),
        })
        .collect()
}

fn manifest(implementation: &'static str) -> CaptureManifest {
    CaptureManifest {
        generator_version: "0.6.0",
        effective_features: vec![
            "numpy",
            "num-complex",
            "limited-api",
            "pypy",
            "graalpy",
            "free-threaded",
            "python>=3.8",
            "python>=3.9",
            "python>=3.10",
            "python>=3.11",
            "python>=3.12",
            "python>=3.13",
            "python>=3.14",
        ],
        runtime: CaptureRuntime {
            implementation,
            version: (3, 12, 0),
            suffix: Some("a1".into()),
            free_threaded_build: true,
        },
        packages: vec![CapturePackage {
            distribution: "parity".into(),
            version: Some("1.0".into()),
        }],
        options: CapturePolicy {
            acquisition: config_fixture::config(),
            allow_partial: true,
        },
        schema: SchemaIdentity {
            algorithm: "pyo3_bindgen.schema_ir.serde_json",
            sha256: "0".repeat(64),
            bytes: 1,
        },
        assessment: CaptureAssessment {
            discovery: CaptureDiscovery {
                complete: false,
                observations: vec![CaptureObservation {
                    code: "parity".into(),
                    path: Some("parity".into()),
                    owner: Some("parity".into()),
                    occurrences: 1,
                }],
            },
            losses: losses(),
        },
        provenance: BTreeMap::from([("consumer".into(), "parity".into())]),
    }
}

fn document(implementation: &'static str) -> Value {
    let manifest = manifest(implementation);
    // Exercise the real function-local envelope DTO, then serialize an exhaustive typed
    // manifest with all build-feature spellings instead of this binary's feature subset.
    let projection = Projection {
        schema: SchemaIr { modules: vec![] },
        losses: manifest.assessment.losses.clone(),
        discovery: manifest.assessment.discovery.clone(),
        overloads: None,
        async_callables: None,
        nested_owners: None,
    };
    let budget = BudgetTracker::new(crate::GenerationBudget::default());
    let output = super::super::wire::finish(
        projection,
        config_fixture::config(),
        CaptureOptions {
            allow_partial: true,
            max_bytes: 1_000_000,
            distributions: vec!["parity".into()],
            provenance: manifest.provenance.clone(),
        },
        manifest.runtime.clone(),
        manifest.packages.clone(),
        &budget,
        &BTreeMap::new(),
    )
    .unwrap();
    let mut value: Value = serde_json::from_str(output.artifact().contents()).unwrap();
    value["extensions"]["pyo3_bindgen.capture"] = serde_json::to_value(manifest).unwrap();
    value
}

#[test]
fn capture_wire_parity() {
    let documents = [document("cpython"), document("pypy"), document("graalpy")];
    schema_support::check(
        include_str!("../../../../../schemas/capture.json"),
        &documents,
        "/$defs/manifest",
        &[],
    );
}

fn exhaustive_reason(reason: CaptureLossReason) -> CaptureLossReason {
    match reason {
        CaptureLossReason::MissingObservation
        | CaptureLossReason::SignatureUnavailable
        | CaptureLossReason::ParameterRewritten
        | CaptureLossReason::AsyncSemantics
        | CaptureLossReason::AnnotationUnavailable
        | CaptureLossReason::AnnotationNotRepresentable
        | CaptureLossReason::AnnotationContextChanged
        | CaptureLossReason::FlagEnum
        | CaptureLossReason::GetterUnavailable
        | CaptureLossReason::MissingBase
        | CaptureLossReason::TypeVariableSemantics
        | CaptureLossReason::NestedOwnership
        | CaptureLossReason::OwnershipUnavailable
        | CaptureLossReason::Overloads
        | CaptureLossReason::OverloadsUnavailable
        | CaptureLossReason::OverloadsUnreadable
        | CaptureLossReason::MissingImport
        | CaptureLossReason::MissingPrelude
        | CaptureLossReason::AcquisitionDiagnostic => reason,
    }
}

fn exhaustive_position(position: CapturePosition) -> CapturePosition {
    match position {
        CapturePosition::Definition
        | CapturePosition::Return
        | CapturePosition::Getter
        | CapturePosition::Setter
        | CapturePosition::Prelude => position,
        CapturePosition::Parameter(ordinal) => CapturePosition::Parameter(ordinal),
        CapturePosition::Base(path) => CapturePosition::Base(path),
        CapturePosition::Import(path) => CapturePosition::Import(path),
        CapturePosition::Diagnostic(code) => CapturePosition::Diagnostic(code),
    }
}
