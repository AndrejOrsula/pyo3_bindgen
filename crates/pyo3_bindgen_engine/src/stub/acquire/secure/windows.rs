//! Windows handle-relative, no-reparse filesystem primitives for static-stub acquisition.
//!
//! Safe `std::fs` APIs cannot open each child relative to a retained directory handle while
//! atomically refusing reparse points. A path check followed by an ordinary open permits a
//! concurrent rename or reparse-point swap. `NtCreateFile` accepts a live parent handle in
//! `OBJECT_ATTRIBUTES::RootDirectory` and applies `OBJ_DONT_REPARSE` at the open boundary;
//! the resulting handle is then checked for a disk file and rejected if it is itself a
//! reparse point. The safe parent retains ownership and policy.

use std::ffi::OsStr;
use std::fs::File;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::fs::MetadataExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle};
use std::path::{Component, Path, Prefix};
use std::{io, ptr};

use windows_sys::Wdk::Foundation::OBJECT_ATTRIBUTES;
use windows_sys::Wdk::Storage::FileSystem::{
    FILE_DIRECTORY_FILE, FILE_NON_DIRECTORY_FILE, FILE_OPEN, FILE_OPEN_REPARSE_POINT,
    FILE_SYNCHRONOUS_IO_NONALERT, NtCreateFile,
};
use windows_sys::Win32::Foundation::{
    OBJ_DONT_REPARSE, STATUS_OBJECT_NAME_NOT_FOUND, STATUS_OBJECT_PATH_NOT_FOUND,
    STATUS_REPARSE_POINT_ENCOUNTERED,
};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_LIST_DIRECTORY,
    FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
};
use windows_sys::Win32::System::IO::IO_STATUS_BLOCK;

const SYNCHRONIZE: u32 = 0x0010_0000;
const FILE_READ_DATA: u32 = 0x0001;
const STATUS_NOT_A_DIRECTORY: i32 = 0xC000_0103_u32 as i32;
const STATUS_FILE_IS_A_DIRECTORY: i32 = 0xC000_00BA_u32 as i32;
const STATUS_INVALID_PARAMETER: i32 = 0xC000_000D_u32 as i32;

#[derive(Clone, Copy)]
enum ChildKind {
    Directory,
    RegularFile,
}

pub(in crate::stub::acquire) fn open_directory_nofollow(path: &Path) -> io::Result<File> {
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()?.join(path)
    };
    let components = absolute.components().collect::<Vec<_>>();
    let prefix = components
        .first()
        .and_then(|component| match component {
            Component::Prefix(prefix) => Some(prefix.kind()),
            _ => None,
        })
        .ok_or_else(invalid_path)?;
    if !matches!(components.get(1), Some(Component::RootDir)) {
        return Err(invalid_path());
    }
    let mut directory = open_prefix_directory(&prefix)?;

    let path_components_after_prefix = components.into_iter().skip(1);
    for component in path_components_after_prefix {
        match component {
            Component::RootDir | Component::CurDir => {}
            Component::Normal(name) => {
                directory = open_child(&directory, name, ChildKind::Directory)?;
            }
            Component::ParentDir => {
                directory = open_child(&directory, OsStr::new(".."), ChildKind::Directory)?;
            }
            Component::Prefix(_) => return Err(invalid_path()),
        }
    }
    Ok(directory)
}

fn open_prefix_directory(prefix: &Prefix<'_>) -> io::Result<File> {
    let mut path = match prefix {
        Prefix::Disk(drive) | Prefix::VerbatimDisk(drive) => {
            let mut value = OsStr::new(r"\\?\").encode_wide().collect::<Vec<_>>();
            value.extend([u16::from(*drive), u16::from(b':')]);
            value
        }
        Prefix::UNC(server, share) | Prefix::VerbatimUNC(server, share) => {
            let mut value = OsStr::new(r"\\?\UNC\").encode_wide().collect::<Vec<_>>();
            value.extend(server.encode_wide());
            value.push(u16::from(b'\\'));
            value.extend(share.encode_wide());
            value
        }
        // Device namespace paths can name devices outside a filesystem root.
        Prefix::DeviceNS(_) | Prefix::Verbatim(_) => return Err(invalid_path()),
    };
    path.push(u16::from(b'\\'));
    path.push(0);

    // SAFETY: `path` is NUL-terminated and remains alive for this call. The returned
    // handle is checked and transferred into `File` below.
    let handle = unsafe {
        CreateFileW(
            path.as_ptr(),
            FILE_READ_ATTRIBUTES | FILE_LIST_DIRECTORY | SYNCHRONIZE,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            ptr::null(),
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
            ptr::null_mut(),
        )
    };
    if handle.is_null() || handle as isize == -1 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `handle` was returned by CreateFileW and ownership transfers to `File`.
    let directory = unsafe { File::from_raw_handle(handle) };
    ensure_directory(&directory)?;
    Ok(directory)
}

pub(in crate::stub::acquire) fn open_regular_at(
    directory: &File,
    relative: &Path,
) -> io::Result<File> {
    let components = strict_components(relative)?;
    let (last, parents) = components.split_last().ok_or_else(invalid_path)?;
    let mut current = directory.try_clone()?;
    for parent in parents {
        current = open_child(&current, parent, ChildKind::Directory)?;
    }
    open_child(&current, last, ChildKind::RegularFile)
}

fn strict_components(relative: &Path) -> io::Result<Vec<&OsStr>> {
    relative
        .components()
        .map(|component| match component {
            Component::Normal(name) => Ok(name),
            _ => Err(invalid_path()),
        })
        .collect()
}

fn open_child(directory: &File, name: &OsStr, kind: ChildKind) -> io::Result<File> {
    let name = name.encode_wide().collect::<Vec<_>>();
    let byte_len = name
        .len()
        .checked_mul(size_of::<u16>())
        .and_then(|length| u16::try_from(length).ok())
        .filter(|length| *length != 0)
        .ok_or_else(invalid_path)?;
    if name.contains(&0) {
        return Err(invalid_path());
    }
    let unicode_name = windows_sys::Win32::Foundation::UNICODE_STRING {
        Length: byte_len,
        MaximumLength: byte_len,
        Buffer: name.as_ptr().cast_mut(),
    };
    let attributes = OBJECT_ATTRIBUTES {
        Length: u32::try_from(size_of::<OBJECT_ATTRIBUTES>())
            .expect("Win32 structure sizes fit in u32"),
        RootDirectory: directory.as_raw_handle().cast(),
        ObjectName: &raw const unicode_name,
        Attributes: OBJ_DONT_REPARSE,
        SecurityDescriptor: ptr::null(),
        SecurityQualityOfService: ptr::null(),
    };
    let mut status = IO_STATUS_BLOCK::default();
    let mut handle = ptr::null_mut();
    let options = match kind {
        ChildKind::Directory => FILE_DIRECTORY_FILE,
        ChildKind::RegularFile => FILE_NON_DIRECTORY_FILE,
    } | FILE_OPEN_REPARSE_POINT
        | FILE_SYNCHRONOUS_IO_NONALERT;
    let access = match kind {
        ChildKind::Directory => FILE_LIST_DIRECTORY | FILE_READ_ATTRIBUTES | SYNCHRONIZE,
        ChildKind::RegularFile => FILE_READ_DATA | FILE_READ_ATTRIBUTES | SYNCHRONIZE,
    };

    // SAFETY: both structures and the name buffer remain alive for the call; the root
    // handle is a live directory handle and the open disposition cannot create files.
    let result = unsafe {
        NtCreateFile(
            &raw mut handle,
            access,
            &raw const attributes,
            &raw mut status,
            ptr::null(),
            0,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            FILE_OPEN,
            options,
            ptr::null(),
            0,
        )
    };
    if result < 0 {
        return Err(status_to_io_error(result));
    }
    if handle.is_null() || handle as isize == -1 {
        return Err(io::Error::from_raw_os_error(STATUS_INVALID_PARAMETER));
    }
    // SAFETY: successful NtCreateFile returned a new owned handle.
    let file = unsafe { File::from_raw_handle(handle) };
    if file.metadata()?.file_attributes() & 0x400 != 0 {
        return Err(io::Error::from_raw_os_error(
            STATUS_REPARSE_POINT_ENCOUNTERED,
        ));
    }
    match kind {
        ChildKind::Directory => ensure_directory(&file)?,
        ChildKind::RegularFile => ensure_regular_file(&file)?,
    }
    Ok(file)
}

fn ensure_directory(file: &File) -> io::Result<()> {
    if file.metadata()?.is_dir() && file_type_is_disk(file) {
        Ok(())
    } else {
        Err(io::Error::from_raw_os_error(STATUS_NOT_A_DIRECTORY))
    }
}

fn ensure_regular_file(file: &File) -> io::Result<()> {
    if file.metadata()?.is_file() && file_type_is_disk(file) {
        Ok(())
    } else {
        Err(io::Error::from(io::ErrorKind::InvalidInput))
    }
}

#[must_use]
fn file_type_is_disk(file: &File) -> bool {
    // SAFETY: `file` owns a live handle for the duration of the query.
    (unsafe { windows_sys::Win32::Storage::FileSystem::GetFileType(file.as_raw_handle().cast()) })
        == windows_sys::Win32::Storage::FileSystem::FILE_TYPE_DISK
}

fn status_to_io_error(status: i32) -> io::Error {
    if status == STATUS_OBJECT_NAME_NOT_FOUND || status == STATUS_OBJECT_PATH_NOT_FOUND {
        io::Error::from(io::ErrorKind::NotFound)
    } else if status == STATUS_NOT_A_DIRECTORY {
        io::Error::from(io::ErrorKind::NotADirectory)
    } else if status == STATUS_FILE_IS_A_DIRECTORY {
        io::Error::from(io::ErrorKind::InvalidInput)
    } else {
        io::Error::from_raw_os_error(status)
    }
}

fn invalid_path() -> io::Error {
    io::Error::from(io::ErrorKind::InvalidInput)
}

#[must_use]
pub(in crate::stub::acquire) fn is_nofollow_symlink(error: &io::Error) -> bool {
    error.raw_os_error() == Some(STATUS_REPARSE_POINT_ENCOUNTERED)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::io::Read;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);

    struct TestRoot(PathBuf);

    impl TestRoot {
        fn new() -> Self {
            let path = std::env::temp_dir().join(format!(
                "pyo3-bindgen-stub-windows-{}-{}",
                std::process::id(),
                NEXT_TEMP.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir(&path).expect("create isolated test directory");
            Self(path)
        }
    }

    impl Drop for TestRoot {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn opens_files_relative_to_pinned_root() {
        let root = TestRoot::new();
        fs::create_dir(root.0.join("pkg")).expect("create package directory");
        fs::write(root.0.join("pkg/mod.pyi"), b"value: int\n").expect("write stub");

        let directory =
            open_directory_nofollow(&root.0).expect("open root without following links");
        let mut file = open_regular_at(&directory, Path::new("pkg/mod.pyi"))
            .expect("open regular stub relative to root");
        let mut contents = Vec::new();
        file.read_to_end(&mut contents)
            .expect("read opened stub handle");
        assert_eq!(contents, b"value: int\n");
    }

    #[test]
    fn rejects_directories_and_non_normal_relative_paths() {
        let root = TestRoot::new();
        fs::create_dir(root.0.join("pkg")).expect("create package directory");
        let directory = open_directory_nofollow(&root.0).expect("open root");

        let directory_as_file = open_regular_at(&directory, Path::new("pkg"));
        assert_eq!(
            directory_as_file
                .expect_err("directory is not a regular file")
                .kind(),
            io::ErrorKind::InvalidInput
        );
        assert_eq!(
            open_regular_at(&directory, Path::new("../outside.pyi"))
                .expect_err("parent traversal is rejected")
                .kind(),
            io::ErrorKind::InvalidInput
        );
    }

    #[test]
    fn rejects_file_reparse_points_without_following_them() {
        use std::os::windows::fs::symlink_file;

        let root = TestRoot::new();
        fs::write(root.0.join("target.pyi"), b"value: int\n").expect("write target stub");
        let link = root.0.join("linked.pyi");
        if let Err(error) = symlink_file(root.0.join("target.pyi"), &link) {
            // Unprivileged Windows CI may disable symlink creation. Do not turn an
            // environmental privilege restriction into a false product failure.
            eprintln!("skipping reparse-point fixture: {error}");
            return;
        }
        let directory = open_directory_nofollow(&root.0).expect("open root");
        let error = open_regular_at(&directory, Path::new("linked.pyi"))
            .expect_err("file reparse point must not be followed");
        assert!(
            is_nofollow_symlink(&error),
            "unexpected open error: {error}"
        );
    }
}
