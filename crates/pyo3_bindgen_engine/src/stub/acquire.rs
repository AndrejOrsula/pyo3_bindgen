use super::{
    StubDiagnostic, StubDiagnostics, StubFailure, StubOptions, StubOutput, StubSource, lower,
    syntax::ParsedStub,
};
#[path = "acquire/secure.rs"]
mod secure;
#[cfg(not(unix))]
use secure::{is_nofollow_symlink, open_directory_nofollow, open_regular_at};
use sha2::{Digest, Sha256};
#[cfg(unix)]
use std::path::Component;
use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    fs::File,
    io::Read,
    path::{Path, PathBuf},
};
use tree_sitter::Node;

pub(super) struct AcquiredFile {
    pub(super) module: String,
    pub(super) relative_path: String,
    pub(super) parsed: ParsedStub,
}

struct StubRoot {
    directory: File,
}

pub(super) fn produce(options: StubOptions) -> Result<StubOutput, StubFailure> {
    if options.source_roots.is_empty() {
        return Err(StubFailure::MissingSourceRoots);
    }
    if options.module_names.is_empty() {
        return Err(StubFailure::MissingModuleNames);
    }
    let mut modules = BTreeSet::new();
    for module in &options.module_names {
        if !valid_module_name(module) {
            return Err(StubFailure::InvalidModuleName(module.clone()));
        }
        if !modules.insert(module.clone()) {
            return Err(StubFailure::DuplicateModule(module.clone()));
        }
    }
    let roots = checked_roots(&options.source_roots, options.limits.max_files)?;
    let mut pending = options
        .module_names
        .iter()
        .cloned()
        .map(|module| (module, None::<String>))
        .collect::<VecDeque<_>>();
    let mut acquired = BTreeMap::<String, AcquiredFile>::new();
    let mut total_bytes = 0usize;
    let mut diagnostics = StubDiagnostics::new(options.limits.max_total_bytes);

    while let Some((module, importer_path)) = pending.pop_front() {
        if acquired.contains_key(&module) {
            continue;
        }
        if acquired.len() >= options.limits.max_files {
            return Err(StubFailure::Limit(format!(
                "more than {} distinct .pyi files",
                options.limits.max_files
            )));
        }
        let Some((root_index, relative_path, is_package)) = find_module(&roots, &module)? else {
            if let Some(importer_path) = importer_path {
                diagnostics.push(StubDiagnostic::new(
                    "unresolved_import",
                    format!("imported module '{module}' was not found under the supplied roots"),
                    Some(importer_path),
                    None,
                    None,
                ));
                continue;
            }
            return Err(StubFailure::ModuleNotFound(module));
        };
        let file = open_regular_at(&roots[root_index].directory, Path::new(&relative_path))
            .map_err(|error| {
                #[cfg(unix)]
                if error.raw_os_error() == Some(libc::ELOOP) {
                    return StubFailure::Symlink(relative_path.clone());
                }
                StubFailure::Read {
                    path: relative_path.clone(),
                    message: error.to_string(),
                }
            })?;
        let remaining_total_bytes = options.limits.max_total_bytes.saturating_sub(total_bytes);
        let accepted_bytes = options.limits.max_file_bytes.min(remaining_total_bytes);
        let read_cap = accepted_bytes
            .checked_add(1)
            .ok_or_else(|| StubFailure::Limit("source byte limit overflow".to_owned()))?;
        let metadata = file.metadata().map_err(|error| StubFailure::Read {
            path: relative_path.clone(),
            message: error.to_string(),
        })?;
        let initial_capacity = usize::try_from(metadata.len().min(read_cap as u64))
            .map_err(|_| StubFailure::Limit("file capacity exceeds this platform".to_owned()))?;
        let mut bytes = Vec::with_capacity(initial_capacity);
        read_bounded(file, read_cap, &mut bytes).map_err(|error| StubFailure::Read {
            path: relative_path.clone(),
            message: error.to_string(),
        })?;
        if bytes.len() > options.limits.max_file_bytes {
            return Err(StubFailure::Limit(format!(
                "'{relative_path}' exceeds {} bytes",
                options.limits.max_file_bytes
            )));
        }
        if bytes.len() > remaining_total_bytes {
            return Err(StubFailure::Limit(format!(
                "combined .pyi sources exceed {} bytes",
                options.limits.max_total_bytes
            )));
        }
        total_bytes = total_bytes
            .checked_add(bytes.len())
            .ok_or_else(|| StubFailure::Limit("total source byte count overflow".to_owned()))?;
        if total_bytes > options.limits.max_total_bytes {
            return Err(StubFailure::Limit(format!(
                "combined .pyi sources exceed {} bytes",
                options.limits.max_total_bytes
            )));
        }
        let source = String::from_utf8(bytes)
            .map_err(|_| StubFailure::InvalidUtf8(relative_path.clone()))?;
        let parsed = ParsedStub::parse(
            &relative_path,
            source,
            options.limits.max_syntax_nodes,
            options.limits.max_nesting,
        )?;
        for import in local_imports(
            parsed.root(),
            &parsed.source,
            &module,
            is_package,
            &options.profile,
            &roots,
        )? {
            if !modules.contains(&import) && !acquired.contains_key(&import) {
                pending.push_back((import, Some(relative_path.clone())));
            }
        }
        acquired.insert(
            module.clone(),
            AcquiredFile {
                module,
                relative_path,
                parsed,
            },
        );
    }

    let mut overloads = Vec::new();
    let schema = lower::lower_all(
        &acquired,
        &options.profile,
        options.limits.max_total_bytes,
        &mut diagnostics,
        &mut overloads,
    )?;
    overloads.sort_by(|left, right| left.path().cmp(right.path()));
    let mut retained_overloads =
        Vec::with_capacity(overloads.len().min(crate::overload::MAX_GROUPS));
    let mut signatures_total = 0usize;
    for group in overloads {
        let failure = crate::overload::OverloadMetadata::validate_stub_group(&group)
            .err()
            .map(|error| error.to_string())
            .or_else(|| {
                (retained_overloads.len() >= crate::overload::MAX_GROUPS)
                    .then(|| "overload group count limit exceeded".to_owned())
            })
            .or_else(|| {
                signatures_total
                    .checked_add(group.signatures().len())
                    .filter(|total| *total <= crate::overload::MAX_SIGNATURES_TOTAL)
                    .map(|total| signatures_total = total)
                    .is_none()
                    .then(|| "total overload signature limit exceeded".to_owned())
            });
        if let Some(message) = failure {
            let prefix = "overload group omitted: ";
            let message = if prefix.len() + message.len() <= crate::stub_manifest::MAX_TEXT_BYTES {
                format!("{prefix}{message}")
            } else {
                "overload group omitted because it exceeds a reader limit".to_owned()
            };
            diagnostics.push(StubDiagnostic::new(
                "overload_limit",
                message,
                None,
                None,
                None,
            ));
        } else {
            retained_overloads.push(group);
        }
    }
    overloads = retained_overloads;
    if diagnostics.exceeded() {
        return Err(StubFailure::Limit(
            "static stub diagnostic budget exhausted".to_owned(),
        ));
    }
    diagnostics.sort();
    let mut sources = acquired
        .into_values()
        .map(|file| StubSource {
            path: file.relative_path,
            sha256: format!("{:x}", Sha256::digest(file.parsed.source.as_bytes())),
            bytes: file.parsed.source.len(),
        })
        .collect::<Vec<_>>();
    sources.sort_by(|left, right| left.path.cmp(&right.path));
    let complete = diagnostics.is_empty();
    if !complete && !options.allow_partial {
        return Err(StubFailure::Incomplete(diagnostics.len()));
    }
    let diagnostics = diagnostics.into_vec();
    Ok(StubOutput {
        schema,
        diagnostics,
        complete,
        target: options.profile,
        sources,
        overloads,
    })
}

fn read_bounded<R: Read>(reader: R, read_cap: usize, bytes: &mut Vec<u8>) -> std::io::Result<()> {
    let read_cap = u64::try_from(read_cap)
        .map_err(|_| std::io::Error::from(std::io::ErrorKind::InvalidInput))?;
    reader.take(read_cap).read_to_end(bytes).map(|_| ())
}

fn valid_module_name(name: &str) -> bool {
    !name.is_empty()
        && name.split('.').all(|part| {
            !part.is_empty()
                && part.bytes().enumerate().all(|(index, byte)| {
                    byte == b'_'
                        || byte.is_ascii_alphabetic()
                        || (index > 0 && byte.is_ascii_digit())
                })
        })
}

fn checked_roots(roots: &[PathBuf], max_files: usize) -> Result<Vec<StubRoot>, StubFailure> {
    if roots.len() > max_files {
        return Err(StubFailure::Limit(format!(
            "more than {max_files} explicit source roots"
        )));
    }
    let mut result = Vec::with_capacity(roots.len());
    for root in roots {
        let directory = open_directory_nofollow(root).map_err(|error| {
            if error.kind() == std::io::ErrorKind::Unsupported {
                return StubFailure::SecureTraversalUnavailable;
            }
            #[cfg(unix)]
            if error.raw_os_error() == Some(libc::ELOOP) {
                return StubFailure::Symlink(root.display().to_string());
            }
            StubFailure::Read {
                path: root.display().to_string(),
                message: error.to_string(),
            }
        })?;
        result.push(StubRoot { directory });
    }
    Ok(result)
}

fn find_module(
    roots: &[StubRoot],
    module: &str,
) -> Result<Option<(usize, String, bool)>, StubFailure> {
    let relative = module.replace('.', "/");
    let mut matches = Vec::new();
    for (index, root) in roots.iter().enumerate() {
        let module_file = format!("{relative}.pyi");
        let package_file = format!("{relative}/__init__.pyi");
        let module_exists = checked_regular_file_at(&root.directory, Path::new(&module_file))?;
        let package_exists = checked_regular_file_at(&root.directory, Path::new(&package_file))?;
        if module_exists && package_exists {
            return Err(StubFailure::DuplicateModule(format!(
                "{module} has both module and package stubs"
            )));
        }
        if module_exists {
            matches.push((index, module_file, false));
        }
        if package_exists {
            matches.push((index, package_file, true));
        }
    }
    match matches.len() {
        0 => Ok(None),
        1 => Ok(matches.pop()),
        _ => Err(StubFailure::DuplicateModule(module.to_owned())),
    }
}

#[cfg(unix)]
fn openat_nofollow(
    directory: &File,
    name: &std::ffi::OsStr,
    flags: libc::c_int,
) -> std::io::Result<File> {
    use std::{
        ffi::CString,
        os::{fd::AsRawFd, fd::FromRawFd, unix::ffi::OsStrExt},
    };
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

#[cfg(unix)]
fn open_directory_nofollow(path: &Path) -> std::io::Result<File> {
    use std::{ffi::CString, os::fd::FromRawFd};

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

#[cfg(unix)]
fn open_regular_at(directory: &File, relative: &Path) -> std::io::Result<File> {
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

fn checked_regular_file_at(directory: &File, relative: &Path) -> Result<bool, StubFailure> {
    match open_regular_at(directory, relative) {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) if error.kind() == std::io::ErrorKind::NotADirectory => Ok(false),
        Err(error) if is_nofollow_symlink(&error) => {
            Err(StubFailure::Symlink(relative.display().to_string()))
        }
        Err(error) if error.kind() == std::io::ErrorKind::InvalidInput => Ok(false),
        Err(error) => Err(StubFailure::Read {
            path: relative.display().to_string(),
            message: error.to_string(),
        }),
    }
}

#[cfg(unix)]
fn is_nofollow_symlink(error: &std::io::Error) -> bool {
    error.raw_os_error() == Some(libc::ELOOP)
}

fn local_imports(
    root: Node<'_>,
    source: &str,
    module: &str,
    package: bool,
    profile: &super::StubTargetProfile,
    roots: &[StubRoot],
) -> Result<Vec<String>, StubFailure> {
    let mut imports = BTreeSet::new();
    let mut pending = vec![root];
    while let Some(node) = pending.pop() {
        if matches!(node.kind(), "class_definition" | "function_definition") {
            continue;
        }
        if node.kind() == "if_statement" {
            if let Some(body) = lower::selected_branch(node, source, profile) {
                pending.push(body);
            }
            continue;
        }
        if node.kind() == "import_from_statement" {
            let module_node = node.child_by_field_name("module_name");
            if let Some(module_node) = module_node {
                let from = source.get(module_node.byte_range()).unwrap_or("").trim();
                if !from.starts_with('.') {
                    if !is_external_stdlib(from) {
                        let from_exists = find_module(roots, from)?.is_some();
                        let mut has_named_imports = false;
                        let mut candidate_modules = Vec::new();
                        for index in 0..node.child_count() {
                            let Ok(child_index) = u32::try_from(index) else {
                                continue;
                            };
                            let Some(imported) = node.child(child_index) else {
                                continue;
                            };
                            if node.field_name_for_child(child_index) != Some("name") {
                                continue;
                            }
                            let name = if imported.kind() == "aliased_import" {
                                imported
                                    .child_by_field_name("name")
                                    .and_then(|child| source.get(child.byte_range()))
                                    .unwrap_or("")
                            } else {
                                source.get(imported.byte_range()).unwrap_or("")
                            };
                            if !name.is_empty() && name != "*" {
                                has_named_imports = true;
                                let candidate = format!("{from}.{name}");
                                if find_module(roots, &candidate)?.is_some() || !from_exists {
                                    candidate_modules.push(candidate);
                                }
                            }
                        }
                        if from_exists || !has_named_imports {
                            insert_dotted_import(&mut imports, from, roots)?;
                        }
                        for candidate in candidate_modules {
                            insert_dotted_import(&mut imports, &candidate, roots)?;
                        }
                    }
                } else if let Some(base) = resolve_relative_import(module, package, from) {
                    let base_exists = find_module(roots, &base)?.is_some();
                    let mut has_named_imports = false;
                    let mut candidate_modules = Vec::new();
                    for index in 0..node.child_count() {
                        let Ok(child_index) = u32::try_from(index) else {
                            continue;
                        };
                        let Some(imported) = node.child(child_index) else {
                            continue;
                        };
                        if node.field_name_for_child(child_index) != Some("name") {
                            continue;
                        }
                        let name = if imported.kind() == "aliased_import" {
                            imported
                                .child_by_field_name("name")
                                .and_then(|child| source.get(child.byte_range()))
                                .unwrap_or("")
                        } else {
                            source.get(imported.byte_range()).unwrap_or("")
                        };
                        if !name.is_empty() && name != "*" {
                            has_named_imports = true;
                            let candidate = format!("{base}.{name}");
                            if find_module(roots, &candidate)?.is_some() || !base_exists {
                                candidate_modules.push(candidate);
                            }
                        }
                    }
                    if base_exists || !has_named_imports {
                        insert_dotted_import(&mut imports, &base, roots)?;
                    }
                    for candidate in candidate_modules {
                        insert_dotted_import(&mut imports, &candidate, roots)?;
                    }
                }
            }
        } else if node.kind() == "import_statement" {
            for child in (0..node.child_count()).filter_map(|index| {
                u32::try_from(index)
                    .ok()
                    .and_then(|index| node.child(index))
            }) {
                if matches!(child.kind(), "dotted_name" | "aliased_import") {
                    let name = if child.kind() == "aliased_import" {
                        child
                            .child_by_field_name("name")
                            .and_then(|child| source.get(child.byte_range()))
                            .unwrap_or("")
                    } else {
                        source.get(child.byte_range()).unwrap_or("")
                    };
                    if !name.is_empty() && !is_external_stdlib(name) {
                        insert_dotted_import(&mut imports, name, roots)?;
                    }
                }
            }
        }
        for index in (0..node.named_child_count()).rev() {
            if let Some(child) = u32::try_from(index)
                .ok()
                .and_then(|index| node.named_child(index))
            {
                pending.push(child);
            }
        }
    }
    Ok(imports
        .into_iter()
        .filter(|name| name != module && valid_module_name(name))
        .collect())
}

fn insert_dotted_import(
    imports: &mut BTreeSet<String>,
    name: &str,
    roots: &[StubRoot],
) -> Result<(), StubFailure> {
    let parts = name.split('.').collect::<Vec<_>>();
    for end in 1..parts.len() {
        let parent = parts[..end].join(".");
        if find_module(roots, &parent)?.is_some_and(|(_, _, is_package)| is_package) {
            imports.insert(parent);
        }
    }
    imports.insert(name.to_owned());
    Ok(())
}

fn is_external_stdlib(name: &str) -> bool {
    matches!(
        name.split('.').next().unwrap_or(name),
        "typing" | "typing_extensions" | "collections" | "enum" | "sys" | "os" | "builtins"
    )
}

pub(super) fn resolve_relative_import(module: &str, package: bool, import: &str) -> Option<String> {
    let dots = import.bytes().take_while(|byte| *byte == b'.').count();
    if dots == 0 {
        return Some(import.to_owned());
    }
    let suffix = import.get(dots..).unwrap_or("");
    let mut parts = module.split('.').collect::<Vec<_>>();
    if !package {
        parts.pop();
    }
    for _ in 1..dots {
        parts.pop()?;
    }
    if parts.is_empty() {
        return None;
    }
    if !suffix.is_empty() {
        parts.extend(suffix.split('.'));
    }
    Some(parts.join("."))
}

#[cfg(test)]
#[cfg(target_os = "linux")]
mod tests {
    use super::{StubFailure, checked_roots, find_module, open_regular_at, read_bounded};
    use std::{
        fs,
        io::Read,
        os::unix::fs::symlink,
        path::PathBuf,
        sync::atomic::{AtomicUsize, Ordering},
    };

    static TEMP_ID: AtomicUsize = AtomicUsize::new(0);

    struct OwnedTempDir(PathBuf);

    impl OwnedTempDir {
        fn new() -> Self {
            for _ in 0..1000 {
                let id = TEMP_ID.fetch_add(1, Ordering::Relaxed);
                let path = std::env::temp_dir().join(format!(
                    "pyo3-bindgen-stub-root-pin-{}-{id}",
                    std::process::id()
                ));
                match fs::create_dir(&path) {
                    Ok(()) => return Self(path),
                    Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
                    Err(error) => panic!("could not create test directory: {error}"),
                }
            }
            panic!("could not allocate a unique test directory")
        }
    }

    impl Drop for OwnedTempDir {
        fn drop(&mut self) {
            fs::remove_dir_all(&self.0).expect("remove test directory");
        }
    }

    #[test]
    fn pinned_root_lookup_survives_path_swap_and_rejects_symlinks() {
        let temp = OwnedTempDir::new();
        let root = temp.0.join("root");
        let outside = temp.0.join("outside");
        let moved = temp.0.join("moved-root");
        fs::create_dir(&root).unwrap();
        fs::create_dir(&outside).unwrap();
        fs::write(root.join("victim.pyi"), "def value() -> int: ...\n").unwrap();
        fs::write(outside.join("victim.pyi"), "def value() -> str: ...\n").unwrap();
        fs::write(outside.join("linked.pyi"), "def value() -> str: ...\n").unwrap();

        let roots = checked_roots(std::slice::from_ref(&root), 1).unwrap();
        fs::rename(&root, &moved).unwrap();
        symlink(&outside, &root).unwrap();

        let (root_index, relative_path, is_package) =
            find_module(&roots, "victim").unwrap().unwrap();
        assert_eq!(root_index, 0);
        assert_eq!(relative_path, "victim.pyi");
        assert!(!is_package);
        let mut source = Vec::new();
        open_regular_at(
            &roots[root_index].directory,
            std::path::Path::new(&relative_path),
        )
        .unwrap()
        .read_to_end(&mut source)
        .unwrap();
        assert_eq!(source, b"def value() -> int: ...\n");

        symlink(outside.join("linked.pyi"), moved.join("linked.pyi")).unwrap();
        assert!(matches!(
            find_module(&roots, "linked"),
            Err(StubFailure::Symlink(path)) if path == "linked.pyi"
        ));
        assert!(matches!(
            checked_roots(std::slice::from_ref(&root), 1),
            Err(StubFailure::Symlink(_))
        ));
    }

    #[test]
    fn aggregate_read_window_consumes_only_remaining_bytes_and_one_sentinel() {
        struct CountingReader {
            remaining: usize,
            bytes_read: usize,
        }

        impl Read for CountingReader {
            fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
                let count = buffer.len().min(self.remaining);
                buffer[..count].fill(b'x');
                self.remaining -= count;
                self.bytes_read += count;
                Ok(count)
            }
        }

        let remaining_total_bytes = 5;
        let mut reader = CountingReader {
            remaining: 100,
            bytes_read: 0,
        };
        let mut bytes = Vec::new();
        read_bounded(&mut reader, remaining_total_bytes + 1, &mut bytes).unwrap();
        assert_eq!(reader.bytes_read, remaining_total_bytes + 1);
        assert_eq!(bytes.len(), remaining_total_bytes + 1);
    }
}
