use super::secure;
use crate::stub::syntax::ParsedStub;
use crate::stub::{
    StubDiagnostic, StubDiagnostics, StubFailure, StubLimits, StubOptions, StubOutput,
    StubOverload, StubSource, lower,
};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};
use tree_sitter::Node;

pub(in crate::stub) struct AcquiredFile {
    pub(in crate::stub) module: String,
    pub(in crate::stub) relative_path: String,
    pub(in crate::stub) parsed: ParsedStub,
}

struct StubRoot {
    directory: File,
}

pub(in crate::stub) fn produce(options: StubOptions) -> Result<StubOutput, StubFailure> {
    check_request(&options)?;
    let roots = checked_roots(&options.source_roots, options.limits.max_files)?;
    let mut diagnostics = StubDiagnostics::new(options.limits.max_total_bytes);
    let acquired = acquire(&options, &roots, &mut diagnostics)?;

    let mut overloads = Vec::new();
    let schema = lower::lower_all(
        &acquired,
        &options.profile,
        options.limits.max_total_bytes,
        &mut diagnostics,
        &mut overloads,
    )?;
    overloads.sort_by(|left, right| left.path().cmp(right.path()));
    let overloads = retain_overloads(overloads, &mut diagnostics);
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

/// Checks that roots and module names were given and that the requested module names are
/// distinct and within the supported identifier subset.
fn check_request(options: &StubOptions) -> Result<(), StubFailure> {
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
    Ok(())
}

/// Reads and parses the requested modules and, breadth first, the local modules they
/// import, keyed by module name.
fn acquire(
    options: &StubOptions,
    roots: &[StubRoot],
    diagnostics: &mut StubDiagnostics,
) -> Result<BTreeMap<String, AcquiredFile>, StubFailure> {
    let mut pending = options
        .module_names
        .iter()
        .cloned()
        .map(|module| (module, None::<String>))
        .collect::<VecDeque<_>>();
    let mut acquired = BTreeMap::<String, AcquiredFile>::new();
    let mut total_bytes = 0usize;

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
        let Some((root_index, relative_path, is_package)) = find_module(roots, &module)? else {
            missing_module(module, importer_path, diagnostics)?;
            continue;
        };
        let (parsed, imports) = load_module(
            options,
            roots,
            root_index,
            &module,
            &relative_path,
            is_package,
            &mut total_bytes,
        )?;
        for import in imports {
            if let Some(import) = supported_import(import, &relative_path, diagnostics) {
                queue_import(import, &relative_path, &acquired, &mut pending);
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
    Ok(acquired)
}

/// Queues an import for acquisition unless it is already acquired.
///
/// A requested module needs no check here: the requested names lead the queue, so each
/// is acquired, or has failed the run, before any import of it is dequeued.
fn queue_import(
    import: String,
    importer_path: &str,
    acquired: &BTreeMap<String, AcquiredFile>,
    pending: &mut VecDeque<(String, Option<String>)>,
) {
    if !acquired.contains_key(&import) {
        pending.push_back((import, Some(importer_path.to_owned())));
    }
}

/// Reads and parses one module's source under `roots[root_index]` and returns it with
/// the local modules it imports.
fn load_module(
    options: &StubOptions,
    roots: &[StubRoot],
    root_index: usize,
    module: &str,
    relative_path: &str,
    is_package: bool,
    total_bytes: &mut usize,
) -> Result<(ParsedStub, Vec<String>), StubFailure> {
    let source = read_source(
        &roots[root_index],
        relative_path,
        &options.limits,
        total_bytes,
    )?;
    let parsed = ParsedStub::parse(
        relative_path,
        source,
        options.limits.max_syntax_nodes,
        options.limits.max_nesting,
    )?;
    let imports = local_imports(
        parsed.root(),
        &parsed.source,
        module,
        is_package,
        &options.profile,
        roots,
    )?;
    Ok((parsed, imports))
}

/// Diagnoses an imported module that no root holds; a requested one is an error.
fn missing_module(
    module: String,
    importer_path: Option<String>,
    diagnostics: &mut StubDiagnostics,
) -> Result<(), StubFailure> {
    let Some(importer_path) = importer_path else {
        return Err(StubFailure::ModuleNotFound(module));
    };
    diagnostics.push(StubDiagnostic::new(
        "unresolved_import",
        format!("imported module '{module}' was not found under the supplied roots"),
        Some(importer_path),
        None,
        None,
    ));
    Ok(())
}

/// Returns an imported module name the producer can resolve, or diagnoses it on the
/// importing file.
///
/// Python accepts PEP 3131 identifiers, but this producer resolves only the ASCII subset.
/// Such an import is never dropped silently: that would leave a stub that claims
/// completeness without its imported module.
fn supported_import(
    import: String,
    importer_path: &str,
    diagnostics: &mut StubDiagnostics,
) -> Option<String> {
    if valid_module_name(&import) {
        return Some(import);
    }
    diagnostics.push(StubDiagnostic::new(
        "unsupported_import_name",
        format!(
            "imported module '{import}' is outside the supported ASCII identifier subset and was not acquired"
        ),
        Some(importer_path.to_owned()),
        None,
        None,
    ));
    None
}

/// Reads one module's source within the per-file and combined byte limits, adding its
/// length to `total_bytes`.
fn read_source(
    root: &StubRoot,
    relative_path: &str,
    limits: &StubLimits,
    total_bytes: &mut usize,
) -> Result<String, StubFailure> {
    let file = secure::open_regular_at(&root.directory, Path::new(relative_path))
        .map_err(|error| open_failure(relative_path, &error))?;
    let remaining_total_bytes = limits.max_total_bytes.saturating_sub(*total_bytes);
    let accepted_bytes = limits.max_file_bytes.min(remaining_total_bytes);
    let read_cap = accepted_bytes
        .checked_add(1)
        .ok_or_else(|| StubFailure::Limit("source byte limit overflow".to_owned()))?;
    let metadata = file
        .metadata()
        .map_err(|error| read_failure(relative_path, &error))?;
    let initial_capacity = usize::try_from(metadata.len().min(read_cap as u64))
        .map_err(|_| StubFailure::Limit("file capacity exceeds this platform".to_owned()))?;
    let mut bytes = Vec::with_capacity(initial_capacity);
    read_bounded(file, read_cap, &mut bytes)
        .map_err(|error| read_failure(relative_path, &error))?;
    check_source_size(relative_path, bytes.len(), remaining_total_bytes, limits)?;
    // Within `remaining_total_bytes`, so the sum stays within the combined limit.
    *total_bytes += bytes.len();
    String::from_utf8(bytes).map_err(|_| StubFailure::InvalidUtf8(relative_path.to_owned()))
}

fn open_failure(relative_path: &str, error: &std::io::Error) -> StubFailure {
    #[cfg(unix)]
    if error.raw_os_error() == Some(libc::ELOOP) {
        return StubFailure::Symlink(relative_path.to_owned());
    }
    read_failure(relative_path, error)
}

fn read_failure(relative_path: &str, error: &std::io::Error) -> StubFailure {
    StubFailure::Read {
        path: relative_path.to_owned(),
        message: error.to_string(),
    }
}

/// Rejects a source over the per-file limit or over what remains of the combined limit.
fn check_source_size(
    relative_path: &str,
    bytes: usize,
    remaining_total_bytes: usize,
    limits: &StubLimits,
) -> Result<(), StubFailure> {
    if bytes > limits.max_file_bytes {
        return Err(StubFailure::Limit(format!(
            "'{relative_path}' exceeds {} bytes",
            limits.max_file_bytes
        )));
    }
    if bytes > remaining_total_bytes {
        return Err(StubFailure::Limit(format!(
            "combined .pyi sources exceed {} bytes",
            limits.max_total_bytes
        )));
    }
    Ok(())
}

/// Keeps the sorted overload groups that pass validation and the group and signature
/// limits; each omitted group adds an `overload_limit` diagnostic.
fn retain_overloads(
    overloads: Vec<StubOverload>,
    diagnostics: &mut StubDiagnostics,
) -> Vec<StubOverload> {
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
    retained_overloads
}

fn read_bounded<R: Read>(reader: R, read_cap: usize, bytes: &mut Vec<u8>) -> std::io::Result<()> {
    let read_cap = u64::try_from(read_cap)
        .map_err(|_| std::io::Error::from(std::io::ErrorKind::InvalidInput))?;
    reader.take(read_cap).read_to_end(bytes).map(|_| ())
}

/// The producer's dotted module-name subset: ASCII identifier segments only.
///
/// Python also accepts non-ASCII (PEP 3131) identifiers. Supporting them here would
/// also require NFKC normalization before the module-to-path mapping and Unicode
/// identifiers throughout lowering, which stays ASCII-only. Requested names outside
/// the subset fail with `InvalidModuleName`; imported ones are diagnosed by `produce`.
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
        let directory = secure::open_directory_nofollow(root).map_err(|error| {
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
        if let Some((path, package)) = root_stub_match(root, module, &relative)? {
            matches.push((index, path, package));
        }
    }
    match matches.len() {
        0 => Ok(None),
        1 => Ok(matches.pop()),
        _ => Err(StubFailure::DuplicateModule(module.to_owned())),
    }
}

/// Returns the stub file for `module` in one root and whether it is a package, rejecting a
/// root that holds both `module.pyi` and `module/__init__.pyi`.
fn root_stub_match(
    root: &StubRoot,
    module: &str,
    relative: &str,
) -> Result<Option<(String, bool)>, StubFailure> {
    let module_file = format!("{relative}.pyi");
    let package_file = format!("{relative}/__init__.pyi");
    let module_exists = checked_regular_file_at(&root.directory, Path::new(&module_file))?;
    let package_exists = checked_regular_file_at(&root.directory, Path::new(&package_file))?;
    match (module_exists, package_exists) {
        (true, true) => Err(StubFailure::DuplicateModule(format!(
            "{module} has both module and package stubs"
        ))),
        (true, false) => Ok(Some((module_file, false))),
        (false, true) => Ok(Some((package_file, true))),
        (false, false) => Ok(None),
    }
}

fn checked_regular_file_at(directory: &File, relative: &Path) -> Result<bool, StubFailure> {
    match secure::open_regular_at(directory, relative) {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) if error.kind() == std::io::ErrorKind::NotADirectory => Ok(false),
        Err(error) if secure::is_nofollow_symlink(&error) => {
            Err(StubFailure::Symlink(relative.display().to_string()))
        }
        Err(error) if error.kind() == std::io::ErrorKind::InvalidInput => Ok(false),
        Err(error) => Err(StubFailure::Read {
            path: relative.display().to_string(),
            message: error.to_string(),
        }),
    }
}

/// Returns the local modules a stub imports at module scope, including those in the
/// guard branch selected for `profile`; class and function bodies are skipped.
fn local_imports(
    root: Node<'_>,
    source: &str,
    module: &str,
    package: bool,
    profile: &crate::stub::StubTargetProfile,
    roots: &[StubRoot],
) -> Result<Vec<String>, StubFailure> {
    let mut imports = BTreeSet::new();
    let mut pending = vec![root];
    while let Some(node) = pending.pop() {
        match node.kind() {
            "class_definition" | "function_definition" => continue,
            "if_statement" => {
                pending.extend(lower::selected_branch(node, source, profile));
                continue;
            }
            "import_from_statement" => {
                insert_from_statement(&mut imports, node, source, module, package, roots)?;
            }
            "import_statement" => insert_plain_imports(&mut imports, node, source, roots)?,
            _ => {}
        }
        push_named_children(&mut pending, node);
    }
    // Names outside `valid_module_name` are returned too, so the caller diagnoses them.
    Ok(imports.into_iter().filter(|name| name != module).collect())
}

/// Inserts the modules one from-import names when its base resolves outside the stdlib.
fn insert_from_statement(
    imports: &mut BTreeSet<String>,
    node: Node<'_>,
    source: &str,
    module: &str,
    package: bool,
    roots: &[StubRoot],
) -> Result<(), StubFailure> {
    match from_import_base(node, source, module, package) {
        Some(base) => insert_from_import(imports, node, source, &base, roots),
        None => Ok(()),
    }
}

/// Pushes `node`'s named children in reverse, so they pop in source order.
fn push_named_children<'tree>(pending: &mut Vec<Node<'tree>>, node: Node<'tree>) {
    for index in (0..node.named_child_count()).rev() {
        if let Some(child) = u32::try_from(index)
            .ok()
            .and_then(|index| node.named_child(index))
        {
            pending.push(child);
        }
    }
}

/// The module a from-import names: an absolute non-stdlib name as written, or a relative
/// name resolved against the importer; `None` for stdlib or unresolvable imports.
fn from_import_base(node: Node<'_>, source: &str, module: &str, package: bool) -> Option<String> {
    let module_node = node.child_by_field_name("module_name")?;
    let from = source.get(module_node.byte_range()).unwrap_or("").trim();
    if from.starts_with('.') {
        resolve_relative_import(module, package, from)
    } else if is_external_stdlib(from) {
        None
    } else {
        Some(from.to_owned())
    }
}

/// Inserts a from-import's `base` when it exists or the import names nothing, then each
/// named submodule that exists, or every named candidate when `base` is missing.
fn insert_from_import(
    imports: &mut BTreeSet<String>,
    node: Node<'_>,
    source: &str,
    base: &str,
    roots: &[StubRoot],
) -> Result<(), StubFailure> {
    let base_exists = find_module(roots, base)?.is_some();
    let names = from_import_names(node, source);
    let candidate_modules = candidate_modules(base, base_exists, &names, roots)?;
    if base_exists || names.is_empty() {
        insert_dotted_import(imports, base, roots)?;
    }
    for candidate in candidate_modules {
        insert_dotted_import(imports, &candidate, roots)?;
    }
    Ok(())
}

/// The `base.name` candidates to import: those that exist, or all when `base` is missing.
fn candidate_modules(
    base: &str,
    base_exists: bool,
    names: &[&str],
    roots: &[StubRoot],
) -> Result<Vec<String>, StubFailure> {
    let mut candidate_modules = Vec::new();
    for name in names {
        let candidate = format!("{base}.{name}");
        if find_module(roots, &candidate)?.is_some() || !base_exists {
            candidate_modules.push(candidate);
        }
    }
    Ok(candidate_modules)
}

/// The names a from-import binds, before aliasing; empty names and `*` are omitted.
fn from_import_names<'source>(node: Node<'_>, source: &'source str) -> Vec<&'source str> {
    (0..node.child_count())
        .filter_map(|index| u32::try_from(index).ok())
        .filter(|index| node.field_name_for_child(*index) == Some("name"))
        .filter_map(|index| node.child(index))
        .map(|imported| imported_name(imported, source))
        .filter(|name| !name.is_empty() && *name != "*")
        .collect()
}

/// Inserts each non-stdlib module that a plain `import` statement names.
fn insert_plain_imports(
    imports: &mut BTreeSet<String>,
    node: Node<'_>,
    source: &str,
    roots: &[StubRoot],
) -> Result<(), StubFailure> {
    let names = (0..node.child_count())
        .filter_map(|index| u32::try_from(index).ok())
        .filter_map(|index| node.child(index))
        .filter(|child| matches!(child.kind(), "dotted_name" | "aliased_import"))
        .map(|child| imported_name(child, source))
        .filter(|name| !name.is_empty() && !is_external_stdlib(name));
    for name in names {
        insert_dotted_import(imports, name, roots)?;
    }
    Ok(())
}

/// An imported dotted name, or the original name of an aliased import.
fn imported_name<'source>(imported: Node<'_>, source: &'source str) -> &'source str {
    if imported.kind() == "aliased_import" {
        imported
            .child_by_field_name("name")
            .and_then(|child| source.get(child.byte_range()))
            .unwrap_or("")
    } else {
        source.get(imported.byte_range()).unwrap_or("")
    }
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

pub(in crate::stub) fn resolve_relative_import(
    module: &str,
    package: bool,
    import: &str,
) -> Option<String> {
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
    use super::secure;
    use super::{StubFailure, StubRoot, checked_roots, find_module, local_imports, read_bounded};
    use crate::stub::syntax::ParsedStub;
    use crate::stub::{StubLimits, StubTargetProfile};
    use std::fs;
    use std::io::Read;
    use std::os::unix::fs::symlink;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicUsize, Ordering};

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
    fn find_module_reports_root_relative_path_and_package_kind() {
        let temp = OwnedTempDir::new();
        let first = temp.0.join("first");
        let second = temp.0.join("second");
        fs::create_dir_all(first.join("pkg")).unwrap();
        fs::create_dir_all(second.join("both")).unwrap();
        fs::create_dir_all(second.join("pkg")).unwrap();
        fs::write(first.join("pkg/__init__.pyi"), "").unwrap();
        fs::write(second.join("only.pyi"), "").unwrap();
        fs::write(second.join("pkg/leaf.pyi"), "").unwrap();
        fs::write(second.join("both.pyi"), "").unwrap();
        fs::write(second.join("both/__init__.pyi"), "").unwrap();
        fs::write(first.join("twice.pyi"), "").unwrap();
        fs::write(second.join("twice.pyi"), "").unwrap();
        let roots = checked_roots(&[first, second], 2).unwrap();

        assert_eq!(find_module(&roots, "absent").unwrap(), None);
        assert_eq!(
            find_module(&roots, "pkg").unwrap(),
            Some((0, "pkg/__init__.pyi".to_owned(), true))
        );
        assert_eq!(
            find_module(&roots, "only").unwrap(),
            Some((1, "only.pyi".to_owned(), false))
        );
        assert_eq!(
            find_module(&roots, "pkg.leaf").unwrap(),
            Some((1, "pkg/leaf.pyi".to_owned(), false))
        );
        assert!(matches!(
            find_module(&roots, "both"),
            Err(StubFailure::DuplicateModule(message))
                if message == "both has both module and package stubs"
        ));
        assert!(matches!(
            find_module(&roots, "twice"),
            Err(StubFailure::DuplicateModule(module)) if module == "twice"
        ));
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
        secure::open_regular_at(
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

    /// Builds roots holding `local`, `pkg` (with `child` and the `sub` package and its
    /// `leaf`), and `app` (with `mod`).
    fn import_roots(temp: &OwnedTempDir) -> Vec<StubRoot> {
        let root = temp.0.join("root");
        for directory in ["pkg/sub", "app"] {
            fs::create_dir_all(root.join(directory)).unwrap();
        }
        for file in [
            "local.pyi",
            "pkg/__init__.pyi",
            "pkg/child.pyi",
            "pkg/sub/__init__.pyi",
            "pkg/sub/leaf.pyi",
            "app/__init__.pyi",
            "app/mod.pyi",
        ] {
            fs::write(root.join(file), "").unwrap();
        }
        checked_roots(&[root], 1).unwrap()
    }

    fn imports_of(
        roots: &[StubRoot],
        module: &str,
        package: bool,
        source: &str,
    ) -> Result<Vec<String>, StubFailure> {
        let limits = StubLimits::default();
        let parsed = ParsedStub::parse(
            "test.pyi",
            source.to_owned(),
            limits.max_syntax_nodes,
            limits.max_nesting,
        )
        .unwrap();
        let profile = StubTargetProfile::new(3, 12, "linux").unwrap();
        local_imports(
            parsed.root(),
            &parsed.source,
            module,
            package,
            &profile,
            roots,
        )
    }

    #[test]
    fn local_imports_cover_each_import_form_and_scope() {
        let temp = OwnedTempDir::new();
        let roots = import_roots(&temp);
        let cases: &[(&str, bool, &str, &[&str])] = &[
            // Plain imports: names, aliases, and package parents; stdlib and self are skipped.
            (
                "app.mod",
                false,
                "import local\nimport pkg.sub.leaf as leaf\nimport typing, os.path\nimport app.mod\n",
                &["app", "local", "pkg", "pkg.sub", "pkg.sub.leaf"],
            ),
            ("app.mod", false, "import missing.deep\n", &["missing.deep"]),
            // Absolute from-imports of an existing module keep only child modules.
            (
                "app.mod",
                false,
                "from pkg import child, Item as Alias\n",
                &["pkg", "pkg.child"],
            ),
            (
                "app.mod",
                false,
                "from pkg.sub import leaf as l, Other\n",
                &["pkg", "pkg.sub", "pkg.sub.leaf"],
            ),
            ("app.mod", false, "from pkg import *\n", &["pkg"]),
            // Absolute from-imports of a missing module keep every named candidate.
            (
                "app.mod",
                false,
                "from missing import a, b as c\n",
                &["missing.a", "missing.b"],
            ),
            ("app.mod", false, "from missing import *\n", &["missing"]),
            (
                "app.mod",
                false,
                "from typing import Any\nfrom collections.abc import Sequence\n",
                &[],
            ),
            // Relative from-imports resolve against the importer.
            ("app.mod", false, "from . import mod, other\n", &["app"]),
            ("app.mod", false, "from . import *\n", &["app"]),
            ("app.mod", false, "from .. import x\n", &[]),
            ("app.mod", false, "from ..up import x\n", &[]),
            ("app", true, "from .missing import a\n", &["app.missing.a"]),
            ("app", true, "from .mod import Item\n", &["app.mod"]),
            (
                "pkg.sub",
                true,
                "from .. import child, Thing\n",
                &["pkg", "pkg.child"],
            ),
            ("pkg.sub.leaf", false, "from .. import *\n", &["pkg"]),
            // Only the selected guard branch counts; unknown guards select nothing.
            (
                "app.mod",
                false,
                "import sys\nif sys.platform == 'win32':\n    import pkg\nelif sys.platform == 'linux':\n    import local\nelse:\n    import missing\n",
                &["local"],
            ),
            (
                "app.mod",
                false,
                "import sys\nif sys.platform == 'win32':\n    import pkg\nelse:\n    from pkg import child\n",
                &["pkg", "pkg.child"],
            ),
            ("app.mod", false, "if FEATURE:\n    import pkg\n", &[]),
            // Class and function bodies are not module imports.
            (
                "app.mod",
                false,
                "class C:\n    import pkg\ndef f() -> None:\n    import local\n",
                &[],
            ),
            // Invalid module names are returned for the caller to diagnose.
            (
                "app.mod",
                false,
                "import \u{e9}t\u{e9}\n",
                &["\u{e9}t\u{e9}"],
            ),
        ];
        for (module, package, source, expected) in cases {
            assert_eq!(
                imports_of(&roots, module, *package, source).unwrap(),
                *expected,
                "{module} (package={package}): {source:?}"
            );
        }
    }

    #[test]
    fn local_imports_propagate_probe_errors_from_each_import_form() {
        let temp = OwnedTempDir::new();
        let roots = import_roots(&temp);
        let root = temp.0.join("root");
        fs::write(temp.0.join("outside.pyi"), "").unwrap();
        symlink(temp.0.join("outside.pyi"), root.join("pkg/linked.pyi")).unwrap();
        fs::create_dir(root.join("pkg/both")).unwrap();
        fs::write(root.join("pkg/both/__init__.pyi"), "").unwrap();
        fs::write(root.join("pkg/both.pyi"), "").unwrap();
        for (module, package, source) in [
            ("app.mod", false, "import pkg.linked.deeper\n"),
            ("app.mod", false, "from pkg import linked\n"),
            ("app.mod", false, "from pkg.linked import Item\n"),
            ("pkg", true, "from . import linked\n"),
            ("pkg", true, "from .linked import Item\n"),
        ] {
            assert!(
                matches!(
                    imports_of(&roots, module, package, source),
                    Err(StubFailure::Symlink(path)) if path == "pkg/linked.pyi"
                ),
                "{source:?}"
            );
        }
        for (module, package, source) in [
            ("app.mod", false, "import pkg.both.deeper\n"),
            ("app.mod", false, "from pkg import both\n"),
            ("app.mod", false, "from pkg.both import Item\n"),
            ("pkg", true, "from . import both\n"),
            ("pkg.child", false, "from .both import *\n"),
        ] {
            assert!(
                matches!(
                    imports_of(&roots, module, package, source),
                    Err(StubFailure::DuplicateModule(_))
                ),
                "{source:?}"
            );
        }
        // External stdlib names are never probed.
        fs::create_dir(root.join("typing")).unwrap();
        fs::write(root.join("typing/__init__.pyi"), "").unwrap();
        fs::write(root.join("typing.pyi"), "").unwrap();
        assert_eq!(
            imports_of(
                &roots,
                "app.mod",
                false,
                "import typing\nfrom typing import Any\n"
            )
            .unwrap(),
            Vec::<String>::new()
        );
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
