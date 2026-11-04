#![cfg(feature = "macros")]

use std::path::Path;

#[path = "test_support/bounded_consumer.rs"]
#[allow(dead_code)]
mod bounded_consumer;

#[test]
fn facade_proc_macro_pass_consumer_compiles() {
    check_pass_consumer("2024");
}

#[test]
fn facade_proc_macro_edition_2021_consumer_compiles() {
    check_pass_consumer("2021");
}

fn check_pass_consumer(edition: &str) {
    let Some(root) = bounded_consumer::workspace_root("facade_proc_macro_pass_consumer_compiles")
    else {
        return;
    };
    let mut consumer = bounded_consumer::ConsumerWorkspace::new("macro_pass");
    write_consumer_manifest(consumer.path(), &root, "macro_pass_consumer", edition);
    copy_fixture(consumer.path(), "macro_pass.rs");

    let output = bounded_consumer::cargo_check(&mut consumer).unwrap_or_else(|error| {
        panic!(
            "macro pass consumer cargo check did not finish cleanly: {error}\nstdout:\n{}\nstderr:\n{}",
            error.stdout(),
            error.stderr()
        )
    });
    assert!(
        output.status.success(),
        "public import_python! pass consumer should compile\nstatus: {}\nstdout:\n{}\nstderr:\n{}",
        output.status,
        output.stdout,
        output.stderr,
    );
}

#[test]
fn facade_proc_macro_rejects_invalid_input_deterministically() {
    let Some(root) = bounded_consumer::workspace_root(
        "facade_proc_macro_rejects_invalid_input_deterministically",
    ) else {
        return;
    };
    let mut consumer = bounded_consumer::ConsumerWorkspace::new("macro_compile_fail");
    write_consumer_manifest(
        consumer.path(),
        &root,
        "macro_compile_fail_consumer",
        "2024",
    );
    copy_fixture(consumer.path(), "macro_compile_fail.rs");

    let output = bounded_consumer::cargo_check(&mut consumer).unwrap_or_else(|error| {
        panic!(
            "macro compile-fail consumer cargo check did not finish cleanly: {error}\nstdout:\n{}\nstderr:\n{}",
            error.stdout(),
            error.stderr()
        )
    });
    assert!(
        !output.status.success(),
        "invalid import_python! input should fail to compile\nstdout:\n{}\nstderr:\n{}",
        output.stdout,
        output.stderr,
    );
    let diagnostics = format!("{}\n{}", output.stdout, output.stderr);
    assert!(
        diagnostics.contains("expected string literal"),
        "invalid import_python! input should retain the stable parser diagnostic:\n{diagnostics}"
    );
}

#[test]
fn facade_proc_macro_maps_missing_module_failure_to_the_literal() {
    // A module that cannot be imported fails during expansion, and the diagnostic
    // must name the module and point at the string literal in the caller's source.
    let Some(root) = bounded_consumer::workspace_root(
        "facade_proc_macro_maps_missing_module_failure_to_the_literal",
    ) else {
        return;
    };
    let mut consumer = bounded_consumer::ConsumerWorkspace::new("macro_missing_module");
    write_consumer_manifest(
        consumer.path(),
        &root,
        "macro_missing_module_consumer",
        "2024",
    );
    std::fs::write(
        consumer.path().join("src/lib.rs"),
        "use pyo3_bindgen::import_python;\n\n    import_python!(\"pyo3_bindgen_absent_test_module\");\n",
    )
    .expect("consumer source writable");

    let output = bounded_consumer::cargo_check(&mut consumer).unwrap_or_else(|error| {
        panic!(
            "macro missing-module consumer cargo check did not finish cleanly: {error}\nstdout:\n{}\nstderr:\n{}",
            error.stdout(),
            error.stderr()
        )
    });
    assert!(
        !output.status.success(),
        "a missing Python module should fail to compile\nstdout:\n{}\nstderr:\n{}",
        output.stdout,
        output.stderr,
    );
    let diagnostics = format!("{}\n{}", output.stdout, output.stderr);
    assert!(
        diagnostics.contains("'pyo3_bindgen_absent_test_module' Python module"),
        "the diagnostic should name the missing module:\n{diagnostics}"
    );
    // Line 3, column 20: the opening quote of the literal after four spaces of indentation.
    assert!(
        diagnostics.contains("src/lib.rs:3:20"),
        "the diagnostic should point at the module literal:\n{diagnostics}"
    );
}

#[test]
fn facade_proc_macro_tracks_imported_python_source_changes() {
    let Some(root) =
        bounded_consumer::workspace_root("facade_proc_macro_tracks_imported_python_source_changes")
    else {
        return;
    };
    let mut consumer = bounded_consumer::ConsumerWorkspace::new("macro_python_dependency");
    write_consumer_manifest(
        consumer.path(),
        &root,
        "macro_python_dependency_consumer",
        "2024",
    );
    std::fs::write(
        consumer.path().join("src/lib.rs"),
        "use pyo3_bindgen::import_python; import_python!(\"watched_pkg\");\npub fn call(py: ::pyo3::Python<'_>) -> ::pyo3::PyResult<i64> { watched_pkg::f(py, 1) }",
    )
    .expect("consumer source writable");
    let package = consumer.path().join("python/watched_pkg");
    std::fs::create_dir_all(&package).expect("Python package directory writable");
    let init = package.join("__init__.py");
    std::fs::write(&init, "def f(value: int) -> int:\n    return value + 1\n")
        .expect("Python package source writable");
    let python_path = consumer.path().join("python");
    let python_path = python_path
        .to_str()
        .expect("consumer Python path must be valid UTF-8");

    let output =
        bounded_consumer::cargo_check_with_env(&mut consumer, &[("PYTHONPATH", python_path)])
            .unwrap_or_else(|error| panic!("initial macro consumer check failed: {error}"));
    assert!(
        output.status.success(),
        "initial check failed\n{}\n{}",
        output.stdout,
        output.stderr
    );

    std::fs::write(&init, "VALUE = 1\n").expect("Python source modification writable");
    let output =
        bounded_consumer::cargo_check_with_env(&mut consumer, &[("PYTHONPATH", python_path)])
            .unwrap_or_else(|error| panic!("changed macro consumer check did not finish: {error}"));
    assert!(
        !output.status.success(),
        "changed Python input should rerun macro and fail\n{}\n{}",
        output.stdout,
        output.stderr
    );
    let diagnostics = format!("{}\n{}", output.stdout, output.stderr);
    assert!(
        diagnostics.contains("cannot find function `f`"),
        "expected removed generated function error, got:\n{diagnostics}"
    );
}

#[test]
fn facade_proc_macro_reports_extension_module_mode_at_call_site() {
    let Some(root) = bounded_consumer::workspace_root(
        "facade_proc_macro_reports_extension_module_mode_at_call_site",
    ) else {
        return;
    };
    let mut consumer = bounded_consumer::ConsumerWorkspace::new("macro_extension_module");
    write_consumer_manifest(consumer.path(), &root, "macro_extension_consumer", "2024");
    std::fs::write(
        consumer.path().join("src/lib.rs"),
        "use pyo3_bindgen::import_python; import_python!(\"math\");",
    )
    .expect("consumer source writable");
    let output = bounded_consumer::cargo_check_with_env(
        &mut consumer,
        &[("PYO3_BUILD_EXTENSION_MODULE", "1")],
    )
    .unwrap_or_else(|error| panic!("extension macro consumer check did not finish: {error}"));
    assert!(
        !output.status.success(),
        "extension mode must reject macro invocation\nstatus: {}\nstdout:\n{}\nstderr:\n{}",
        output.status,
        output.stdout,
        output.stderr
    );
    let diagnostics = format!("{}\n{}", output.stdout, output.stderr);
    assert!(
        diagnostics.contains("host build that links libpython")
            && diagnostics.contains("PYO3_BUILD_EXTENSION_MODULE is set"),
        "expected call-site compile_error, got:\n{diagnostics}"
    );
    assert!(
        !diagnostics.contains("failed to load macro"),
        "macro should load and emit compile_error:\n{diagnostics}"
    );
}

fn write_consumer_manifest(path: &Path, root: &Path, name: &str, edition: &str) {
    let facade_path = root.join("crates/pyo3_bindgen");
    let manifest = format!(
        "[package]\nname = \"{name}\"\nversion = \"0.0.0\"\nedition = \"{edition}\"\npublish = false\n\n[workspace]\n\n[dependencies]\npyo3 = {{ version = \"=0.30.1\", default-features = false, features = [\"py-clone\"] }}\npyo3_bindgen = {{ path = {:?}, features = [\"macros\"] }}\n",
        facade_path.to_string_lossy().to_string(),
    );
    std::fs::write(path.join("Cargo.toml"), manifest).expect("macro consumer manifest writable");
}

fn copy_fixture(path: &Path, fixture: &str) {
    let source = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(fixture);
    std::fs::copy(source, path.join("src/lib.rs")).expect("macro fixture should be copied");
}
