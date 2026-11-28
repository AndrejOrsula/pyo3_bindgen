#![allow(
    clippy::redundant_type_annotations,
    unused_qualifications,
    reason = "type annotations and qualified paths assert facade and engine identities"
)]

use pyo3_bindgen::environment;
use pyo3_bindgen::environment::{BuildInfo, PythonBuildInfo, build_info};
use pyo3_bindgen::pyo3::ffi::Py_IsInitialized;
use pyo3_bindgen_engine::environment as engine_environment;

#[test]
fn build_facts_are_public_static_and_do_not_initialize_python() {
    let info: BuildInfo = build_info();
    let assert_no_initialization = || {
        if info.python().initialization_supported() {
            // SAFETY: The adapter enables this query only for CPython, where
            // Py_IsInitialized may be called before initialization without the GIL.
            assert_eq!(unsafe { Py_IsInitialized() }, 0);
        } else {
            // PyPy's initialization query is not safe before embedding startup. The
            // adapter must decline all runtime calls for this Python implementation.
            assert!(environment::linked_python_metadata().is_none());
        }
    };
    assert_no_initialization();
    let python: &PythonBuildInfo = info.python();
    let same_identity: engine_environment::BuildInfo = info.clone();
    assert_eq!(info, same_identity);
    assert_eq!(info.generator_version(), env!("CARGO_PKG_VERSION"));
    assert_eq!(info.pyo3_version(), Some("0.30.1"));
    assert_ne!((info.host()).len(), 0);
    assert_ne!((info.target()).len(), 0);
    assert!(
        info.rustc_version()
            .expect("build information should include the compiler version")
            .starts_with("rustc ")
    );
    assert_ne!((python.implementation()).len(), 0);
    assert_eq!(python.version().0, 3);
    assert_eq!(python.target_version().0, 3);
    assert_ne!((python.target_abi()).len(), 0);
    assert_ne!((python.abi_kind()).len(), 0);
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
    assert!(!features.contains(&"__internal-test-hooks"));
    assert_no_initialization();
}
