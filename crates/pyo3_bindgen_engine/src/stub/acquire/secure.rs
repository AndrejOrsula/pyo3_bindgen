#[cfg(unix)]
#[path = "secure/unix.rs"]
mod platform;

#[cfg(windows)]
#[path = "secure/windows.rs"]
mod platform;

#[cfg(any(unix, windows))]
pub(super) use platform::{is_nofollow_symlink, open_directory_nofollow, open_regular_at};

#[cfg(not(any(unix, windows)))]
pub(super) fn open_directory_nofollow(_path: &std::path::Path) -> std::io::Result<std::fs::File> {
    Err(std::io::Error::new(
        std::io::ErrorKind::Unsupported,
        "static-stub acquisition requires race-safe no-follow directory access on this platform",
    ))
}

#[cfg(not(any(unix, windows)))]
pub(super) fn open_regular_at(
    _directory: &std::fs::File,
    _relative: &std::path::Path,
) -> std::io::Result<std::fs::File> {
    Err(std::io::Error::new(
        std::io::ErrorKind::Unsupported,
        "static-stub acquisition requires race-safe no-follow file access on this platform",
    ))
}

#[cfg(not(any(unix, windows)))]
#[must_use]
pub(super) fn is_nofollow_symlink(_error: &std::io::Error) -> bool {
    false
}
