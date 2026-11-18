use crate::{
    StubDiagnostic, StubOptions, StubOutput, StubTargetProfile, bounded_consumer, produce_stubs,
};
use std::fs;

fn produce(source: &str) -> StubOutput {
    let root = bounded_consumer::OwnedTempDir::allocate("guard_stages").expect("temporary root");
    fs::write(root.path().join("sample.pyi"), source).expect("write stub");
    produce_stubs(
        StubOptions::new(StubTargetProfile::try_new(3, 12, "linux").expect("valid target"))
            .with_source_root(root.path())
            .with_module_name("sample")
            .allow_partial(true),
    )
    .expect("partial stub output")
}

#[test]
fn unknown_atoms_and_boolean_operands_never_guess_a_branch() {
    for guard in [
        "UNKNOWN",
        "other.TYPE_CHECKING",
        "1",
        "False and UNKNOWN",
        "True or UNKNOWN",
        "True and UNKNOWN",
        "False or UNKNOWN",
        "(UNKNOWN)",
        "sys.platform in ('linux',)",
        "'linux' == sys.platform",
    ] {
        let output = produce(&format!(
            "if {guard}:\n    def chosen() -> int: ...\nelse:\n    def chosen() -> str: ...\n"
        ));
        assert!(!output.complete(), "{guard}");
        assert!(output.schema().modules[0].functions.is_empty(), "{guard}");
        let codes: Vec<_> = output
            .diagnostics()
            .iter()
            .map(StubDiagnostic::code)
            .collect();
        assert_eq!(codes, ["unknown_condition"], "{guard}");
    }
}

#[test]
fn alternatives_stop_at_the_first_selected_or_unknown_guard() {
    for (first, second, third, expected, complete) in [
        ("True", "True", "UNKNOWN", Some("int"), true),
        ("False", "True", "UNKNOWN", Some("str"), true),
        ("False", "False", "True", Some("bytes"), true),
        ("False", "False", "False", None, true),
        ("False", "UNKNOWN", "True", None, false),
    ] {
        let output = produce(&format!(
            "if {first}:\n    def chosen() -> int: ...\nelif {second}:\n    def chosen() -> str: ...\nelif {third}:\n    def chosen() -> bytes: ...\n"
        ));
        let returns: Vec<_> = output.schema().modules[0]
            .functions
            .iter()
            .map(|function| function.return_type.as_str())
            .collect();
        assert_eq!(returns, expected.into_iter().collect::<Vec<_>>());
        assert_eq!(output.complete(), complete);
    }
}
