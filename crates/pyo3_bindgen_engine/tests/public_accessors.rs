#![allow(clippy::unwrap_used)]

#[cfg(feature = "stubs")]
#[test]
fn stub_output_returns_the_requested_target_profile() {
    use pyo3_bindgen_engine::{StubOptions, StubTargetProfile, produce_stubs};

    let root = std::env::temp_dir().join(format!(
        "pyo3-bindgen-public-accessors-{}",
        std::process::id()
    ));
    std::fs::create_dir_all(&root).expect("stub fixture directory must be created");
    std::fs::write(root.join("accessor_fixture.pyi"), "answer: int\n")
        .expect("stub fixture must be written");
    let profile =
        StubTargetProfile::new(3, 12, "linux").expect("fixture target profile must be valid");
    let output = produce_stubs(
        StubOptions::new(profile.clone())
            .with_source_root(&root)
            .with_module_name("accessor_fixture"),
    )
    .expect("stub generation for the fixture must succeed");
    std::fs::remove_dir_all(&root).expect("stub fixture directory must be removed");

    assert_eq!(
        output.target_profile(),
        &profile,
        "stub output must expose the requested target profile"
    );
    assert_eq!(
        output.target_profile().python_major(),
        3,
        "Python major version"
    );
    assert_eq!(
        output.target_profile().python_minor(),
        12,
        "Python minor version"
    );
    assert_eq!(
        output.target_profile().platform(),
        "linux",
        "target platform"
    );
}
