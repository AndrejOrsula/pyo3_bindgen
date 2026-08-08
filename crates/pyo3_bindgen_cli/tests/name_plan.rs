use assert_cmd::cargo::cargo_bin_cmd;
use predicates::prelude::*;

#[test]
fn batch_name_plan_is_ordered_drop_empty_and_first_collision_wins() {
    let mut command = cargo_bin_cmd!("pyo3_bindgen");
    command
        .arg("name-plan")
        .write_stdin(
            r#"{"python_names":["AL_PHA","al_pha","3GAMMA","!!!","self","café"]}"#,
        )
        .assert()
        .success()
        .stdout(predicate::eq(
            "{\"variants\":[{\"python_name\":\"AL_PHA\",\"rust_name\":\"AlPha\"},{\"python_name\":\"3GAMMA\",\"rust_name\":\"V3gamma\"},{\"python_name\":\"self\",\"rust_name\":\"VSelf\"},{\"python_name\":\"café\",\"rust_name\":\"Café\"}]}\n",
        ));
}
