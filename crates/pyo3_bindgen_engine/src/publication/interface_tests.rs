//! Publication session interface tests: locks, revalidation, delivery, and durability.

use super::deliver::*;
use super::identity::*;
#[cfg(windows)]
use super::lock_set::{retire_windows_artifact_lock, windows_delete_lock_on_close};
use super::locking::*;
use super::outcome::*;
use super::session::*;
use super::writers::*;
#[cfg(any(windows, all(feature = "__internal-test-hooks", unix)))]
use crate::artifact::ArtifactUpdate;
#[cfg(target_os = "linux")]
use crate::artifact::TextArtifact;
use crate::artifact::{ArtifactDurability, RustArtifact};
use crate::report::GenerationReport;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
#[cfg(unix)]
use std::time::Duration;

#[cfg(unix)]
#[test]
fn artifact_lock_directory_is_private_at_creation() {
    const CHILD_ENV: &str = "PYO3_BINDGEN_PRIVATE_LOCK_DIRECTORY_CHILD";
    const CHILD_ROLE: &str = "private-lock-directory-child-v1";
    const TEST_NAME: &str =
        "publication::interface_tests::artifact_lock_directory_is_private_at_creation";

    if std::env::var(CHILD_ENV).as_deref() == Ok(CHILD_ROLE) {
        use std::os::unix::fs::PermissionsExt;

        // SAFETY: This exact test is rerun in its own subprocess, so changing
        // the process umask cannot affect other tests or application threads.
        unsafe { libc::umask(0) };
        let parent = test_directory();
        let directory = parent.join("locks");
        let creation = create_artifact_lock_directory(&directory);
        if creation.is_err() {
            std::fs::remove_dir_all(&parent).unwrap();
        }
        creation.unwrap();
        let mode =
            std::fs::metadata(&directory).map(|metadata| metadata.permissions().mode() & 0o777);
        std::fs::remove_dir_all(&parent).unwrap();
        let mode = mode.unwrap();
        println!("private-lock-directory-child-executed mode={mode:04o}");
        assert_eq!(mode, 0o700, "new lock directory mode before repair");
        return;
    }

    let mut child = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", TEST_NAME, "--nocapture"])
        .env(CHILD_ENV, CHILD_ROLE)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let timeout = Duration::from_secs(10);
    let deadline = std::time::Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if std::time::Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(10));
            }
            Ok(None) => {
                let kill = child.kill();
                let wait = child.wait();
                panic!(
                    "private lock-directory child exceeded {timeout:?}; kill: {kill:?}; wait: {wait:?}"
                );
            }
            Err(error) => {
                let kill = child.kill();
                let wait = child.wait();
                panic!(
                    "private lock-directory child status check failed: {error}; kill: {kill:?}; wait: {wait:?}"
                );
            }
        }
    }
    let output = child.wait_with_output().unwrap();
    assert!(
        output.status.success(),
        "private lock-directory child failed\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    let marker_count = stdout
        .lines()
        .filter(|line| line.contains("private-lock-directory-child-executed mode="))
        .count();
    assert_eq!(
        marker_count, 1,
        "private lock-directory child must execute exactly once: {stdout}"
    );
}

#[cfg(unix)]
#[test]
fn artifact_lock_directory_uses_private_per_user_root() {
    use std::os::unix::fs::PermissionsExt;

    let uid = unsafe {
        // SAFETY: `geteuid` has no preconditions.
        libc::geteuid()
    };
    let locks = |root: &Path| root.join("pyo3-bindgen").join("artifact-locks");
    let directory = test_directory();
    let runtime = directory.join("runtime");
    let cache = directory.join("cache");
    std::fs::create_dir(&runtime).unwrap();
    std::fs::set_permissions(&runtime, std::fs::Permissions::from_mode(0o700)).unwrap();

    // A user-owned mode-0700 runtime directory wins.
    assert_eq!(
        artifact_lock_directory_from(Some(&runtime), Some(&cache), None, uid).unwrap(),
        locks(&runtime)
    );
    // Another owner, a missing, group/other-accessible, symlinked, or relative runtime
    // directory falls back to the cache directory.
    let invalid_runtime = directory.join("invalid-runtime");
    std::fs::create_dir(&invalid_runtime).unwrap();
    std::fs::set_permissions(&invalid_runtime, std::fs::Permissions::from_mode(0o755)).unwrap();
    let runtime_link = directory.join("runtime-link");
    std::os::unix::fs::symlink(&runtime, &runtime_link).unwrap();
    for (candidate, candidate_uid) in [
        (runtime.as_path(), uid ^ 1),
        (directory.join("absent-runtime").as_path(), uid),
        (invalid_runtime.as_path(), uid),
        (runtime_link.as_path(), uid),
        (Path::new("relative-runtime"), uid),
    ] {
        let root = artifact_lock_directory_from(Some(candidate), Some(&cache), None, candidate_uid)
            .unwrap();
        assert_eq!(root, locks(&cache), "runtime candidate {candidate:?}");
        assert!(!root.starts_with("/tmp/pyo3-bindgen-artifact-locks"));
    }
    // Without a usable XDG cache directory, `~/.cache` is used.
    for cache_candidate in [None, Some(Path::new("relative-cache"))] {
        assert_eq!(
            artifact_lock_directory_from(None, cache_candidate, Some(&directory), uid).unwrap(),
            locks(&directory.join(".cache"))
        );
    }
    assert!(artifact_lock_directory_from(None, None, None, uid).is_err());
    std::fs::remove_dir_all(directory).unwrap();
}

#[cfg(unix)]
#[test]
fn secure_lock_directory_checks_the_application_directory() {
    use std::os::unix::fs::PermissionsExt;

    let directory = test_directory();
    let application = directory.join("pyo3-bindgen");
    let locks = application.join("artifact-locks");
    create_artifact_lock_directory(&locks).unwrap();
    std::fs::set_permissions(&application, std::fs::Permissions::from_mode(0o755)).unwrap();
    secure_lock_directory(&locks).unwrap();
    let mode = |path: &Path| std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(&application), 0o700);
    assert_eq!(mode(&locks), 0o700);

    let elsewhere = directory.join("elsewhere");
    std::fs::rename(&application, &elsewhere).unwrap();
    std::os::unix::fs::symlink(&elsewhere, &application).unwrap();
    let error = secure_lock_directory(&locks).unwrap_err();
    assert!(error.contains("must not be a symbolic link"), "{error}");
    std::fs::remove_dir_all(directory).unwrap();
}

#[cfg(windows)]
#[test]
fn windows_lock_rechecks_identity_and_keeps_exclusive_access() {
    let directory = test_directory();
    let path = directory.join("lock");
    let moved = directory.join("old-lock");
    let old = open_artifact_lock_inner(&path).unwrap();
    assert!(windows_lock_matches_path(&old, &path).unwrap());
    let error = open_artifact_lock_inner(&path).unwrap_err();
    assert!(lock_is_contended(&error), "{error}");

    // FILE_SHARE_DELETE permits a rename after the exclusive open, before its
    // identity check. The acquisition check must reject that obsolete handle.
    std::fs::rename(&path, &moved).unwrap();
    assert!(!windows_lock_matches_path(&old, &path).unwrap());
    let current = open_artifact_lock_inner(&path).unwrap();
    assert!(!windows_lock_matches_path(&old, &path).unwrap());
    assert!(windows_lock_matches_path(&current, &path).unwrap());
    let error = open_artifact_lock_inner(&path).unwrap_err();
    assert!(lock_is_contended(&error), "{error}");
    drop((old, current));
    std::fs::remove_dir_all(directory).unwrap();
}

#[cfg(windows)]
#[test]
fn windows_legacy_retirement_retries_pending_deletion_and_recovers() {
    use windows_sys::Win32::Foundation::ERROR_ACCESS_DENIED;

    let directory = test_directory();
    let path = directory.join("lock");
    let lock = open_artifact_lock_inner(&path).unwrap();
    let stale_reference = open_identity_reference(&path).unwrap();
    windows_delete_lock_on_close(&lock).unwrap();
    drop(lock);
    // The stale attribute handle delays the fallback's final deletion. Even
    // though the exclusive holder closed, no new holder may enter this file.
    let error = open_artifact_lock_inner(&path).unwrap_err();
    assert_eq!(error.raw_os_error(), Some(ERROR_ACCESS_DENIED as i32));
    drop(stale_reference);
    let current = open_artifact_lock_inner(&path).unwrap();
    assert!(windows_lock_matches_path(&current, &path).unwrap());
    retire_windows_artifact_lock(&current).unwrap();
    drop(current);
    assert!(!path.exists(), "retired lock must be deleted on close");
    std::fs::remove_dir_all(directory).unwrap();
}

#[cfg(any(unix, windows))]
#[test]
fn replaced_target_with_hard_link_keeps_its_identity_lock() {
    let directory = test_directory();
    let output = directory.join("bindings.rs");
    let alias = directory.join("alias.rs");
    std::fs::write(&output, "initial").unwrap();
    let session =
        PublicationPlan::snapshot(PublicationPolicy::codegen(), None, Some(&output), None)
            .unwrap()
            .acquire()
            .unwrap();
    // A link added after acquisition must prevent retirement too.
    std::fs::hard_link(&output, &alias).unwrap();
    let path = ArtifactPath::snapshot(ArtifactPathKind::Output, &alias, &directory).unwrap();
    let key = artifact_lock_keys(&path)
        .unwrap()
        .into_iter()
        .find(|key| key.starts_with(FILE_LOCK_KEY_TAG))
        .unwrap();
    let lock_path = artifact_lock_path(&key).unwrap();
    let artifact = RustArtifact::from_tokens(quote::quote! { pub fn replacement() {} }).unwrap();
    let attempt = session.publish_output(&artifact);
    assert!(attempt.failure.is_none(), "{:?}", attempt.failure);
    drop(session);
    assert_eq!(std::fs::read_to_string(&alias).unwrap(), "initial");
    assert!(
        lock_path.exists(),
        "a live alias must retain its identity lock"
    );
    let holder = ArtifactLock::acquire(&alias, &key).unwrap();
    let error = ArtifactLock::acquire(&alias, &key).unwrap_err();
    assert!(error.contains("is locked by active process"), "{error}");
    drop(holder);
    std::fs::remove_dir_all(directory).unwrap();
}

#[cfg(any(unix, windows))]
#[test]
fn replaced_single_link_target_leaves_bounded_lock_files() {
    let directory = test_directory();
    let output = directory.join("bindings.rs");
    std::fs::write(&output, "initial").unwrap();
    let mut lock_files = std::collections::BTreeSet::new();
    // Keep every replaced inode open so the filesystem cannot reuse its number; a
    // reused number would hide lock-file growth.
    let mut replaced_inodes = Vec::new();
    let mut counts = Vec::new();
    for publication in 0..5 {
        replaced_inodes.push(open_identity_reference(&output).unwrap());
        let path = ArtifactPath::snapshot(ArtifactPathKind::Output, &output, &directory).unwrap();
        let keys = artifact_lock_keys(&path).unwrap();
        assert!(keys.iter().any(|key| key.starts_with(FILE_LOCK_KEY_TAG)));
        lock_files.extend(keys.iter().map(|key| artifact_lock_path(key).unwrap()));
        let session =
            PublicationPlan::snapshot(PublicationPolicy::codegen(), None, Some(&output), None)
                .unwrap()
                .acquire()
                .unwrap();
        let artifact = RustArtifact::from_tokens(
            format!("pub fn generation_{publication}() {{}}")
                .parse()
                .unwrap(),
        )
        .unwrap();
        let attempt = session.publish_output(&artifact);
        assert!(attempt.failure.is_none(), "{:?}", attempt.failure);
        drop(session);
        counts.push(lock_files.iter().filter(|path| path.exists()).count());
    }
    // Only the path and directory-entry lock files remain; each replaced inode's lock
    // file was retired by the session that replaced it.
    assert_eq!(
        counts,
        vec![2; 5],
        "lock files of this target per publication"
    );
    drop(replaced_inodes);
    std::fs::remove_dir_all(directory).unwrap();
}

#[cfg(any(unix, windows))]
#[test]
fn hard_link_created_after_lock_acquisition_still_conflicts() {
    let directory = test_directory();
    let output = directory.join("bindings.rs");
    let alias = directory.join("alias.rs");
    std::fs::write(&output, "single link").unwrap();
    let first = PublicationPlan::snapshot(PublicationPolicy::cli(), None, Some(&output), None)
        .unwrap()
        .acquire()
        .unwrap();

    std::fs::hard_link(&output, &alias).unwrap();
    let second = PublicationPlan::snapshot(PublicationPolicy::cli(), None, Some(&alias), None)
        .unwrap()
        .acquire();

    let error = second.expect_err("a later hard-link alias must share the inode lock");
    assert!(error.contains("is locked by active process"), "{error}");
    drop(first);
    std::fs::remove_dir_all(directory).unwrap();
}

#[test]
fn open_ir_handles_have_independent_offsets() {
    let directory = test_directory();
    let input = directory.join("schema.json");
    std::fs::write(&input, "0123456789").unwrap();
    let session = PublicationPlan::snapshot(PublicationPolicy::cli(), Some(&input), None, None)
        .unwrap()
        .acquire()
        .unwrap();

    let mut first = session.open_ir().unwrap();
    let mut prefix = [0_u8; 4];
    io::Read::read_exact(&mut first, &mut prefix).unwrap();
    let mut second = session.open_ir().unwrap();
    let mut whole = String::new();
    io::Read::read_to_string(&mut second, &mut whole).unwrap();
    let mut rest = String::new();
    io::Read::read_to_string(&mut first, &mut rest).unwrap();

    assert_eq!(&prefix, b"0123");
    assert_eq!(whole, "0123456789");
    assert_eq!(rest, "456789");
    drop(session);
    std::fs::remove_dir_all(directory).unwrap();
}

#[test]
fn open_ir_fails_closed_when_the_snapshot_was_not_pinned() {
    let directory = test_directory();
    let input = directory.join("schema.json");
    std::fs::write(&input, "{}").unwrap();
    let mut session = PublicationPlan::snapshot(PublicationPolicy::cli(), Some(&input), None, None)
        .unwrap()
        .acquire()
        .unwrap();
    let path = session.paths.ir.as_mut().unwrap();
    assert!(path.snapshot_pin.is_some());
    path.snapshot_pin = None;

    let error = session
        .open_ir()
        .expect_err("an unpinned snapshot must not accept a matching identity");
    assert!(
        matches!(&error, IrArtifactOpenError::Revalidation(message) if message.contains("could not be pinned")),
        "{error}"
    );
    let error = session
        .open_text_input()
        .expect_err("text input must not accept an unpinned snapshot either");
    assert!(
        matches!(&error, IrArtifactOpenError::Revalidation(message) if message.contains("could not be pinned")),
        "{error}"
    );
    let path = session.paths.ir.as_ref().unwrap();
    let message = path
        .revalidate_file_identity(path.absolute())
        .expect_err("identity revalidation must not trust an unpinned snapshot");
    assert!(message.contains("could not be pinned"), "{message}");
    drop(session);
    std::fs::remove_dir_all(directory).unwrap();
}

#[cfg(unix)]
#[test]
fn open_ir_follows_an_unchanged_symlink_and_rejects_a_retargeted_one() {
    let directory = test_directory();
    let target = directory.join("schema.json");
    let other = directory.join("other.json");
    let link = directory.join("link.json");
    std::fs::write(&target, "snapshot").unwrap();
    std::fs::write(&other, "other").unwrap();
    std::os::unix::fs::symlink(&target, &link).unwrap();
    let session = PublicationPlan::snapshot(PublicationPolicy::cli(), Some(&link), None, None)
        .unwrap()
        .acquire()
        .unwrap();

    let mut contents = String::new();
    io::Read::read_to_string(&mut session.open_ir().unwrap(), &mut contents).unwrap();
    assert_eq!(contents, "snapshot");

    std::fs::remove_file(&link).unwrap();
    std::os::unix::fs::symlink(&other, &link).unwrap();
    assert!(matches!(
        session.open_ir(),
        Err(IrArtifactOpenError::Revalidation(_))
    ));
    drop(session);
    std::fs::remove_dir_all(directory).unwrap();
}

#[cfg(any(unix, windows))]
#[test]
fn session_publication_sweeps_stale_staging_file_of_killed_writer() {
    let directory = test_directory();
    let output = directory.join("bindings.rs");
    std::fs::write(&output, "old").unwrap();
    let namespace = locked_staging_namespace().unwrap();
    let stale = directory.join(crate::artifact::staging_file_name(
        crate::artifact::StagingScope::Locked {
            namespace: &namespace,
        },
        std::ffi::OsStr::new("bindings.rs"),
        0xdead,
        1,
        1,
    ));
    std::fs::write(&stale, "partial staging from a killed writer").unwrap();
    let session = PublicationPlan::snapshot(PublicationPolicy::cli(), None, Some(&output), None)
        .unwrap()
        .acquire()
        .unwrap();

    let artifact = RustArtifact::from_tokens(quote::quote! { pub fn fresh() {} }).unwrap();
    let attempt = session.publish_output(&artifact);

    assert!(attempt.failure.is_none(), "{:?}", attempt.failure);
    assert!(!stale.exists(), "stale staging file survived publication");
    drop(session);
    std::fs::remove_dir_all(directory).unwrap();
}

#[test]
fn session_publication_sweeps_staging_file_left_by_an_aborted_writer() {
    const CHILD_ENV: &str = "PYO3_BINDGEN_ABORTED_WRITER_CHILD";
    const CHILD_ROLE: &str = "aborted-writer-child-v1";
    const DIRECTORY_ENV: &str = "PYO3_BINDGEN_ABORTED_WRITER_DIRECTORY";
    const TEST_NAME: &str = "publication::interface_tests::session_publication_sweeps_staging_file_left_by_an_aborted_writer";

    if std::env::var(CHILD_ENV).as_deref() == Ok(CHILD_ROLE) {
        let directory = std::env::var_os(DIRECTORY_ENV).unwrap();
        let output = PathBuf::from(directory).join("bindings.rs");
        let session =
            PublicationPlan::snapshot(PublicationPolicy::cli(), None, Some(&output), None)
                .unwrap()
                .acquire()
                .unwrap();
        crate::artifact::inject_staging_abort();
        let artifact = RustArtifact::from_tokens(quote::quote! { pub fn lost() {} }).unwrap();
        let attempt = session.publish_output(&artifact);
        panic!("the staged write was expected to abort the process: {attempt:?}");
    }

    let directory = test_directory();
    let output = directory.join("bindings.rs");
    std::fs::write(&output, "old").unwrap();
    let status = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", TEST_NAME, "--nocapture", "--test-threads=1"])
        .env(CHILD_ENV, CHILD_ROLE)
        .env(DIRECTORY_ENV, &directory)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .unwrap();
    assert!(!status.success(), "the writer was expected to abort");
    let names = |directory: &Path| {
        let mut names = std::fs::read_dir(directory)
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect::<Vec<_>>();
        names.sort();
        names
    };
    let left = names(&directory);
    assert_eq!(left.len(), 2, "aborted writer left {left:?}");
    assert_eq!(std::fs::read(&output).unwrap(), b"old");

    let session = PublicationPlan::snapshot(PublicationPolicy::cli(), None, Some(&output), None)
        .unwrap()
        .acquire()
        .unwrap();
    let artifact = RustArtifact::from_tokens(quote::quote! { pub fn fresh() {} }).unwrap();
    let attempt = session.publish_output(&artifact);

    assert!(attempt.failure.is_none(), "{:?}", attempt.failure);
    assert_eq!(names(&directory), [std::ffi::OsString::from("bindings.rs")]);
    drop(session);
    std::fs::remove_dir_all(directory).unwrap();
}

#[cfg(unix)]
#[test]
fn open_ir_rejects_fifo_replaced_after_snapshot_without_blocking() {
    const CHILD_ENV: &str = "PYO3_BINDGEN_IR_FIFO_REPLACEMENT_CHILD";
    const CHILD_ROLE: &str = "ir-fifo-replacement-child-v1";
    const TEST_NAME: &str = "publication::interface_tests::open_ir_rejects_fifo_replaced_after_snapshot_without_blocking";

    if std::env::var(CHILD_ENV).as_deref() == Ok(CHILD_ROLE) {
        let directory = test_directory();
        let input = directory.join("schema.json");
        std::fs::write(&input, "snapshot").unwrap();
        let session = PublicationPlan::snapshot(PublicationPolicy::cli(), Some(&input), None, None)
            .unwrap()
            .acquire()
            .unwrap();
        std::fs::remove_file(&input).unwrap();
        let path = std::ffi::CString::new(input.as_os_str().as_encoded_bytes()).unwrap();
        // SAFETY: `path` owns a NUL-terminated CString that remains alive through this
        // synchronous call, and `0o600` passes the FIFO permission bits to mkfifo.
        assert_eq!(unsafe { libc::mkfifo(path.as_ptr(), 0o600) }, 0);
        assert!(matches!(
            session.open_ir(),
            Err(IrArtifactOpenError::Revalidation(_))
        ));
        drop(session);
        std::fs::remove_dir_all(directory).unwrap();
        return;
    }

    let mut child = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", TEST_NAME, "--nocapture"])
        .env(CHILD_ENV, CHILD_ROLE)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let timeout = Duration::from_secs(5);
    let deadline = std::time::Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if std::time::Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(10));
            }
            Ok(None) => {
                let kill = child.kill();
                let wait = child.wait();
                panic!("IR replacement child exceeded {timeout:?}; kill: {kill:?}; wait: {wait:?}");
            }
            Err(error) => panic!("IR replacement child status check failed: {error}"),
        }
    }
    let output = child.wait_with_output().unwrap();
    assert!(
        output.status.success(),
        "IR replacement child failed\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    );
}

#[cfg(unix)]
#[test]
fn session_release_unlocks_despite_duplicated_descriptors() {
    let directory = test_directory();
    let output = directory.join("inherited.rs");
    let key = output.as_os_str().as_encoded_bytes();
    let acquire = || ArtifactLock::acquire(&output, key);
    let lock = acquire().unwrap();
    // dup and fork retain the same open file description. Keep duplicates alive
    // to deterministically model a concurrent child that has not reached exec.
    let inherited = lock.file.try_clone().unwrap();
    assert!(
        acquire().is_err(),
        "a live session must still exclude writers"
    );
    drop(lock);
    let next = acquire().expect("session release must not wait for an unrelated child");
    drop(inherited);
    assert!(
        acquire().is_err(),
        "closing old copies must not release the new lock"
    );
    drop(next);
    drop(acquire().unwrap());
    std::fs::remove_dir_all(directory).unwrap();
}

#[cfg(unix)]
#[test]
fn inherited_guard_does_not_unlock_the_acquiring_process() {
    let directory = test_directory();
    let output = directory.join("parent.rs");
    let key = output.as_os_str().as_encoded_bytes();
    let parent = ArtifactLock::acquire(&output, key).unwrap();
    // Model a guard copied by fork: the descriptor is shared, but the
    // acquiring PID differs from the process dropping the inherited copy.
    let inherited = ArtifactLock {
        file: parent.file.try_clone().unwrap(),
        owner_pid: std::process::id().wrapping_add(1),
        path: parent.path.clone(),
    };
    drop(inherited);
    assert!(ArtifactLock::acquire(&output, key).is_err());
    drop(parent);
    drop(ArtifactLock::acquire(&output, key).unwrap());
    std::fs::remove_dir_all(directory).unwrap();
}

#[cfg(target_os = "linux")]
fn retained_reference_count(identity: &[u8]) -> usize {
    std::fs::read_dir("/proc/self/fd")
        .unwrap()
        .filter_map(Result::ok)
        .filter(|entry| {
            entry
                .path()
                .metadata()
                .is_ok_and(|metadata| unix_file_identity(&metadata) == identity)
        })
        .count()
}

#[cfg(target_os = "linux")]
#[test]
fn identity_lock_retains_replaced_object_until_session_release() {
    let directory = test_directory();
    let output = directory.join("retained.rs");
    let report = directory.join("report.json");
    let analysis = directory.join("analysis.json");
    let mut identities = Vec::new();
    for path in [&output, &report, &analysis] {
        std::fs::write(path, "old contents").unwrap();
        identities.push(existing_file_identity(path).unwrap().unwrap());
    }
    identities.push(existing_file_identity(&directory).unwrap().unwrap());
    // Prevent unrelated concurrent tests from reusing these identities after drop.
    // One witness per object remains; the session must add and then release its own.
    let witnesses: Vec<_> = [&output, &report, &analysis, &directory]
        .into_iter()
        .map(|path| open_identity_reference(path).unwrap())
        .collect();
    let session = PublicationPlan::snapshot_with_analysis(
        PublicationPolicy::cli(),
        None,
        Some(&output),
        Some(&report),
        &analysis,
    )
    .unwrap()
    .acquire()
    .unwrap();
    let artifact = RustArtifact::from_tokens(quote::quote! { pub fn replacement() {} }).unwrap();
    let attempt = session.publish_output(&artifact);
    assert!(
        attempt.failure.is_none(),
        "publishing with an unreadable old destination failed: {:?}",
        attempt.failure
    );
    assert!(
        session
            .publish_report(&GenerationReport::empty())
            .failure
            .is_none()
    );
    assert!(
        session
            .publish_analysis(&TextArtifact::new("{}".to_owned()))
            .failure()
            .is_none()
    );
    let unrelated = directory.join("unrelated.rs");
    std::fs::write(&unrelated, "unrelated contents").unwrap();
    let independent =
        PublicationPlan::snapshot(PublicationPolicy::cli(), None, Some(&unrelated), None)
            .unwrap()
            .acquire()
            .unwrap();
    drop(independent);
    std::fs::remove_dir_all(&directory).unwrap();
    for identity in &identities {
        assert!(
            retained_reference_count(identity) > 1,
            "write objects and parents must stay alive while identity locks are held"
        );
    }
    drop(session);
    for identity in &identities {
        assert_eq!(
            retained_reference_count(identity),
            1,
            "session drop must leave only the test witness"
        );
    }
    drop(witnesses);
}

#[cfg(target_os = "linux")]
#[test]
fn identity_reference_does_not_require_destination_read_permission() {
    use std::os::unix::fs::PermissionsExt;
    let directory = test_directory();
    let output = directory.join("unreadable.rs");
    std::fs::write(&output, "old contents").unwrap();
    std::fs::set_permissions(&output, std::fs::Permissions::from_mode(0o000)).unwrap();
    let old_identity = existing_file_identity(&output).unwrap().unwrap();
    let witness = open_identity_reference(&output).unwrap();
    let session = PublicationPlan::snapshot(PublicationPolicy::cli(), None, Some(&output), None)
        .unwrap()
        .acquire()
        .unwrap();
    let artifact = RustArtifact::from_tokens(quote::quote! { pub fn replacement() {} }).unwrap();
    assert!(retained_reference_count(&old_identity) > 1);
    let attempt = session.publish_output(&artifact);
    assert!(retained_reference_count(&old_identity) > 1);
    let current_identity = existing_file_identity(&output).unwrap().unwrap();
    if matches!(attempt.delivery, DeliveryState::Published(_)) {
        assert_ne!(current_identity, old_identity);
    } else {
        assert_eq!(
            attempt.failure.as_ref().map(|failure| failure.code),
            Some(OperationCode::OutputWriteFailed),
            "destination metadata denial must stop replacement"
        );
        assert_eq!(current_identity, old_identity);
    }
    assert_eq!(
        std::fs::metadata(&output).unwrap().permissions().mode() & 0o777,
        0
    );
    drop(session);
    assert_eq!(retained_reference_count(&old_identity), 1);
    drop(witness);
    std::fs::remove_dir_all(directory).unwrap();
}

#[cfg(target_os = "linux")]
#[test]
fn failed_lock_acquisition_releases_references_and_partial_locks() {
    let directory = test_directory();
    let output = directory.join("contended.rs");
    std::fs::write(&output, "old contents").unwrap();
    let old_identity = existing_file_identity(&output).unwrap().unwrap();
    let parent_identity = existing_file_identity(&directory).unwrap().unwrap();
    let plan =
        PublicationPlan::snapshot(PublicationPolicy::cli(), None, Some(&output), None).unwrap();
    let mut keys = artifact_lock_keys(plan.paths.output.as_ref().unwrap()).unwrap();
    keys.sort();
    // Hold the last legacy key so acquisition must release earlier locks on failure.
    let blocker = ArtifactLock::acquire(&output, keys.last().unwrap()).unwrap();
    assert!(plan.acquire().is_err());
    assert_eq!(retained_reference_count(&old_identity), 0);
    assert_eq!(retained_reference_count(&parent_identity), 0);
    drop(blocker);
    let released = PublicationPlan::snapshot(PublicationPolicy::cli(), None, Some(&output), None)
        .unwrap()
        .acquire()
        .unwrap();
    drop(released);
    std::fs::remove_dir_all(directory).unwrap();
}

static DIRECTORY_COUNTER: AtomicU64 = AtomicU64::new(0);

fn test_directory() -> PathBuf {
    let path = std::env::temp_dir().join(format!(
        "pyo3_bindgen_publication_interface_{}_{}",
        std::process::id(),
        DIRECTORY_COUNTER.fetch_add(1, Ordering::Relaxed),
    ));
    std::fs::create_dir_all(&path).unwrap();
    path
}

#[test]
fn codegen_policy_rejects_non_output_artifacts() {
    let output = Path::new("bindings.rs");
    let report = Path::new("report.json");
    assert!(PublicationPlan::snapshot(PublicationPolicy::codegen(), None, None, None).is_err());
    assert!(
        PublicationPlan::snapshot(
            PublicationPolicy::codegen(),
            None,
            Some(output),
            Some(report),
        )
        .is_err()
    );
}

#[cfg(any(unix, windows))]
#[test]
fn unchanged_comparison_rejects_a_replaced_open_handle() {
    let directory = test_directory();
    let output = directory.join("bindings.rs");
    std::fs::write(&output, b"same bytes").unwrap();
    let session = PublicationPlan::snapshot(PublicationPolicy::cli(), None, Some(&output), None)
        .unwrap()
        .acquire()
        .unwrap();
    let file = crate::artifact::open_regular_file(&output, true).unwrap();
    session.revalidate_output_handle(&file, &output).unwrap();
    std::fs::rename(&output, directory.join("old.rs")).unwrap();
    std::fs::write(&output, b"same bytes").unwrap();
    assert!(
        session
            .revalidate_output_handle(&file, &output)
            .unwrap_err()
            .contains("changed file identity")
    );
    drop(file);
    drop(session);
    std::fs::remove_dir_all(directory).unwrap();
}

#[cfg(windows)]
#[test]
fn unchanged_read_only_output_is_accepted() {
    let directory = test_directory();
    let output = directory.join("read-only.rs");
    let artifact = RustArtifact::from_tokens(quote::quote!(
        pub fn unchanged() {}
    ))
    .unwrap();
    artifact.write(&output).unwrap();
    let mut permissions = std::fs::metadata(&output).unwrap().permissions();
    permissions.set_readonly(true);
    std::fs::set_permissions(&output, permissions).unwrap();
    let session = PublicationPlan::snapshot(PublicationPolicy::cli(), None, Some(&output), None)
        .unwrap()
        .acquire()
        .unwrap();

    let (attempt, update) = session.publish_output_if_changed(&artifact);

    assert_eq!(update, Some(ArtifactUpdate::Unchanged));
    assert!(matches!(attempt.delivery, DeliveryState::Published(_)));
    assert_ne!(
        attempt.failure.as_ref().map(|failure| failure.code),
        Some(OperationCode::OutputCheckFailed)
    );
    drop(session);
    std::fs::remove_dir_all(directory).unwrap();
}

#[cfg(all(feature = "__internal-test-hooks", any(unix, windows)))]
#[test]
fn unchanged_publication_keeps_each_callers_durability_policy() {
    let directory = test_directory();
    let output = directory.join("bindings.rs");
    let artifact = RustArtifact::from_tokens(quote::quote!(
        pub fn unchanged() {}
    ))
    .unwrap();
    artifact.write(&output).unwrap();
    let before = std::fs::metadata(&output).unwrap().modified().unwrap();
    for policy in [PublicationPolicy::Cli, PublicationPolicy::Codegen] {
        for fault in [
            TestPublicationFailure::NotPublished,
            TestPublicationFailure::DirectorySyncFailed,
            TestPublicationFailure::PlatformUnsupported,
        ] {
            let session = PublicationPlan::snapshot(policy, None, Some(&output), None)
                .unwrap()
                .acquire()
                .unwrap();
            inject_output_publication_failure_once(fault);
            let (attempt, update) = session.publish_output_if_changed(&artifact);
            assert_eq!(update, Some(ArtifactUpdate::Unchanged));
            match fault {
                TestPublicationFailure::NotPublished => {
                    assert_eq!(
                        attempt.failure.unwrap().code,
                        OperationCode::OutputWriteFailed
                    );
                    assert!(matches!(
                        attempt.delivery,
                        DeliveryState::NotPublished { .. }
                    ));
                }
                TestPublicationFailure::DirectorySyncFailed => {
                    assert_eq!(
                        attempt.failure.unwrap().code,
                        OperationCode::OutputDurabilityFailed
                    );
                    assert!(matches!(
                        attempt.delivery,
                        DeliveryState::Published(DeliveryReceipt {
                            durability: DeliveryDurability::DirectorySyncFailed { .. },
                            ..
                        })
                    ));
                }
                TestPublicationFailure::PlatformUnsupported => {
                    assert_eq!(
                        attempt.failure.map(|failure| failure.code),
                        (policy == PublicationPolicy::Cli)
                            .then_some(OperationCode::OutputDurabilityFailed)
                    );
                    assert!(matches!(
                        attempt.delivery,
                        DeliveryState::Published(DeliveryReceipt {
                            durability: DeliveryDurability::PlatformUnsupported,
                            ..
                        })
                    ));
                }
            }
            assert_eq!(std::fs::read(&output).unwrap(), artifact.bytes());
            assert_eq!(
                std::fs::metadata(&output).unwrap().modified().unwrap(),
                before
            );
        }
    }
    std::fs::remove_dir_all(directory).unwrap();
}

#[test]
fn session_owns_locked_output_and_report_delivery() {
    let directory = test_directory();
    let output = directory.join("bindings.rs");
    let report_path = directory.join("report.json");
    let session = PublicationPlan::snapshot(
        PublicationPolicy::cli(),
        None,
        Some(&output),
        Some(&report_path),
    )
    .unwrap()
    .acquire()
    .unwrap();
    assert_eq!(session.policy(), PublicationPolicy::Cli);

    let artifact = RustArtifact::from_tokens(quote::quote! {
        pub fn generated() -> bool { true }
    })
    .unwrap();
    let output_attempt = session.publish_output(&artifact);
    if cfg!(unix) {
        assert!(output_attempt.failure.is_none());
    } else {
        assert_eq!(
            output_attempt.failure.as_ref().map(|failure| failure.code),
            Some(OperationCode::OutputDurabilityFailed)
        );
    }
    let DeliveryState::Published(output_receipt) = &output_attempt.delivery else {
        panic!(
            "output must retain a published receipt: {:?}",
            output_attempt.delivery
        );
    };
    assert_eq!(output_receipt.kind, DeliveryKind::OutputFile);
    assert_eq!(output_receipt.hash, artifact.hash());
    assert_eq!(output_receipt.bytes, artifact.len());
    let expected_durability = if cfg!(unix) {
        DeliveryDurability::DirectorySynchronized
    } else {
        DeliveryDurability::PlatformUnsupported
    };
    assert_eq!(output_receipt.durability, expected_durability);

    let report = GenerationReport::empty();
    let report_attempt = session.publish_report(&report);
    if cfg!(unix) {
        assert!(report_attempt.failure.is_none());
    } else {
        assert_eq!(
            report_attempt.failure.as_ref().map(|failure| failure.code),
            Some(OperationCode::ReportDurabilityFailed)
        );
    }
    let DeliveryState::Published(report_receipt) = &report_attempt.delivery else {
        panic!(
            "report must retain a published receipt: {:?}",
            report_attempt.delivery
        );
    };
    assert_eq!(report_receipt.kind, DeliveryKind::Report);
    assert_eq!(report_receipt.durability, expected_durability);
    drop(session);

    assert_eq!(std::fs::read(&output).unwrap(), artifact.bytes());
    let report_bytes = std::fs::read(&report_path).unwrap();
    assert_eq!(report_receipt.bytes, report_bytes.len());
    assert_eq!(report_receipt.hash, crate::stable_hash(&report_bytes));
    let decoded: GenerationReport = serde_json::from_slice(&report_bytes).unwrap();
    assert_eq!(decoded, report);
    std::fs::remove_dir_all(&directory).unwrap();
}

#[test]
fn artifact_lock_set_emits_aggregate_counts() {
    const CHILD_ENV: &str = "PYO3_BINDGEN_LOCK_SUMMARY_CHILD";
    const CHILD_ROLE: &str = "pyo3-bindgen-lock-summary-child-v1";
    const TEST_NAME: &str =
        "publication::interface_tests::artifact_lock_set_emits_aggregate_counts";

    if std::env::var(CHILD_ENV).as_deref() == Ok(CHILD_ROLE) {
        let subscriber = tracing_subscriber::fmt()
            .with_max_level(tracing::Level::DEBUG)
            .without_time()
            .with_target(false)
            // The parent asserts plain-text `key=value` substrings; ANSI styling would split
            // them, and the default depends on ambient `NO_COLOR`/`FORCE_COLOR`.
            .with_ansi(false)
            .with_writer(io::stderr)
            .finish();
        let _subscriber = tracing::subscriber::set_default(subscriber);
        let directory = test_directory();
        let output = directory.join("bindings.rs");
        let report = directory.join("report.json");
        let session =
            PublicationPlan::snapshot(PublicationPolicy::cli(), None, Some(&output), Some(&report))
                .unwrap()
                .acquire()
                .unwrap();
        drop(session);
        std::fs::remove_dir_all(directory).unwrap();
        return;
    }

    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", TEST_NAME, "--nocapture"])
        .env(CHILD_ENV, CHILD_ROLE)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "lock-summary child failed\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    let summaries = stderr
        .lines()
        .filter(|line| line.contains("artifact lock set acquired"))
        .collect::<Vec<_>>();
    assert_eq!(
        summaries.len(),
        1,
        "lock child must emit exactly one summary: {stderr}"
    );
    let summary = summaries[0];
    for field in ["requested_targets=2", "lock_count="] {
        assert!(summary.contains(field), "missing {field:?}: {summary}");
    }
}

#[test]
fn session_exposes_owned_target_descriptors_and_opens_owned_ir() {
    let directory = test_directory();
    let ir_path = directory.join("schema.json");
    let output_path = directory.join("bindings.rs");
    let report_path = directory.join("report.json");
    std::fs::write(&ir_path, "{\"modules\":[]}").unwrap();

    let plan = PublicationPlan::snapshot(
        PublicationPolicy::cli(),
        Some(&ir_path),
        Some(&output_path),
        Some(&report_path),
    )
    .unwrap();
    let plan_targets = plan.targets();
    assert_eq!(
        plan_targets.ir().unwrap().requested_path(),
        ir_path.as_path()
    );
    assert_eq!(plan_targets.output().unwrap().path(), output_path.as_path());
    assert_eq!(plan_targets.report().unwrap().path(), report_path.as_path());
    assert!(plan_targets.ir().unwrap().was_present_at_snapshot());

    let session = plan.acquire().unwrap();
    let mut opened = session.open_ir().unwrap();
    let mut contents = String::new();
    io::Read::read_to_string(&mut opened, &mut contents).unwrap();
    assert_eq!(contents, "{\"modules\":[]}");
    let session_targets = session.targets();
    assert_eq!(session_targets.ir().unwrap().requested_path(), ir_path);
    assert_eq!(session_targets.output().unwrap().path(), output_path);
    assert_eq!(session_targets.report().unwrap().path(), report_path);

    std::fs::remove_dir_all(&directory).unwrap();
}

#[test]
fn cli_output_platform_unsupported_is_a_typed_durability_failure() {
    let artifact = RustArtifact::from_tokens(quote::quote! {
        pub fn generated() -> bool { true }
    })
    .unwrap();
    let attempt = output_attempt(
        PublicationPolicy::Cli,
        Path::new("bindings.rs"),
        artifact.as_text(),
        Ok(crate::artifact::ArtifactWriteReceipt {
            durability: ArtifactDurability::PlatformUnsupported,
        }),
        OperationCode::OutputWriteFailed,
        OperationCode::OutputPublicationUncertain,
        OperationCode::OutputDurabilityFailed,
    );

    assert!(matches!(
        attempt.delivery,
        DeliveryState::Published(DeliveryReceipt {
            durability: DeliveryDurability::PlatformUnsupported,
            ..
        })
    ));
    assert_eq!(
        attempt.failure.as_ref().map(|failure| failure.code),
        Some(OperationCode::OutputDurabilityFailed)
    );
}

#[test]
fn unsupported_durability_mapping_is_cli_only_and_typed_by_delivery_kind() {
    let output_failure = unsupported_durability_failure(
        PublicationPolicy::Cli,
        DeliveryKind::OutputFile,
        Path::new("bindings.rs"),
    )
    .unwrap();
    assert_eq!(output_failure.code, OperationCode::OutputDurabilityFailed);

    let report_failure = unsupported_durability_failure(
        PublicationPolicy::Cli,
        DeliveryKind::Report,
        Path::new("report.json"),
    )
    .unwrap();
    assert_eq!(report_failure.code, OperationCode::ReportDurabilityFailed);

    assert!(
        unsupported_durability_failure(
            PublicationPolicy::Codegen,
            DeliveryKind::OutputFile,
            Path::new("bindings.rs"),
        )
        .is_none()
    );
    assert!(
        unsupported_durability_failure(
            PublicationPolicy::Codegen,
            DeliveryKind::Report,
            Path::new("report.json"),
        )
        .is_none()
    );
    assert!(
        unsupported_durability_failure(
            PublicationPolicy::Cli,
            DeliveryKind::StandardOutput,
            Path::new("stdout"),
        )
        .is_none()
    );
}

#[cfg(feature = "__internal-test-hooks")]
#[test]
fn codegen_policy_keeps_platform_unsupported_as_success() {
    let directory = test_directory();
    let output = directory.join("bindings.rs");
    inject_output_publication_failure_once(TestPublicationFailure::PlatformUnsupported);
    let publication =
        PublicationPlan::snapshot(PublicationPolicy::Codegen, None, Some(&output), None)
            .unwrap()
            .acquire()
            .unwrap();
    let artifact = RustArtifact::from_tokens(quote::quote! {
        pub fn generated() -> bool { true }
    })
    .unwrap();

    let attempt = publication.publish_output(&artifact);

    assert!(attempt.failure.is_none());
    assert!(matches!(
        attempt.delivery,
        DeliveryState::Published(DeliveryReceipt {
            durability: DeliveryDurability::PlatformUnsupported,
            ..
        })
    ));
    assert!(output.exists());
    let _ = std::fs::remove_dir_all(directory);
}
