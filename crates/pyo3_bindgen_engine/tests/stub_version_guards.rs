#![allow(clippy::unwrap_used)]
#![cfg(feature = "stubs")]

//! `sys.version_info` guards follow Python tuple ordering over the five-component runtime
//! value, of which a target profile knows only the first two components.

use pyo3::prelude::*;
use pyo3::types::PyDict;
use pyo3_bindgen_engine::{
    Codegen, StubFailure, StubOptions, StubOutput, StubTargetProfile, produce_stubs,
};
use std::ffi::CString;
use std::fmt::Write as _;
use std::process::Command;
use std::{env, fs};

#[path = "../test_support/bounded_consumer.rs"]
mod bounded_consumer;

const OPERATORS: [&str; 6] = ["<", "<=", "==", "!=", ">", ">="];

fn produce(
    name: &str,
    source: &str,
    (major, minor): (u8, u8),
    partial: bool,
) -> Result<StubOutput, StubFailure> {
    let temp = bounded_consumer::OwnedTempDir::allocate("stub_version_guards").unwrap();
    fs::write(temp.path().join(format!("{name}.pyi")), source).unwrap();
    produce_stubs(
        StubOptions::new(StubTargetProfile::try_new(major, minor, "linux").unwrap())
            .with_source_root(temp.path())
            .with_module_name(name)
            .allow_partial(partial),
    )
}

/// One `case_N` function per guard: `int` in the true branch, `str` in the false branch.
fn guard_stub(guards: &[String]) -> String {
    let mut source = String::new();
    for (index, guard) in guards.iter().enumerate() {
        writeln!(
            source,
            "if {guard}:\n    def case_{index}() -> int: ...\nelse:\n    def case_{index}() -> str: ..."
        )
        .unwrap();
    }
    source
}

fn selected(guards: &[String], target: (u8, u8)) -> Vec<bool> {
    let output = produce("guards", &guard_stub(guards), target, false).unwrap();
    assert!(output.complete(), "{:?}", output.diagnostics());
    let module = output
        .schema()
        .modules
        .iter()
        .find(|module| module.name == "guards")
        .unwrap();
    (0..guards.len())
        .map(|index| {
            let name = format!("guards.case_{index}");
            let function = module
                .functions
                .iter()
                .find(|function| function.name == name)
                .unwrap_or_else(|| panic!("{} has no branch", guards[index]));
            match function.return_type.as_str() {
                "int" => true,
                "str" => false,
                other => panic!("{} selected {other}", guards[index]),
            }
        })
        .collect()
}

fn python_truth(expression: &str, setup: &str) -> bool {
    Python::initialize();
    Python::attach(|py| {
        let scope = PyDict::new(py);
        py.run(&CString::new(setup).unwrap(), Some(&scope), None)
            .unwrap();
        py.eval(&CString::new(expression).unwrap(), Some(&scope), None)
            .unwrap()
            .extract()
            .unwrap()
    })
}

fn assert_undecided(name: &str, source: &str, target: (u8, u8)) {
    assert!(
        matches!(
            produce(name, source, target, false),
            Err(StubFailure::Incomplete(_))
        ),
        "strict mode accepted {source}"
    );
    let partial = produce(name, source, target, true).unwrap();
    assert!(!partial.complete(), "{source} claimed complete");
    assert!(
        partial
            .diagnostics()
            .iter()
            .any(|item| item.code() == "unknown_condition"),
        "{source}: {:?}",
        partial.diagnostics()
    );
    let module = partial
        .schema()
        .modules
        .iter()
        .find(|module| module.name == name)
        .unwrap();
    assert!(
        module.functions.is_empty(),
        "{source} guessed a branch: {:?}",
        module.functions
    );
}

#[test]
fn equal_prefix_comparisons_treat_the_runtime_tuple_as_longer() {
    let guards: Vec<String> = [
        "sys.version_info > (3, 10)",
        "sys.version_info >= (3, 10)",
        "sys.version_info != (3, 10)",
        "sys.version_info < (3, 10)",
        "sys.version_info <= (3, 10)",
        "sys.version_info == (3, 10)",
        "sys.version_info > (3,)",
        "sys.version_info >= (3,)",
        "sys.version_info != (3,)",
        "sys.version_info < (3,)",
        "sys.version_info <= (3,)",
        "sys.version_info == (3,)",
    ]
    .map(String::from)
    .to_vec();
    let expected = [
        true, true, true, false, false, false, true, true, true, false, false, false,
    ];
    assert_eq!(selected(&guards, (3, 10)), expected);
}

#[test]
fn every_operator_matches_python_for_a_target_shaped_tuple() {
    let tuples = [
        "()",
        "(2,)",
        "(3,)",
        "(4,)",
        "(2, 7)",
        "(3, 0)",
        "(3, 9)",
        "(3, 10)",
        "(3, 11)",
        "(4, 0)",
        "(3, 10,)",
        "(3, 300)",
        "(2, 7, 18)",
        "(3, 9, 1)",
        "(3, 11, 0)",
        "(4, 0, 0, 'final', 0)",
    ];
    for (major, minor) in [(3, 9), (3, 10), (3, 11)] {
        let mut guards = Vec::new();
        let mut expected = Vec::new();
        for tuple in tuples {
            for operator in OPERATORS {
                // The prefix alone cannot decide a three-part tuple that matches the target.
                if tuple.starts_with(&format!("({major}, {minor}, ")) {
                    continue;
                }
                guards.push(format!("sys.version_info {operator} {tuple}"));
                expected.push(python_truth(
                    &format!("(({major}, {minor}, 5, 'final', 0)) {operator} {tuple}"),
                    "",
                ));
            }
        }
        assert_eq!(
            selected(&guards, (major, minor)),
            expected,
            "{major}.{minor}"
        );
    }
}

#[test]
fn every_operator_matches_the_real_sys_version_info() {
    Python::initialize();
    let (major, minor) = Python::attach(|py| {
        let version = py.version_info();
        (version.major, version.minor)
    });
    let tuples = [
        format!("({major},)"),
        format!("({major}, {minor})"),
        format!("({major}, {})", minor + 1),
        format!("({major}, {})", minor - 1),
        format!("({},)", major + 1),
    ];
    let guards: Vec<String> = tuples
        .iter()
        .flat_map(|tuple| {
            OPERATORS
                .iter()
                .map(move |operator| format!("sys.version_info {operator} {tuple}"))
        })
        .collect();
    let expected: Vec<bool> = guards
        .iter()
        .map(|guard| python_truth(guard, "import sys"))
        .collect();
    assert_eq!(selected(&guards, (major, minor)), expected);
}

#[test]
fn boolean_combinations_use_the_corrected_comparison() {
    let guards: Vec<String> = [
        "sys.version_info > (3, 10) and sys.platform == 'linux'",
        "sys.version_info <= (3, 10) or sys.platform == 'win32'",
        "not sys.version_info == (3, 10)",
        "(sys.version_info != (3, 10)) and not sys.version_info < (3, 10)",
    ]
    .map(String::from)
    .to_vec();
    assert_eq!(selected(&guards, (3, 10)), [true, false, true, true]);
}

#[test]
fn platform_ordering_at_an_equal_string_matches_python() {
    let guards: Vec<String> = OPERATORS
        .iter()
        .map(|operator| format!("sys.platform {operator} 'linux'"))
        .collect();
    let expected: Vec<bool> = OPERATORS
        .iter()
        .map(|operator| python_truth(&format!("'linux' {operator} 'linux'"), ""))
        .collect();
    assert_eq!(selected(&guards, (3, 10)), expected);
}

#[test]
fn static_constants_and_boolean_operators_follow_their_truth_tables() {
    let cases = [
        ("True", true),
        ("False", false),
        ("TYPE_CHECKING", true),
        ("typing.TYPE_CHECKING", true),
        ("not TYPE_CHECKING", false),
        ("True and True", true),
        ("True and False", false),
        ("False and True", false),
        ("False and False", false),
        ("True or True", true),
        ("True or False", true),
        ("False or True", true),
        ("False or False", false),
    ];
    let guards: Vec<String> = cases.iter().map(|(guard, _)| (*guard).to_owned()).collect();
    let expected: Vec<bool> = cases.iter().map(|(_, value)| *value).collect();
    assert_eq!(selected(&guards, (3, 10)), expected);
}

#[test]
fn comments_inside_a_version_tuple_are_not_components() {
    let guards = ["sys.version_info >= (3, # target\n    11)".to_owned()];
    assert_eq!(selected(&guards, (3, 10)), [false]);
    assert_eq!(selected(&guards, (3, 11)), [true]);
}

#[test]
fn a_third_component_at_the_target_prefix_is_diagnosed_in_both_modes() {
    for operator in OPERATORS {
        for tuple in ["(3, 10, 0)", "(3, 10, 1)", "(3, 10, 0, 'final', 0)"] {
            assert_undecided(
                "undecided",
                &format!(
                    "if sys.version_info {operator} {tuple}:\n    def chosen() -> int: ...\nelse:\n    def chosen() -> str: ...\n"
                ),
                (3, 10),
            );
        }
    }
}

#[test]
fn undecided_comparisons_stay_undecided_through_boolean_and_elif_forms() {
    for guard in [
        "sys.version_info >= (3, 10, 1) or sys.platform == 'linux'",
        "not sys.version_info >= (3, 10, 1)",
    ] {
        assert_undecided(
            "undecided",
            &guard_stub(&[guard.to_owned()]).replace("case_0", "chosen"),
            (3, 10),
        );
    }
    assert_undecided(
        "undecided",
        "if sys.version_info > (3, 11):\n    def chosen() -> int: ...\nelif sys.version_info >= (3, 10, 1):\n    def chosen() -> str: ...\nelse:\n    def chosen() -> bytes: ...\n",
        (3, 10),
    );
}

#[test]
fn right_operands_that_are_not_integer_tuples_are_diagnosed() {
    for right in [
        "3",
        "(3)",
        "(3.0, 10)",
        "(3, 10.0)",
        "(3, '10')",
        "('3', 10)",
        "[3, 10]",
        "(3, -1)",
        "(3, minor)",
        "(3, 1_0)",
        "minimum",
        "(3, 99999999999999999999999)",
    ] {
        assert_undecided(
            "malformed",
            &format!(
                "if sys.version_info >= {right}:\n    def chosen() -> int: ...\nelse:\n    def chosen() -> str: ...\n"
            ),
            (3, 10),
        );
    }
}

#[test]
fn a_consumer_compiles_against_the_branch_chosen_at_the_equal_prefix() {
    let output = produce(
        "boundary",
        "import sys\nif sys.version_info > (3, 10):\n    def answer() -> int: ...\nelse:\n    def answer() -> str: ...\n",
        (3, 10),
        false,
    )
    .unwrap();
    assert!(output.complete(), "{:?}", output.diagnostics());
    let generated = Codegen::default()
        .modules_from_ir(output.schema().clone())
        .unwrap()
        .generate_artifact_with_report()
        .unwrap()
        .artifact
        .as_ref()
        .to_owned();
    let mut consumer = bounded_consumer::OwnedTempDir::allocate("stub_version_consumer").unwrap();
    fs::create_dir(consumer.path().join("src")).unwrap();
    fs::write(consumer.path().join("src/bindings.rs"), generated).unwrap();
    fs::write(
        consumer.path().join("src/lib.rs"),
        r#"
use pyo3::{prelude::*, types::PyModule};
include!("bindings.rs");

#[test]
fn the_selected_branch_returns_an_integer() -> PyResult<()> {
    Python::attach(|py| {
        let module = PyModule::from_code(
            py,
            pyo3::ffi::c_str!("def answer(): return 42\n"),
            pyo3::ffi::c_str!("boundary.py"),
            pyo3::ffi::c_str!("boundary"),
        )?;
        py.import("sys")?.getattr("modules")?.set_item("boundary", module)?;
        let answer: i64 = boundary::answer(py)?;
        assert_eq!(answer, 42);
        Ok(())
    })
}
"#,
    )
    .unwrap();
    let pyo3_version = env!("PYO3_BINDGEN_PYO3_VERSION");
    fs::write(
        consumer.path().join("Cargo.toml"),
        format!(
            "[package]\nname = \"pyo3_bindgen_stub_version_consumer\"\nversion = \"0.0.0\"\nedition = \"2024\"\npublish = false\n\n[workspace]\n\n[dependencies]\npyo3 = {{ version = \"={pyo3_version}\", features = [\"auto-initialize\"] }}\n"
        ),
    )
    .unwrap();
    let mut command = Command::new(env::var("CARGO").unwrap_or_else(|_| "cargo".into()));
    command
        .args(["test", "--offline", "--quiet"])
        .current_dir(consumer.path())
        .env("CARGO_TARGET_DIR", consumer.path().join("target"));
    let result = consumer
        .run(&mut command, bounded_consumer::cargo_command_timeout())
        .unwrap();
    assert!(
        result.status.success(),
        "version-guard consumer failed:\n{}\n{}",
        result.stdout,
        result.stderr
    );
}
