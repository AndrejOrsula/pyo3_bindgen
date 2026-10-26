#[path = "support/owned_temp.rs"]
mod owned_temp;

use assert_cmd::cargo::cargo_bin_cmd;
use owned_temp::TempDir;
use std::fs;

fn expected_file_publication_exit_code() -> i32 {
    if cfg!(unix) { 0 } else { 3 }
}

#[test]
fn opaque_annotations_are_reproducible_across_processes() {
    let temp_dir = TempDir::create("annotation_stability");
    let python_dir = temp_dir.join("python");
    fs::create_dir_all(&python_dir).expect("create Python fixture directory");
    fs::write(
        python_dir.join("opaque_annotations.py"),
        "
_opaque = object()

def transform(value: _opaque) -> _opaque:
    return value
",
    )
    .expect("write opaque annotation Python fixture");

    let generate = |suffix: &str| {
        let output = temp_dir.join(format!("bindings-{suffix}.rs"));
        let report = temp_dir.join(format!("report-{suffix}.json"));
        let mut cmd = cargo_bin_cmd!("pyo3_bindgen");
        cmd.env("PYTHONPATH", &python_dir)
            .args(["-m", "opaque_annotations", "--output"])
            .arg(&output)
            .args(["--report"])
            .arg(&report)
            .assert()
            .code(expected_file_publication_exit_code());

        let report_text = fs::read_to_string(report).expect("read generation report");
        let report_json: serde_json::Value =
            serde_json::from_str(&report_text).expect("parse generation report JSON");
        let module = report_json["modules"]
            .as_array()
            .expect("generation report contains a modules array")
            .iter()
            .find(|module| module["name"] == "opaque_annotations")
            .expect("generation report includes the opaque_annotations module");
        (
            fs::read(output).expect("read generated bindings"),
            module["input_hash"]
                .as_str()
                .expect("opaque_annotations report includes its input hash")
                .to_owned(),
        )
    };

    let (first_bindings, first_input_hash) = generate("first");
    let (second_bindings, second_input_hash) = generate("second");

    assert_eq!(
        first_bindings, second_bindings,
        "opaque annotations must generate identical bindings across processes"
    );
    assert_eq!(
        first_input_hash, second_input_hash,
        "opaque annotations must produce an identical input hash across processes"
    );
    assert!(
        !String::from_utf8(first_bindings)
            .expect("generated bindings are valid UTF-8")
            .contains("object at 0x"),
        "opaque annotations must not serialize process-specific object addresses"
    );

    let temp_path = temp_dir.path().to_path_buf();
    drop(temp_dir);
    assert!(!temp_path.exists(), "owned test scratch directory remained");
}
