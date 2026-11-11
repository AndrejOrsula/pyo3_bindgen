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

const DIRECTORY_FLAGS: libc::c_int =
    libc::O_RDONLY | libc::O_CLOEXEC | libc::O_DIRECTORY | libc::O_NOFOLLOW;
const REGULAR_FILE_FLAGS: libc::c_int =
    libc::O_RDONLY | libc::O_CLOEXEC | libc::O_NOFOLLOW | libc::O_NONBLOCK;

fn invalid_input() -> std::io::Error {
    std::io::Error::from(std::io::ErrorKind::InvalidInput)
}

fn open_root() -> std::io::Result<File> {
    use std::os::fd::FromRawFd;
    // SAFETY: the literal is NUL-terminated; the returned descriptor is checked below.
    let root_fd = unsafe {
        libc::open(
            c"/".as_ptr(),
            libc::O_RDONLY | libc::O_CLOEXEC | libc::O_DIRECTORY,
        )
    };
    if root_fd < 0 {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: `root_fd` is a new descriptor and ownership transfers to `File`.
    Ok(unsafe { File::from_raw_fd(root_fd) })
}

/// The directory entry one absolute-path component opens, if any.
fn directory_step(component: Component<'_>) -> std::io::Result<Option<&std::ffi::OsStr>> {
    match component {
        Component::RootDir | Component::CurDir => Ok(None),
        Component::Normal(part) => Ok(Some(part)),
        Component::ParentDir => Ok(Some(std::ffi::OsStr::new(".."))),
        Component::Prefix(_) => Err(invalid_input()),
    }
}

pub(in crate::stub::acquire) fn open_directory_nofollow(path: &Path) -> std::io::Result<File> {
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()?.join(path)
    };
    let mut directory = open_root()?;
    for component in absolute.components() {
        if let Some(name) = directory_step(component)? {
            directory = openat_nofollow(&directory, name, DIRECTORY_FLAGS)?;
        }
    }
    Ok(directory)
}

fn normal_components(relative: &Path) -> std::io::Result<Vec<&std::ffi::OsStr>> {
    relative
        .components()
        .map(|component| match component {
            Component::Normal(part) => Ok(part),
            _ => Err(invalid_input()),
        })
        .collect()
}

fn open_parents(directory: &File, parents: &[&std::ffi::OsStr]) -> std::io::Result<File> {
    let mut current = directory.try_clone()?;
    for parent in parents {
        current = openat_nofollow(&current, parent, DIRECTORY_FLAGS)?;
    }
    Ok(current)
}

pub(in crate::stub::acquire) fn open_regular_at(
    directory: &File,
    relative: &Path,
) -> std::io::Result<File> {
    let components = normal_components(relative)?;
    let (last, parents) = components.split_last().ok_or_else(invalid_input)?;
    let current = open_parents(directory, parents)?;
    let file = openat_nofollow(&current, last, REGULAR_FILE_FLAGS)?;
    if !file.metadata()?.is_file() {
        return Err(invalid_input());
    }
    Ok(file)
}

#[must_use]
pub(in crate::stub::acquire) fn is_nofollow_symlink(error: &std::io::Error) -> bool {
    error.raw_os_error() == Some(libc::ELOOP)
}

#[cfg(test)]
mod tests {
    use super::{is_nofollow_symlink, open_directory_nofollow, open_regular_at};
    use crate::bounded_consumer::OwnedTempDir;
    use std::io::{ErrorKind, Read};
    use std::os::unix::fs::{MetadataExt, symlink};
    use std::path::Path;

    fn tree() -> OwnedTempDir {
        let root = OwnedTempDir::allocate("secure_unix").expect("temporary root");
        std::fs::create_dir_all(root.path().join("a/b")).expect("directories");
        std::fs::write(root.path().join("a/b/file.pyi"), "nested").expect("file");
        symlink(root.path().join("a"), root.path().join("linked_dir")).expect("dir link");
        symlink(
            root.path().join("a/b/file.pyi"),
            root.path().join("a/linked_file"),
        )
        .expect("file link");
        root
    }

    fn inode(file: &std::fs::File) -> (u64, u64) {
        let metadata = file.metadata().expect("metadata");
        (metadata.dev(), metadata.ino())
    }

    fn path_inode(path: &Path) -> (u64, u64) {
        let metadata = std::fs::metadata(path).expect("metadata");
        (metadata.dev(), metadata.ino())
    }

    fn read(mut file: std::fs::File) -> String {
        let mut text = String::new();
        file.read_to_string(&mut text).expect("read");
        text
    }

    #[test]
    fn directories_open_through_current_and_parent_components() {
        let root = tree();
        let dotted = root.path().join("a/./b/../b");
        assert_eq!(
            inode(&open_directory_nofollow(&dotted).expect("dotted path")),
            path_inode(&root.path().join("a/b"))
        );
        assert_eq!(
            inode(&open_directory_nofollow(Path::new(".")).expect("relative path")),
            path_inode(&std::env::current_dir().expect("current directory"))
        );
    }

    #[test]
    fn directory_symlinks_and_missing_components_are_refused() {
        let root = tree();
        let linked = open_directory_nofollow(&root.path().join("linked_dir/b"))
            .expect_err("symlinked component");
        assert!(is_nofollow_symlink(&linked), "{linked:?}");
        let file = open_directory_nofollow(&root.path().join("a/b/file.pyi"))
            .expect_err("regular file component");
        assert!(!is_nofollow_symlink(&file), "{file:?}");
        let missing =
            open_directory_nofollow(&root.path().join("absent")).expect_err("missing directory");
        assert_eq!(missing.kind(), ErrorKind::NotFound);
    }

    #[test]
    fn regular_files_open_only_through_normal_non_symlink_components() {
        let root = tree();
        let directory = open_directory_nofollow(root.path()).expect("root");
        assert_eq!(
            read(open_regular_at(&directory, Path::new("a/b/file.pyi")).expect("nested file")),
            "nested"
        );
        for invalid in [
            "",
            "a/../a/b/file.pyi",
            "./a/b/file.pyi",
            "/a/b/file.pyi",
            "a/b",
        ] {
            let error = open_regular_at(&directory, Path::new(invalid)).expect_err(invalid);
            assert_eq!(
                error.kind(),
                ErrorKind::InvalidInput,
                "{invalid}: {error:?}"
            );
        }
        for linked in ["a/linked_file", "linked_dir/b/file.pyi"] {
            let error = open_regular_at(&directory, Path::new(linked)).expect_err(linked);
            assert!(is_nofollow_symlink(&error), "{linked}: {error:?}");
        }
        let missing =
            open_regular_at(&directory, Path::new("a/absent.pyi")).expect_err("missing file");
        assert_eq!(missing.kind(), ErrorKind::NotFound);
    }

    fn close_on_exec(file: &std::fs::File) -> bool {
        use std::os::fd::AsRawFd;
        // SAFETY: `file` owns a live descriptor; `F_GETFD` only reads its flags.
        let flags = unsafe { libc::fcntl(file.as_raw_fd(), libc::F_GETFD) };
        assert!(flags >= 0, "{:?}", std::io::Error::last_os_error());
        flags & libc::FD_CLOEXEC != 0
    }

    #[test]
    fn opened_descriptors_are_not_inherited_by_child_processes() {
        let root = tree();
        let directory = open_directory_nofollow(&root.path().join("a/b")).expect("directory");
        assert!(close_on_exec(&directory));
        let file = open_regular_at(&directory, Path::new("file.pyi")).expect("file");
        assert!(close_on_exec(&file));
    }
}
