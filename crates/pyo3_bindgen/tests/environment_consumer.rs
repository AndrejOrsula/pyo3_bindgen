use pyo3_bindgen::environment::{BuildInfo, PythonBuildInfo, build_info};

#[test]
fn build_facts_are_public_static_and_do_not_initialize_python() {
    let info: BuildInfo = build_info();
    let assert_no_initialization = || {
        if info.python().initialization_supported() {
            assert_eq!(unsafe { pyo3_bindgen::pyo3::ffi::Py_IsInitialized() }, 0);
        } else {
            // PyPy's initialization query is not safe before embedding startup. The
            // compile-gated adapter must decline all runtime calls on that surface.
            assert!(pyo3_bindgen::environment::linked_python_metadata().is_none());
        }
    };
    assert_no_initialization();
    let python: &PythonBuildInfo = info.python();
    let same_identity: pyo3_bindgen_engine::environment::BuildInfo = info.clone();
    assert_eq!(info, same_identity);
    assert_eq!(info.generator_version(), env!("CARGO_PKG_VERSION"));
    assert_eq!(info.pyo3_version(), Some("0.29.2"));
    assert!(!info.host().is_empty());
    assert!(!info.target().is_empty());
    assert!(info.rustc_version().unwrap().starts_with("rustc "));
    assert!(!python.implementation().is_empty());
    assert_eq!(python.version().0, 3);
    assert_eq!(python.target_version().0, 3);
    assert!(!python.target_abi().is_empty());
    assert!(!python.abi_kind().is_empty());
    assert_eq!(python.pointer_width(), Some(usize::BITS));
    assert_eq!(
        python.initialization_supported(),
        python.target_implementation() == "CPython"
    );
    let features = info.effective_features();
    assert_eq!(features.contains(&"numpy"), cfg!(feature = "numpy"));
    assert_eq!(
        features.contains(&"num-complex"),
        cfg!(feature = "num-complex")
    );
    assert!(!features.contains(&"internal-test-hooks"));
    assert_no_initialization();
}
