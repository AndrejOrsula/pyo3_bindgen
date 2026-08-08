use pyo3_bindgen_engine::{
    stable_hash, ArtifactDurability, ArtifactStatus, Codegen, Config, ModuleIr, OutputMetadata,
    RustArtifact, SchemaIr,
};
use quote::quote;
use std::{
    path::PathBuf,
    sync::atomic::{AtomicU64, Ordering},
};

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

fn temp_dir(test_name: &str) -> PathBuf {
    let path = std::env::temp_dir().join(format!(
        "pyo3_bindgen_engine_{test_name}_{}_{}",
        std::process::id(),
        TEMP_COUNTER.fetch_add(1, Ordering::Relaxed),
    ));
    let _ = std::fs::remove_dir_all(&path);
    std::fs::create_dir_all(&path).unwrap();
    path
}

fn empty_schema() -> SchemaIr {
    SchemaIr {
        modules: vec![ModuleIr {
            name: "example".to_owned(),
            docstring: None,
            is_package: false,
            classes: vec![],
            enums: vec![],
            functions: vec![],
            properties: vec![],
            submodules: vec![],
            prelude: vec![],
            imports: vec![],
            type_vars: vec![],
        }],
    }
}

fn codegen() -> Codegen {
    Codegen::new(
        Config::builder()
            .generate_provenance(false)
            .generate_preludes(false)
            .build(),
    )
    .modules_from_ir(empty_schema())
    .unwrap()
}

#[test]
fn rust_artifact_formats_hashes_and_checks_generated_code() {
    let artifact = RustArtifact::from_tokens(quote! {
        pub fn answer()->i32{42}
    })
    .unwrap();

    assert_eq!(artifact.contents(), "pub fn answer() -> i32 {\n    42\n}\n");
    assert_eq!(artifact.hash(), stable_hash(artifact.bytes()));

    let directory = temp_dir("artifact_check");
    let output = directory.join("nested/bindings.rs");
    artifact.write(&output).unwrap();
    assert_eq!(artifact.check(&output).unwrap(), ArtifactStatus::Current);

    std::fs::write(&output, "stale").unwrap();
    assert_eq!(artifact.check(&output).unwrap(), ArtifactStatus::Drifted);
    let _ = std::fs::remove_dir_all(directory);
}

#[test]
fn rust_artifact_detailed_write_reports_publication_durability() {
    let directory = temp_dir("artifact_detailed_success");
    let output = directory.join("bindings.rs");
    let artifact = RustArtifact::from_tokens(quote!(
        pub fn generated() {}
    ))
    .unwrap();

    let receipt = artifact.write_detailed(&output).unwrap();

    #[cfg(unix)]
    assert!(matches!(
        receipt.durability,
        ArtifactDurability::DirectorySynchronized
    ));
    #[cfg(not(unix))]
    assert!(matches!(
        receipt.durability,
        ArtifactDurability::PlatformUnsupported
    ));
    assert_eq!(
        std::fs::read_to_string(&output).unwrap(),
        artifact.contents()
    );
    let _ = std::fs::remove_dir_all(directory);
}

#[test]
fn rust_artifact_rejects_missing_final_name_before_creating_parent() {
    let directory = temp_dir("artifact_missing_final_name");
    let rejected_parent = directory.join("created");
    let output = rejected_parent.join("..");
    let artifact = RustArtifact::from_tokens(quote!(
        pub fn generated() {}
    ))
    .unwrap();

    let error = artifact.write(&output).unwrap_err();

    assert_eq!(error.kind(), std::io::ErrorKind::InvalidInput);
    assert!(error.to_string().contains("has no file name"));
    assert!(
        !rejected_parent.exists(),
        "filename validation must run before parent creation"
    );
    let _ = std::fs::remove_dir_all(directory);
}

#[cfg(any(unix, windows))]
#[test]
fn rust_artifact_writes_near_component_limit_destination_without_staging_leaks() {
    let directory = temp_dir("artifact_near_component_limit");
    // Windows canonicalization yields a verbatim path, avoiding the legacy
    // `MAX_PATH` limit while this test targets the independent component limit.
    let output = std::fs::canonicalize(&directory)
        .unwrap()
        .join(format!("{}.rs", "a".repeat(240)));
    RustArtifact::from_tokens(quote!(
        pub fn initial() {}
    ))
    .unwrap()
    .write(&output)
    .unwrap();
    let replacement = RustArtifact::from_tokens(quote!(
        pub fn replacement() {}
    ))
    .unwrap();

    replacement.write(&output).unwrap();

    assert_eq!(
        std::fs::read_to_string(&output).unwrap(),
        replacement.contents()
    );
    assert_eq!(
        std::fs::read_dir(&directory)
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect::<Vec<_>>(),
        [output.file_name().unwrap()]
    );
    let _ = std::fs::remove_dir_all(directory);
}

#[test]
fn text_check_rejects_non_utf8_existing_content() {
    let directory = temp_dir("artifact_non_utf8");
    let output = directory.join("bindings.rs");
    std::fs::write(&output, [0xff]).unwrap();
    let artifact = RustArtifact::from_tokens(quote!(
        pub fn generated() {}
    ))
    .unwrap();

    let error = artifact.check(&output).unwrap_err();

    assert_eq!(error.kind(), std::io::ErrorKind::InvalidData);
    let _ = std::fs::remove_dir_all(directory);
}

#[test]
fn text_check_rejects_a_directory_without_reading_it() {
    let directory = temp_dir("artifact_check_directory");
    let output = directory.join("bindings.rs");
    std::fs::create_dir(&output).unwrap();
    let artifact = RustArtifact::from_tokens(quote!(
        pub fn generated() {}
    ))
    .unwrap();

    let error = artifact.check(&output).unwrap_err();

    assert_eq!(error.kind(), std::io::ErrorKind::InvalidInput);
    assert!(error.to_string().contains("not a regular file"));
    assert!(output.is_dir());
    let _ = std::fs::remove_dir_all(directory);
}

#[cfg(unix)]
#[test]
fn text_check_rejects_a_symlink_without_following_it() {
    use std::os::unix::fs::symlink;

    let directory = temp_dir("artifact_check_symlink");
    let target = directory.join("target.rs");
    let output = directory.join("bindings.rs");
    std::fs::write(&target, "pub fn generated() {}\n").unwrap();
    symlink(&target, &output).unwrap();
    let artifact = RustArtifact::from_tokens(quote!(
        pub fn generated() {}
    ))
    .unwrap();

    let error = artifact.check(&output).unwrap_err();

    assert_eq!(error.kind(), std::io::ErrorKind::InvalidInput);
    assert!(error.to_string().contains("symbolic link"));
    assert!(std::fs::symlink_metadata(&output)
        .unwrap()
        .file_type()
        .is_symlink());
    let _ = std::fs::remove_dir_all(directory);
}

#[cfg(unix)]
#[test]
fn text_check_rejects_a_unix_socket_without_opening_it() {
    use std::os::unix::{fs::FileTypeExt, net::UnixListener};

    let directory = temp_dir("artifact_check_socket");
    let output = directory.join("bindings.sock");
    let listener = UnixListener::bind(&output).unwrap();
    let artifact = RustArtifact::from_tokens(quote!(
        pub fn generated() {}
    ))
    .unwrap();

    let error = artifact.check(&output).unwrap_err();

    assert_eq!(error.kind(), std::io::ErrorKind::InvalidInput);
    assert!(error.to_string().contains("not a regular file"));
    assert!(std::fs::symlink_metadata(&output)
        .unwrap()
        .file_type()
        .is_socket());
    drop(listener);
    let _ = std::fs::remove_dir_all(directory);
}

#[test]
fn codegen_build_writes_the_canonical_formatted_artifact() {
    let expected = RustArtifact::from_tokens(codegen().generate().unwrap()).unwrap();
    let directory = temp_dir("codegen_build");
    let output = directory.join("nested/bindings.rs");

    codegen().build(&output).unwrap();

    assert_eq!(
        std::fs::read_to_string(&output).unwrap(),
        expected.contents()
    );
    let _ = std::fs::remove_dir_all(directory);
}

#[test]
fn codegen_build_report_describes_the_exact_canonical_file_bytes() {
    let directory = temp_dir("codegen_build_report");
    let output = directory.join("nested/bindings.rs");

    let report = codegen().build_with_report(&output).unwrap();
    let bytes = std::fs::read(&output).unwrap();

    assert_eq!(
        report.outputs,
        vec![OutputMetadata::from_path_bytes(
            "file",
            Some(&output),
            &bytes,
        )]
    );
    assert_eq!(report.outputs[0].hash, stable_hash(&bytes));
    assert_eq!(report.outputs[0].bytes, bytes.len());
    let _ = std::fs::remove_dir_all(directory);
}

#[cfg(unix)]
#[test]
fn output_metadata_documents_non_utf8_paths_as_display_only() {
    use std::os::unix::ffi::OsStringExt;

    let path = PathBuf::from(std::ffi::OsString::from_vec(b"bindings-\xff.rs".to_vec()));
    let bytes = b"generated bindings";

    let output = OutputMetadata::from_path_bytes("file", Some(&path), bytes);
    let display_path = path.display().to_string();

    assert_eq!(output.path.as_deref(), Some(display_path.as_str()));
    assert_eq!(output.hash, stable_hash(bytes));
    assert_eq!(output.bytes, bytes.len());
}

#[test]
fn codegen_generation_report_describes_unformatted_token_text() {
    let generated = codegen().generate_with_report().unwrap();
    let token_text = generated.tokens.to_string();
    let canonical = RustArtifact::from_tokens(generated.tokens.clone()).unwrap();

    assert_ne!(token_text.as_bytes(), canonical.bytes());
    assert_eq!(
        generated.report.outputs,
        vec![OutputMetadata::from_bytes(
            "token_stream",
            None,
            token_text.as_bytes(),
        )]
    );
}

#[test]
fn incremental_and_batched_external_ir_have_identical_canonical_artifacts() {
    let modules = (0..100)
        .map(|index| ModuleIr {
            name: format!("module_{index:03}"),
            is_package: false,
            docstring: None,
            classes: vec![],
            enums: vec![],
            functions: vec![],
            properties: vec![],
            submodules: vec![],
            prelude: vec![],
            imports: vec![],
            type_vars: vec![],
        })
        .collect::<Vec<_>>();
    let config = Config::builder()
        .generate_provenance(false)
        .generate_preludes(false)
        .build();

    let mut incremental = Codegen::new(config.clone());
    for module in modules.iter().cloned() {
        incremental = incremental
            .module_from_ir(module)
            .expect("incremental raw schema registration must remain infallible");
    }
    let batch = Codegen::new(config)
        .modules_from_ir(SchemaIr { modules })
        .expect("batch raw schema registration must remain infallible");

    let incremental = RustArtifact::from_tokens(
        incremental
            .generate()
            .expect("incremental external IR must generate"),
    )
    .unwrap();
    let batch =
        RustArtifact::from_tokens(batch.generate().expect("batched external IR must generate"))
            .unwrap();

    assert_eq!(incremental.bytes(), batch.bytes());
    assert_eq!(incremental.hash(), batch.hash());
}

#[cfg(unix)]
#[test]
fn rust_artifact_refuses_a_symlink_destination() {
    use std::os::unix::fs::symlink;

    let directory = temp_dir("artifact_symlink");
    let target = directory.join("target.rs");
    let output = directory.join("bindings.rs");
    std::fs::write(&target, "must stay unchanged").unwrap();
    symlink(&target, &output).unwrap();

    let artifact = RustArtifact::from_tokens(quote!(
        pub fn replacement() {}
    ))
    .unwrap();
    let error = artifact.write(&output).unwrap_err();

    assert_eq!(error.kind(), std::io::ErrorKind::InvalidInput);
    assert_eq!(
        std::fs::read_to_string(&target).unwrap(),
        "must stay unchanged"
    );
    assert!(std::fs::symlink_metadata(&output)
        .unwrap()
        .file_type()
        .is_symlink());
    let _ = std::fs::remove_dir_all(directory);
}

#[test]
fn rust_artifact_refuses_a_directory_destination() {
    let directory = temp_dir("artifact_directory_destination");
    let output = directory.join("bindings.rs");
    std::fs::create_dir(&output).unwrap();
    let artifact = RustArtifact::from_tokens(quote!(
        pub fn replacement() {}
    ))
    .unwrap();

    let error = artifact.write(&output).unwrap_err();

    assert_eq!(error.kind(), std::io::ErrorKind::InvalidInput);
    assert!(error.to_string().contains("not a regular file"));
    assert!(output.is_dir(), "the destination directory must survive");
    let _ = std::fs::remove_dir_all(directory);
}

#[cfg(unix)]
#[test]
fn rust_artifact_refuses_a_unix_socket_destination() {
    use std::os::unix::{fs::FileTypeExt, net::UnixListener};

    let directory = temp_dir("artifact_socket_destination");
    let output = directory.join("bindings.sock");
    let listener = UnixListener::bind(&output).unwrap();
    let artifact = RustArtifact::from_tokens(quote!(
        pub fn replacement() {}
    ))
    .unwrap();

    let error = artifact.write(&output).unwrap_err();

    assert_eq!(error.kind(), std::io::ErrorKind::InvalidInput);
    assert!(error.to_string().contains("not a regular file"));
    assert!(
        std::fs::symlink_metadata(&output)
            .unwrap()
            .file_type()
            .is_socket(),
        "the destination socket must not be replaced"
    );
    drop(listener);
    let _ = std::fs::remove_dir_all(directory);
}

#[cfg(unix)]
#[test]
fn rust_artifact_preserves_special_destination_mode_bits() {
    use std::os::unix::fs::PermissionsExt;

    let directory = temp_dir("artifact_special_mode");
    let output = directory.join("bindings.rs");
    std::fs::write(&output, "old").unwrap();
    std::fs::set_permissions(&output, std::fs::Permissions::from_mode(0o4750)).unwrap();
    let artifact = RustArtifact::from_tokens(quote!(
        pub fn replacement() {}
    ))
    .unwrap();

    artifact.write(&output).unwrap();

    assert_eq!(
        std::fs::metadata(&output).unwrap().permissions().mode() & 0o7777,
        0o4750
    );
    let _ = std::fs::remove_dir_all(directory);
}

#[cfg(unix)]
#[test]
fn rust_artifact_write_returns_a_durability_error_after_post_rename_failure() {
    use std::os::unix::fs::PermissionsExt;

    let directory = temp_dir("artifact_parent_sync_failure");
    let output = directory.join("bindings.rs");
    std::fs::write(&output, "old").unwrap();

    let original_mode = std::fs::metadata(&directory).unwrap().permissions().mode();
    // Keep write+execute (needed to create the staged file and rename it into
    // place) but drop read, so the post-rename `File::open(parent)` used to
    // fsync the directory entry fails with `PermissionDenied` even though the
    // rename itself has already durably completed.
    std::fs::set_permissions(&directory, std::fs::Permissions::from_mode(0o300)).unwrap();

    // Some environments (e.g. running as root) don't enforce this restriction;
    // skip rather than produce a false pass in that case.
    if std::fs::File::open(&directory).is_ok() {
        std::fs::set_permissions(&directory, std::fs::Permissions::from_mode(original_mode))
            .unwrap();
        let _ = std::fs::remove_dir_all(directory);
        return;
    }

    let artifact = RustArtifact::from_tokens(quote!(
        pub fn replacement() {}
    ))
    .unwrap();

    let result = artifact.write(&output);

    std::fs::set_permissions(&directory, std::fs::Permissions::from_mode(original_mode)).unwrap();
    let error = result.unwrap_err();
    assert!(error.to_string().contains("replacement already occurred"));
    assert_eq!(
        std::fs::read_to_string(&output).unwrap(),
        artifact.contents()
    );
    let _ = std::fs::remove_dir_all(directory);
}

#[cfg(unix)]
#[test]
fn rust_artifact_publishes_new_files_with_private_permissions() {
    use std::os::unix::fs::PermissionsExt;

    let directory = temp_dir("artifact_private_mode");
    let output = directory.join("bindings.rs");
    let artifact = RustArtifact::from_tokens(quote!(
        pub fn generated() {}
    ))
    .unwrap();

    artifact.write(&output).unwrap();

    assert_eq!(
        std::fs::metadata(&output).unwrap().permissions().mode() & 0o777,
        0o600
    );
    let _ = std::fs::remove_dir_all(directory);
}
