//! Publication identity, path-policy, and lock-path tests.

use super::identity::*;
use super::locking::*;
#[cfg(windows)]
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;

fn artifact_test_directory(name: &str) -> PathBuf {
    let directory = std::env::temp_dir().join(format!(
        "pyo3_bindgen_{name}_{}_{}",
        std::process::id(),
        LOCK_OWNER_COUNTER.fetch_add(1, Ordering::Relaxed),
    ));
    let _ = std::fs::remove_dir_all(&directory);
    std::fs::create_dir_all(&directory).unwrap();
    // Publication reports the resolved path, so the expected paths derived from this directory
    // must be resolved too. On macOS `env::temp_dir()` sits under `/var`, a symlink to
    // `/private/var`, which otherwise makes every delivery-path assertion fail there alone.
    std::fs::canonicalize(&directory).unwrap_or(directory)
}

#[cfg(not(windows))]
fn replace_existing_test_file(staged: &Path, destination: &Path) {
    std::fs::rename(staged, destination).unwrap();
}

#[cfg(windows)]
fn replace_existing_test_file(staged: &Path, destination: &Path) {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::ReplaceFileW;

    let wide_path = |path: &Path| {
        path.as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .collect::<Vec<_>>()
    };
    let staged = wide_path(staged);
    let destination = wide_path(destination);
    // SAFETY: both paths are NUL-terminated and live for the duration of the call.
    assert_ne!(
        unsafe {
            ReplaceFileW(
                destination.as_ptr(),
                staged.as_ptr(),
                std::ptr::null(),
                0,
                std::ptr::null(),
                std::ptr::null(),
            )
        },
        0,
        "failed to atomically replace test file: {}",
        io::Error::last_os_error()
    );
}

#[test]
fn ir_snapshot_rejects_atomic_same_path_file_replacement() {
    let directory = artifact_test_directory("ir_atomic_replacement");
    let ir_path = directory.join("schema.json");
    let replacement = directory.join("replacement.json");
    std::fs::write(&ir_path, "original").unwrap();
    std::fs::write(&replacement, "replacement").unwrap();
    let snapshot = ArtifactPath::snapshot(ArtifactPathKind::Ir, &ir_path, &directory).unwrap();

    replace_existing_test_file(&replacement, &ir_path);
    assert_eq!(std::fs::read_to_string(&ir_path).unwrap(), "replacement");

    let error = snapshot
        .revalidate()
        .expect_err("revalidation must reject a replacement inode at the same pathname");
    assert!(
        error.contains("changed identity during generation"),
        "unexpected error: {error}"
    );
    let _ = std::fs::remove_dir_all(directory);
}

#[test]
fn ir_snapshot_rejects_file_created_after_missing_snapshot() {
    let directory = artifact_test_directory("ir_created_after_snapshot");
    let ir_path = directory.join("schema.json");
    let snapshot = ArtifactPath::snapshot(ArtifactPathKind::Ir, &ir_path, &directory).unwrap();
    assert!(!snapshot.was_present_at_snapshot());

    std::fs::write(&ir_path, "{}").unwrap();
    let error = snapshot
        .revalidate()
        .expect_err("an IR missing at snapshot must not be accepted if it appears later");
    assert!(
        error.contains("changed identity during generation"),
        "unexpected error: {error}"
    );
    let _ = std::fs::remove_dir_all(directory);
}

#[test]
fn artifact_revalidation_uses_exact_path_not_collision_key() {
    let lower = PathBuf::from("parent").join("target").join("bindings.rs");
    let upper = PathBuf::from("parent").join("TARGET").join("bindings.rs");

    assert!(
        !artifact_revalidation_identity_matches(&lower, &upper),
        "case-distinct resolved paths must not revalidate as the frozen destination",
    );
    #[cfg(any(unix, windows))]
    assert_eq!(
        artifact_identity_key(&lower),
        artifact_identity_key(&upper),
        "the broader collision/lock key must exercise the distinction",
    );
}

#[test]
fn windows_artifact_component_rejects_forbidden_characters() {
    for component in ["bad<name.rs", "bad/name.rs"] {
        let component = component.encode_utf16().collect::<Vec<_>>();

        assert_eq!(
            validate_windows_artifact_component(&component),
            Err("contains a Win32-forbidden character")
        );
    }
}

#[test]
fn windows_artifact_component_rejects_control_characters() {
    for control in [0, 1, 0x1f] {
        let component = [u16::from(b'o'), u16::from(b'k'), control];

        assert_eq!(
            validate_windows_artifact_component(&component),
            Err("contains a control character")
        );
    }
}

#[test]
fn windows_artifact_component_rejects_trailing_dot_or_space() {
    for component in ["bindings.rs.", "bindings.rs "] {
        let component = component.encode_utf16().collect::<Vec<_>>();

        assert_eq!(
            validate_windows_artifact_component(&component),
            Err("ends in a dot or space")
        );
    }
}

#[test]
fn windows_artifact_component_rejects_leading_space() {
    for component in [" bindings.rs", " NUL.txt"] {
        let component = component.encode_utf16().collect::<Vec<_>>();

        assert_eq!(
            validate_windows_artifact_component(&component),
            Err("starts with a space")
        );
    }
}

#[test]
fn windows_artifact_component_rejects_reserved_device_names() {
    for component in [
        "CON",
        "prn.txt",
        "Aux.tar.gz",
        "NUL.json",
        "NUL .txt",
        "COM1.rs",
        "COM1 .rs",
        "com9",
        "COM¹.rs",
        "com²",
        "COM³.log",
        "LPT1.log",
        "lpt9",
        "LPT¹.rs",
        "LPT¹ .json",
        "lpt²",
        "LPT³.log",
        "CONIN$",
        "conout$.txt",
    ] {
        let component = component.encode_utf16().collect::<Vec<_>>();

        assert_eq!(
            validate_windows_artifact_component(&component),
            Err("uses a reserved DOS device name")
        );
    }

    for component in ["console.rs", "COM0.rs", "COM10.rs", "LPT0", "LPT10"] {
        let component = component.encode_utf16().collect::<Vec<_>>();
        assert_eq!(validate_windows_artifact_component(&component), Ok(()));
    }
}

#[cfg(windows)]
#[test]
fn windows_artifact_path_validates_missing_parent_components() {
    assert!(validate_windows_artifact_path(Path::new(r"valid\invalid.\bindings.rs")).is_err());
}

#[cfg(windows)]
#[test]
fn windows_artifact_path_rejects_non_filesystem_namespaces() {
    for path in [
        r"\\.\NUL",
        r"\\.\pipe\bindings.rs",
        r"\\?\GLOBALROOT\Device\HarddiskVolume1\bindings.rs",
    ] {
        let error = validate_windows_artifact_path(Path::new(path)).unwrap_err();
        assert!(
            error.contains("unsupported Windows path namespace"),
            "unexpected error for {path}: {error}"
        );
    }
}

#[cfg(windows)]
#[test]
fn ir_snapshot_rejects_non_filesystem_namespace_before_lookup() {
    let requested = Path::new(r"\\.\NUL");
    let invocation_directory = std::env::current_dir().unwrap();
    let error = ArtifactPath::snapshot(ArtifactPathKind::Ir, requested, &invocation_directory)
        .expect_err("the device namespace must be rejected");

    assert!(
        error.contains("unsupported Windows path namespace"),
        "unexpected error: {error}"
    );
}

#[cfg(windows)]
#[test]
fn windows_artifact_path_allows_absolute_disk_and_unc_namespaces() {
    for path in [
        r"C:\generated\bindings.rs",
        r"\\?\C:\generated\bindings.rs",
        r"\\server\share\generated\bindings.rs",
        r"\\?\UNC\server\share\generated\bindings.rs",
    ] {
        assert_eq!(
            validate_windows_artifact_path(Path::new(path)),
            Ok(()),
            "unexpected rejection for {path}"
        );
    }
}

#[cfg(windows)]
#[test]
fn windows_verbatim_paths_reject_relative_components() {
    for path in [
        r"\\?\C:\generated\.\bindings.rs",
        r"\\?\C:\generated\..\bindings.rs",
        r"\\?\UNC\server\share\generated\.\bindings.rs",
        r"\\?\UNC\server\share\generated\..\bindings.rs",
    ] {
        let error = validate_windows_artifact_path(Path::new(path)).unwrap_err();
        assert!(
            error.contains("relative component") && error.contains("verbatim"),
            "unexpected error for {path}: {error}"
        );
    }
}

#[cfg(windows)]
#[test]
fn windows_ordinary_paths_keep_relative_component_and_separator_semantics() {
    for path in [
        r"C:\generated\.\bindings.rs",
        r"C:\generated\..\bindings.rs",
        r"\\server\share\generated\.\bindings.rs",
        r"\\server\share\generated\..\bindings.rs",
        r"C:\generated/bindings.rs",
        r"\\server\share/generated/bindings.rs",
    ] {
        assert_eq!(
            validate_windows_artifact_path(Path::new(path)),
            Ok(()),
            "unexpected rejection for {path}"
        );
    }
}

#[cfg(windows)]
#[test]
fn windows_verbatim_paths_reject_forward_slashes() {
    for path in [
        r"\\?\C:\generated/bindings.rs",
        r"\\?\UNC\server\share\generated/bindings.rs",
    ] {
        let error = validate_windows_artifact_path(Path::new(path)).unwrap_err();
        assert!(
            error.contains("Win32-forbidden character"),
            "unexpected error for {path}: {error}"
        );
    }
}

#[cfg(windows)]
#[test]
fn windows_artifact_path_rejects_drive_relative_names() {
    let error = validate_windows_artifact_path(Path::new(r"C:generated\bindings.rs")).unwrap_err();
    assert!(
        error.contains("drive-relative"),
        "unexpected error: {error}"
    );
}

#[cfg(windows)]
#[test]
fn windows_artifact_path_validates_unc_authority_components() {
    for path in [
        r"\\server.\share\bindings.rs",
        r"\\server\share.\bindings.rs",
    ] {
        let error = validate_windows_artifact_path(Path::new(path)).unwrap_err();
        assert!(
            error.contains("UNC") && error.contains("ends in a dot or space"),
            "unexpected error for {path}: {error}"
        );
    }
}

#[cfg(windows)]
#[test]
fn windows_artifact_identity_uses_ordinal_upcase_without_loss() {
    use std::ffi::OsString;
    use std::os::windows::ffi::OsStringExt;

    let sigma = Path::new(r"C:\generated\Σ.rs");
    let final_sigma = Path::new(r"C:\generated\ς.rs");
    assert_eq!(
        artifact_identity_key(sigma),
        artifact_identity_key(final_sigma)
    );

    let dotted_capital_i = Path::new("C:\\generated\\İ.rs");
    let decomposed_lower_i = Path::new("C:\\generated\\i\u{307}.rs");
    assert_ne!(
        artifact_identity_key(dotted_capital_i),
        artifact_identity_key(decomposed_lower_i)
    );

    let first = PathBuf::from(OsString::from_wide(&[
        u16::from(b'C'),
        u16::from(b':'),
        u16::from(b'\\'),
        0xd800,
        u16::from(b'.'),
        u16::from(b'r'),
        u16::from(b's'),
    ]));
    let second = PathBuf::from(OsString::from_wide(&[
        u16::from(b'C'),
        u16::from(b':'),
        u16::from(b'\\'),
        0xd801,
        u16::from(b'.'),
        u16::from(b'r'),
        u16::from(b's'),
    ]));
    assert_ne!(
        artifact_identity_key(&first),
        artifact_identity_key(&second)
    );
}

#[cfg(windows)]
#[test]
fn windows_file_identity_preserves_the_full_128_bit_file_id() {
    let lower_half = 0x0123_4567_89ab_cdef_u64.to_le_bytes();
    let mut first = [0_u8; 16];
    first[..8].copy_from_slice(&lower_half);
    let mut second = first;
    second[15] = 1;

    assert_ne!(
        windows_file_id_identity(7, &first),
        windows_file_id_identity(7, &second),
        "ReFS file IDs that share their legacy 64-bit prefix must remain distinct"
    );
    assert_ne!(
        windows_file_id_identity(7, &first),
        windows_file_id_identity(8, &first),
        "the full 64-bit volume serial is part of the identity"
    );
    assert!(windows_legacy_file_identity_is_sound(
        &"NTFS".encode_utf16().collect::<Vec<_>>()
    ));
    assert!(
        !windows_legacy_file_identity_is_sound(&"ReFS".encode_utf16().collect::<Vec<_>>()),
        "the legacy 64-bit fallback must never be used for ReFS"
    );
}

#[cfg(windows)]
#[test]
fn windows_full_path_lexically_collapses_parent_components() {
    let directory = artifact_test_directory("windows_full_path_parent");
    let nested = directory.join("nested");
    std::fs::create_dir_all(&nested).unwrap();

    let normalized =
        windows_lexically_normalized_absolute_path(&nested.join("..").join("bindings.rs")).unwrap();
    assert_eq!(normalized, directory.join("bindings.rs"));

    let _ = std::fs::remove_dir_all(directory);
}

#[cfg(windows)]
#[test]
fn windows_artifact_identity_folds_parent_before_following_reparse_points() {
    use std::os::windows::fs::symlink_dir;

    let directory = artifact_test_directory("windows_reparse_parent_identity");
    let work = directory.join("work");
    let deep = directory.join("target").join("deep");
    std::fs::create_dir_all(&work).unwrap();
    std::fs::create_dir_all(&deep).unwrap();
    let link = work.join("link");
    if let Err(error) = symlink_dir(&deep, &link) {
        let _ = std::fs::remove_dir_all(directory);
        if error.kind() == io::ErrorKind::PermissionDenied {
            return;
        }
        panic!("failed to create Windows directory symlink fixture: {error}");
    }

    let through_reparse = artifact_identity_path(&link.join("..").join("bindings.rs")).unwrap();
    let lexical_target = artifact_identity_path(&work.join("bindings.rs")).unwrap();
    assert_eq!(
        through_reparse, lexical_target,
        "ordinary Win32 `..` must be consumed before the reparse point is traversed"
    );

    let _ = std::fs::remove_dir_all(directory);
}

#[test]
fn ir_snapshot_rejects_directories_and_revalidation_rechecks_file_type() {
    let directory = artifact_test_directory("ir_regular_file_test");
    let ir_path = directory.join("schema.json");

    let directory_error = ArtifactPath::snapshot(ArtifactPathKind::Ir, &directory, &directory)
        .expect_err("a directory must not be accepted as IR");
    assert!(
        directory_error.contains("does not resolve to a regular file"),
        "unexpected error: {directory_error}"
    );

    std::fs::write(&ir_path, "{}").unwrap();
    let snapshot = ArtifactPath::snapshot(ArtifactPathKind::Ir, &ir_path, &directory).unwrap();
    std::fs::remove_file(&ir_path).unwrap();
    std::fs::create_dir(&ir_path).unwrap();

    let revalidation_error = snapshot
        .revalidate()
        .expect_err("revalidation must reject a non-file replacement");
    assert!(
        revalidation_error.contains("does not resolve to a regular file"),
        "unexpected error: {revalidation_error}"
    );
    let _ = std::fs::remove_dir_all(directory);
}

#[cfg(unix)]
#[test]
fn ir_snapshot_allows_file_symlinks_but_rejects_fifos_without_opening() {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::symlink;

    let directory = artifact_test_directory("ir_input_kind_test");
    let target = directory.join("schema.json");
    let alias = directory.join("schema-alias.json");
    let fifo = directory.join("schema.fifo");
    std::fs::write(&target, "{}").unwrap();
    symlink(&target, &alias).unwrap();

    let snapshot = ArtifactPath::snapshot(ArtifactPathKind::Ir, &alias, &directory).unwrap();
    assert_eq!(snapshot.resolved(), target.canonicalize().unwrap());
    snapshot.revalidate().unwrap();

    let fifo_c = CString::new(fifo.as_os_str().as_bytes()).unwrap();
    // SAFETY: `fifo_c` is a NUL-terminated path and the mode is valid.
    assert_eq!(unsafe { libc::mkfifo(fifo_c.as_ptr(), 0o600) }, 0);
    let error = ArtifactPath::snapshot(ArtifactPathKind::Ir, &fifo, &directory)
        .expect_err("a FIFO must not be accepted as IR");
    assert!(
        error.contains("does not resolve to a regular file"),
        "unexpected error: {error}"
    );
    let _ = std::fs::remove_dir_all(directory);
}

#[cfg(unix)]
#[test]
fn ir_revalidation_rejects_invalid_raw_traversal_with_unchanged_canonical_identity() {
    use std::os::unix::fs::symlink;

    let directory = artifact_test_directory("ir_raw_traversal_revalidation");
    let request = directory.join("request");
    let target = directory.join("target");
    let deep = target.join("deep");
    let link = request.join("link");
    std::fs::create_dir_all(&request).unwrap();
    std::fs::create_dir_all(&deep).unwrap();
    std::fs::write(target.join("file"), "not a directory").unwrap();
    std::fs::write(target.join("schema.json"), "{}").unwrap();
    symlink(&deep, &link).unwrap();

    let requested_ir = link.join("..").join("schema.json");
    let snapshot = ArtifactPath::snapshot(ArtifactPathKind::Ir, &requested_ir, &directory).unwrap();
    let original_identity = snapshot.resolved().to_owned();

    std::fs::remove_file(&link).unwrap();
    symlink(target.join("file"), &link).unwrap();
    assert_eq!(
        artifact_identity_path(&requested_ir).unwrap(),
        original_identity,
        "canonical identity alone cannot expose the invalid raw traversal"
    );

    let error = snapshot
        .revalidate()
        .expect_err("raw traversal through a regular file must be rejected");
    assert!(
        error.contains("Failed to inspect --ir path"),
        "unexpected error: {error}"
    );
    let _ = std::fs::remove_dir_all(directory);
}

#[test]
fn artifact_lock_filename_is_portable() {
    let path = artifact_lock_path(b"artifact identity").unwrap();
    let file_name = path.file_name().unwrap().to_string_lossy();
    assert!(!file_name.contains(':'));
    assert!(file_name.ends_with(".lock"));
}

#[cfg(any(unix, windows))]
#[test]
fn artifact_lock_keys_share_existing_file_identity_across_hardlinks() {
    let directory = std::env::temp_dir().join(format!(
        "pyo3_bindgen_hardlink_lock_test_{}_{}",
        std::process::id(),
        LOCK_OWNER_COUNTER.fetch_add(1, Ordering::Relaxed),
    ));
    std::fs::create_dir_all(&directory).unwrap();
    let first = directory.join("first.rs");
    let second = directory.join("second.rs");
    std::fs::write(&first, "same inode").unwrap();
    std::fs::hard_link(&first, &second).unwrap();
    let first = ArtifactPath::snapshot(ArtifactPathKind::Output, &first, &directory).unwrap();
    let second = ArtifactPath::snapshot(ArtifactPathKind::Output, &second, &directory).unwrap();

    let first_keys = artifact_lock_keys(&first).unwrap();
    let second_keys = artifact_lock_keys(&second).unwrap();
    assert!(
        first_keys
            .iter()
            .any(|first| second_keys.iter().any(|second| first == second)),
        "hardlink aliases must share at least one cross-process lock key"
    );
    let _ = std::fs::remove_dir_all(directory);
}

#[test]
fn unix_artifact_identity_conservatively_folds_case_and_unicode_normalization() {
    assert_eq!(
        conservative_casefold_identity_key(Path::new("/generated/Bindings.rs")),
        conservative_casefold_identity_key(Path::new("/generated/bindings.rs"))
    );
    assert_eq!(
        conservative_casefold_identity_key(Path::new("/generated/\u{e9}.rs")),
        conservative_casefold_identity_key(Path::new("/generated/e\u{301}.rs"))
    );
    assert_eq!(
        conservative_casefold_identity_key(Path::new("/generated/\u{3a3}.rs")),
        conservative_casefold_identity_key(Path::new("/generated/\u{3c2}.rs"))
    );
}

#[cfg(unix)]
#[test]
fn artifact_lock_refuses_symlink_files() {
    use std::os::unix::fs::symlink;

    let directory = std::env::temp_dir().join(format!(
        "pyo3_bindgen_lock_symlink_test_{}_{}",
        std::process::id(),
        LOCK_OWNER_COUNTER.fetch_add(1, Ordering::Relaxed),
    ));
    std::fs::create_dir_all(&directory).unwrap();
    let target = directory.join("target");
    let lock = directory.join("lock");
    std::fs::write(&target, "must stay unchanged").unwrap();
    symlink(&target, &lock).unwrap();

    assert!(open_artifact_lock(&lock).is_err());
    assert_eq!(
        std::fs::read_to_string(&target).unwrap(),
        "must stay unchanged",
    );
    let _ = std::fs::remove_dir_all(directory);
}

#[cfg(windows)]
#[test]
fn artifact_lock_refuses_windows_reparse_points() {
    use std::os::windows::fs::symlink_file;

    let directory = std::env::temp_dir().join(format!(
        "pyo3_bindgen_lock_symlink_test_{}_{}",
        std::process::id(),
        LOCK_OWNER_COUNTER.fetch_add(1, Ordering::Relaxed),
    ));
    std::fs::create_dir_all(&directory).unwrap();
    let target = directory.join("target");
    let lock = directory.join("lock");
    std::fs::write(&target, "must stay unchanged").unwrap();
    if let Err(error) = symlink_file(&target, &lock) {
        let _ = std::fs::remove_dir_all(directory);
        if error.kind() == io::ErrorKind::PermissionDenied {
            return;
        }
        panic!("failed to create Windows symlink fixture: {error}");
    }

    assert!(open_artifact_lock(&lock).is_err());
    assert_eq!(
        std::fs::read_to_string(&target).unwrap(),
        "must stay unchanged",
    );
    let _ = std::fs::remove_dir_all(directory);
}
