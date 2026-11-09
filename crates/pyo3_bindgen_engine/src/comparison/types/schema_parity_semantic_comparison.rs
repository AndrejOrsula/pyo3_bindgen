//! Comparison wire parity through the actual renderer, whose envelope DTO is function-local.
use super::*;
use crate::schema_parity_support::schema as schema_support;

fn identity(status: &str) -> InputIdentity {
    InputIdentity {
        operation_id: "op:fnv1a64:0000000000000000".into(),
        rust_sha256: "0".repeat(64),
        producer_status: status.into(),
    }
}

fn change(category: &'static str, impact: Impact) -> Change {
    let detail = match impact {
        Impact::None => "none",
        Impact::Compatible => "compatible",
        Impact::Review => "review",
        Impact::Breaking => "breaking",
    };
    Change {
        path: "parity".into(),
        category,
        detail: detail.into(),
        rust: impact,
        python: impact,
        before: Value::Null,
        after: Value::Bool(true),
    }
}

fn comparison(status: &str) -> Comparison {
    let categories = [
        "generation_observation",
        "signature",
        "value_or_enum",
        "availability",
        "type_or_layout",
        "documentation",
        "type_alias",
        "export",
        "removal",
        "addition",
        "precision_loss",
        "precision_gain",
        "rename",
        "calling_requirements",
        "builder_requirement",
        "default_presence",
        "required_argument_added",
        "optional_argument_added",
        "argument_removed",
        "builder_surface",
        "wrapper_inheritance",
        "enum_semantics",
        "property_access",
    ];
    let changes = categories
        .into_iter()
        .flat_map(|category| {
            [
                Impact::None,
                Impact::Compatible,
                Impact::Review,
                Impact::Breaking,
            ]
            .into_iter()
            .map(move |impact| change(category, impact))
        })
        .collect();
    Comparison {
        old: identity(status),
        new: identity(status),
        changes,
        max_output_bytes: usize::MAX,
    }
}

fn document(comparison: &Comparison, policy: FailurePolicy) -> Value {
    match policy {
        FailurePolicy::Breaking
        | FailurePolicy::Review
        | FailurePolicy::Any
        | FailurePolicy::None => {}
    }
    serde_json::from_str(comparison.json(policy).unwrap().contents()).unwrap()
}

#[test]
fn semantic_comparison_wire_parity() {
    let documents: Vec<_> = [
        "not_supplied",
        "absent",
        "invalid",
        "schema_mismatch",
        "recognized",
    ]
    .into_iter()
    .flat_map(|status| {
        let comparison = comparison(status);
        [
            FailurePolicy::Breaking,
            FailurePolicy::Review,
            FailurePolicy::Any,
            FailurePolicy::None,
        ]
        .into_iter()
        .map(move |policy| document(&comparison, policy))
    })
    .collect();
    let schema: Value = serde_json::from_str(include_str!(
        "../../../../../schemas/semantic_comparison.json"
    ))
    .expect("checked semantic comparison schema");
    for document in &documents {
        schema_support::assert_valid(&schema, document);
    }
    let mut branch = schema["oneOf"][0].clone();
    branch["$defs"] = schema["$defs"].clone();
    let branch_json = serde_json::to_string(&branch).expect("branch schema should serialize");
    schema_support::check(&branch_json, &documents, "/$defs/identity", &[]);
}
