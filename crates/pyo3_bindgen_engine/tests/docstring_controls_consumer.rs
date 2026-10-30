//! Docstrings with carriage returns and bidirectional controls still compile.
//!
//! rustc rejects a bare carriage return in a doc comment and denies bidirectional
//! override and isolate code points in comments by default, so the generator must
//! never copy them into documentation verbatim.

use pyo3_bindgen_engine::{Codegen, Config};

#[path = "../test_support/bounded_consumer.rs"]
mod bounded_consumer;

const MODULE_NAME: &str = "docstring_controls";
// Python escapes, because Python reads a literal carriage return in source as a newline.
const SOURCE: &str = r#"
def summary_only() -> int:
    """Old Mac line\rend, then \u202ereversed\u202c and \u2066isolated\u2069 text."""
    return 1

def with_body() -> int:
    """Summary with a bell \x07.

    Body line one\rbody line two
    \u202dforced\u202c direction and a Windows line\r
    """
    return 2

class Holder:
    """Class\rdocumentation \u2067right to left\u2069 \u202a\u202b."""
"#;

const CONTROLS: [char; 10] = [
    '\r', '\u{7}', '\u{202a}', '\u{202b}', '\u{202c}', '\u{202d}', '\u{202e}', '\u{2066}',
    '\u{2067}', '\u{2069}',
];

#[test]
fn docstring_controls_never_reach_generated_comments() {
    let bindings = Codegen::new(
        Config::builder()
            .generate_dependencies(false)
            .traverse_submodules(false)
            .generate_provenance(false)
            .build(),
    )
    .module_from_str(SOURCE, MODULE_NAME)
    .expect("register docstring source")
    .generate_artifact_with_report()
    .expect("generate docstring bindings")
    .artifact
    .contents()
    .to_owned();

    for control in CONTROLS {
        assert!(
            !bindings.contains(control),
            "generated bindings contain {control:?}:\n{bindings}"
        );
    }
    for visible in ["\\u{202e}", "\\u{2066}", "\\u{7}"] {
        assert!(
            bindings.contains(visible),
            "generated bindings do not show {visible} as text:\n{bindings}"
        );
    }

    let pyo3_version = env!("PYO3_BINDGEN_PYO3_VERSION");
    let manifest = format!(
        "[package]\nname = \"docstring_controls_consumer\"\nversion = \"0.0.0\"\nedition = \"2024\"\npublish = false\n\n[workspace]\n\n[dependencies]\npyo3 = {{ version = \"={pyo3_version}\", default-features = false }}\n"
    );
    bounded_consumer::assert_consumer_compiles(
        &bindings,
        "docstring_controls_consumer",
        bounded_consumer::ConsumerManifest::Inline(&manifest),
        &["--offline", "--quiet"],
    );
}
