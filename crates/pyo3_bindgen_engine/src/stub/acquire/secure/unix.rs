//! Unix descriptor-relative, no-follow filesystem primitives for static-stub acquisition.
//!
//! Safe `std::fs` APIs cannot open each child relative to a retained directory handle
//! while atomically refusing symlinks. Path-based checks followed by opens permit a
//! concurrent rename or symlink swap. These syscalls pin each directory step and apply
//! `O_NOFOLLOW` at the open boundary; the safe parent retains ownership and policy.

use std::fs::File;
use std::path::{Component, Path};

fn openat_nofollow(
    directory: &File,
    name: &std::ffi::OsStr,
    flags: libc::c_int,
) -> std::io::Result<File> {
    use std::ffi::CString;
    use std::os::fd::{AsRawFd, FromRawFd};
    use std::os::unix::ffi::OsStrExt;
    let name = CString::new(name.as_bytes())
        .map_err(|_| std::io::Error::from(std::io::ErrorKind::InvalidInput))?;
    // SAFETY: `directory` owns a live directory descriptor and `name` is NUL-terminated.
    let fd = unsafe { libc::openat(directory.as_raw_fd(), name.as_ptr(), flags, 0) };
    if fd < 0 {
        let error = std::io::Error::last_os_error();
        if error.raw_os_error() == Some(libc::ENOTDIR) {
            let mut metadata = std::mem::MaybeUninit::<libc::stat>::uninit();
            // SAFETY: the pointer is writable and `name` is NUL-terminated.
            let result = unsafe {
                libc::fstatat(
                    directory.as_raw_fd(),
                    name.as_ptr(),
                    metadata.as_mut_ptr(),
                    libc::AT_SYMLINK_NOFOLLOW,
                )
            };
            if result == 0 {
                // SAFETY: `fstatat` initialized metadata after returning success.
                let metadata = unsafe { metadata.assume_init() };
                if metadata.st_mode & libc::S_IFMT == libc::S_IFLNK {
                    return Err(std::io::Error::from_raw_os_error(libc::ELOOP));
                }
            }
        }
        return Err(error);
    }
    // SAFETY: `fd` is a new descriptor and ownership transfers to `File`.
    Ok(unsafe { File::from_raw_fd(fd) })
}

pub(in crate::stub::acquire) fn open_directory_nofollow(path: &Path) -> std::io::Result<File> {
    use std::ffi::CString;
    use std::os::fd::FromRawFd;

    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()?.join(path)
    };
    let root_name = CString::new("/").expect("literal has no NUL");
    // SAFETY: `root_name` is NUL-terminated; the returned descriptor is checked below.
    let root_fd = unsafe {
        libc::open(
            root_name.as_ptr(),
            libc::O_RDONLY | libc::O_CLOEXEC | libc::O_DIRECTORY,
        )
    };
    if root_fd < 0 {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: `root_fd` is a new descriptor and ownership transfers to `File`.
    let mut directory = unsafe { File::from_raw_fd(root_fd) };
    for component in absolute.components() {
        match component {
            Component::RootDir | Component::CurDir => {}
            Component::Normal(part) => {
                directory = openat_nofollow(
                    &directory,
                    part,
                    libc::O_RDONLY | libc::O_CLOEXEC | libc::O_DIRECTORY | libc::O_NOFOLLOW,
                )?;
            }
            Component::ParentDir => {
                directory = openat_nofollow(
                    &directory,
                    std::ffi::OsStr::new(".."),
                    libc::O_RDONLY | libc::O_CLOEXEC | libc::O_DIRECTORY | libc::O_NOFOLLOW,
                )?;
            }
            Component::Prefix(_) => {
                return Err(std::io::Error::from(std::io::ErrorKind::InvalidInput));
            }
        }
    }
    Ok(directory)
}

pub(in crate::stub::acquire) fn open_regular_at(
    directory: &File,
    relative: &Path,
) -> std::io::Result<File> {
    let components = relative
        .components()
        .map(|component| match component {
            Component::Normal(part) => Ok(part),
            _ => Err(std::io::Error::from(std::io::ErrorKind::InvalidInput)),
        })
        .collect::<Result<Vec<_>, _>>()?;
    let (last, parents) = components
        .split_last()
        .ok_or_else(|| std::io::Error::from(std::io::ErrorKind::InvalidInput))?;
    let mut current = directory.try_clone()?;
    for parent in parents {
        current = openat_nofollow(
            &current,
            parent,
            libc::O_RDONLY | libc::O_CLOEXEC | libc::O_DIRECTORY | libc::O_NOFOLLOW,
        )?;
    }
    let file = openat_nofollow(
        &current,
        last,
        libc::O_RDONLY | libc::O_CLOEXEC | libc::O_NOFOLLOW | libc::O_NONBLOCK,
    )?;
    if !file.metadata()?.is_file() {
        return Err(std::io::Error::from(std::io::ErrorKind::InvalidInput));
    }
    Ok(file)
}

#[must_use]
pub(in crate::stub::acquire) fn is_nofollow_symlink(error: &std::io::Error) -> bool {
    error.raw_os_error() == Some(libc::ELOOP)
}
