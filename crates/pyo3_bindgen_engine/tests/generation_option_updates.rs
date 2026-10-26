#![allow(clippy::unwrap_used)]
use pyo3_bindgen_engine::{Codegen, Config, GenerationOptions};

type GenerationOptionUpdate = (&'static str, fn(GenerationOptions) -> GenerationOptions);

#[derive(Clone, Copy)]
enum FinalOptionMode {
    ResetToDefault,
    PreserveLateRequest,
}

fn generate_with_late_option(
    enable: fn(GenerationOptions) -> GenerationOptions,
    final_mode: FinalOptionMode,
) -> pyo3_bindgen_engine::PyBindgenResult<pyo3_bindgen_engine::GeneratedArtifact> {
    let codegen = Codegen::new(Config {
        generate_dependencies: false,
        ..Config::default()
    })
    .module_from_str("value = 1", "late_option_update")?
    .with_generation_options(enable(GenerationOptions::new()));
    let codegen = match final_mode {
        FinalOptionMode::ResetToDefault => {
            codegen.with_generation_options(GenerationOptions::new())
        }
        FinalOptionMode::PreserveLateRequest => codegen,
    };
    codegen.generate_artifact_with_report()
}

fn generate_default() -> pyo3_bindgen_engine::GeneratedArtifact {
    Codegen::new(Config {
        generate_dependencies: false,
        ..Config::default()
    })
    .module_from_str("value = 1", "late_option_update")
    .unwrap()
    .generate_artifact_with_report()
    .unwrap()
}

#[test]
fn disabled_final_enum_options_clear_transient_late_requests() {
    let options: [GenerationOptionUpdate; 3] = [
        ("enum_alias_identity", |options| {
            options.with_enum_alias_identity(true)
        }),
        ("flag_enum_values", |options| {
            options.with_flag_enum_values(true)
        }),
        ("open_enum_values", |options| {
            options.with_open_enum_values(true)
        }),
    ];
    let baseline = generate_default();

    for (name, enable) in options {
        let generated = generate_with_late_option(enable, FinalOptionMode::ResetToDefault)
            .unwrap_or_else(|error| panic!("final disabled {name} option must succeed: {error}"));
        assert_eq!(
            generated.artifact.bytes(),
            baseline.artifact.bytes(),
            "{name}"
        );
        assert_eq!(
            generated.report.operation_id, baseline.report.operation_id,
            "{name}"
        );
    }
}

#[test]
fn final_late_enum_requests_still_fail() {
    let options: [GenerationOptionUpdate; 3] = [
        ("enum_alias_identity", |options| {
            options.with_enum_alias_identity(true)
        }),
        ("flag_enum_values", |options| {
            options.with_flag_enum_values(true)
        }),
        ("open_enum_values", |options| {
            options.with_open_enum_values(true)
        }),
    ];

    for (name, enable) in options {
        let Err(error) = generate_with_late_option(enable, FinalOptionMode::PreserveLateRequest)
        else {
            panic!("final late {name} request must fail after acquisition");
        };
        let detail = match name {
            "enum_alias_identity" => {
                "enum alias identity observations must be enabled before source registration"
            }
            "flag_enum_values" | "open_enum_values" => {
                "live enum value observations must be enabled before source registration"
            }
            _ => unreachable!("option names come from the three-entry table above"),
        };
        assert!(
            error.to_string().contains(detail),
            "unexpected error for {name}: {error}"
        );
    }
}

#[test]
fn nested_class_timing_remains_sticky_after_disable() {
    let result = Codegen::new(Config {
        generate_dependencies: false,
        ..Config::default()
    })
    .module_from_str("value = 1", "late_nested_request")
    .unwrap()
    .with_generation_options(GenerationOptions::new().with_nested_classes(true))
    .with_generation_options(GenerationOptions::new())
    .generate_artifact_with_report();
    let Err(error) = result else {
        panic!("nested class acquisition remains sticky once requested late");
    };

    assert!(
        error
            .to_string()
            .contains("nested classes must be enabled before source registration"),
        "unexpected error: {error}"
    );
}
