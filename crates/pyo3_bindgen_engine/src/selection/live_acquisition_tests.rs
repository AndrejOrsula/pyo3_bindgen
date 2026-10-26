//! Parser-level proof for the private live acquisition sidecar.

use super::acquisition::{BlockedKind, BlockedLookup};
use crate::annotation::AnnotationFacts;
use crate::live_operation::{self, LivePolicy};
use crate::planning::Path;
use crate::syntax::Module;
use crate::{Codegen, Config};
use pyo3::prelude::*;
use pyo3::types::PyModule;
use std::ffi::CString;
use std::fs;
use std::sync::Mutex;

static LIVE_IMPORT_FIXTURE_LOCK: Mutex<()> = Mutex::new(());

fn live_import_fixture_lock() -> std::sync::MutexGuard<'static, ()> {
    LIVE_IMPORT_FIXTURE_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

struct TempPackage(crate::bounded_consumer::OwnedTempDir);

impl TempPackage {
    fn allocate(tag: &str) -> Self {
        Self(
            crate::bounded_consumer::OwnedTempDir::allocate(tag)
                .expect("temporary package directory must be allocated exclusively"),
        )
    }

    fn path(&self) -> &std::path::Path {
        self.0.path()
    }
}

fn remove_sys_path_entry(path: &Bound<'_, pyo3::types::PyList>, expected: &str) {
    let indices = (0..path.len()).rev().filter(|index| {
        path.get_item(*index)
            .ok()
            .and_then(|entry| entry.extract::<String>().ok())
            .is_some_and(|entry| entry == expected)
    });
    for index in indices {
        path.del_item(index).expect("sys.path cleanup");
    }
}

struct SysPathEntryGuard {
    path: Py<pyo3::types::PyList>,
    expected: String,
}

impl SysPathEntryGuard {
    fn insert(path: &Bound<'_, pyo3::types::PyList>, expected: &str) -> Self {
        path.insert(0, expected).expect("sys.path insert");
        Self {
            path: path.clone().unbind(),
            expected: expected.to_owned(),
        }
    }
}

impl Drop for SysPathEntryGuard {
    fn drop(&mut self) {
        Python::attach(|py| {
            remove_sys_path_entry(self.path.bind(py), &self.expected);
        });
    }
}

fn selection_config() -> Config {
    Config {
        generate_preludes: false,
        traverse_submodules: false,
        generate_provenance: false,
        deduplicate_inherited_members: false,
        ..Config::default()
    }
}

fn parse_source(
    config: &Config,
    source: &str,
    module_name: &str,
    facts: &mut AnnotationFacts,
) -> crate::Result<Module> {
    live_operation::with_session(LivePolicy::from_config(config), |session| {
        session.execute_module(config, source, &Path::from_py(module_name), facts)
    })
}

fn parse_preloaded(
    config: &Config,
    source: &str,
    module_name: &str,
    facts: &mut AnnotationFacts,
) -> crate::Result<Module> {
    #[cfg(not(any(PyPy, GraalPy)))]
    Python::initialize();
    Python::attach(|py| {
        live_operation::prime(py)?;
        let source = CString::new(source).expect("test source has no NUL");
        let module_name_c = CString::new(module_name).expect("test module name has no NUL");
        let module = PyModule::from_code(
            py,
            source.as_c_str(),
            pyo3::ffi::c_str!("live_acquisition_preloaded.py"),
            module_name_c.as_c_str(),
        )?;
        live_operation::with_preloaded(&module, LivePolicy::from_config(config), |_| {
            live_operation::LiveSession::inspect_module(config, &module, None, facts)
        })
    })
}

fn blocked(facts: &AnnotationFacts, path: &str) -> BlockedLookup {
    let selection = facts.selection().expect("selection sidecar enabled");
    selection
        .blocked
        .get(&Path::from_py(path))
        .copied()
        .unwrap_or_else(|| panic!("missing blocked fact for {path}: {:?}", selection.blocked))
}

#[test]
fn source_and_preloaded_acquisition_keep_selection_private() {
    let config = selection_config();
    let source = "class Item:\n    def value(self) -> int: return 1\n";

    let mut source_facts = AnnotationFacts::default();
    source_facts.enable_selection();
    let source_module = parse_source(
        &config,
        source,
        "live_acquisition_source",
        &mut source_facts,
    )
    .expect("source acquisition succeeds");

    let mut preloaded_facts = AnnotationFacts::default();
    preloaded_facts.enable_selection();
    let preloaded_module = parse_preloaded(
        &config,
        source,
        "live_acquisition_preloaded",
        &mut preloaded_facts,
    )
    .expect("preloaded acquisition succeeds");

    assert_eq!(source_module.classes.len(), 1);
    assert_eq!(preloaded_module.classes.len(), 1);
    assert!(source_facts.capture().is_none());
    assert!(preloaded_facts.capture().is_none());
    assert!(source_facts.selection().is_some());
    assert!(preloaded_facts.selection().is_some());

    let source_emitted = Codegen::new(config.clone())
        .with_live_selection(
            &["live_acquisition_source_terminal.Item"],
            super::ReferencedTypes::Include,
        )
        .expect("source selection activation")
        .module_from_str(source, "live_acquisition_source_terminal")
        .expect("source registration")
        .generate_selected_fixture()
        .expect("source selected terminal");
    assert!(
        source_emitted
            .artifact
            .contents()
            .contains("pub struct Item")
    );

    #[cfg(not(any(PyPy, GraalPy)))]
    Python::initialize();
    let preloaded_emitted = Python::attach(|py| -> crate::Result<_> {
        live_operation::prime(py)?;
        let source_code = CString::new(source).expect("test source has no NUL");
        let module_name = CString::new("live_acquisition_preloaded_terminal")
            .expect("test module name has no NUL");
        let module = PyModule::from_code(
            py,
            source_code.as_c_str(),
            pyo3::ffi::c_str!("live_acquisition_preloaded_terminal.py"),
            module_name.as_c_str(),
        )?;
        Codegen::new(config.clone())
            .with_live_selection(
                &["live_acquisition_preloaded_terminal.Item"],
                super::ReferencedTypes::Include,
            )?
            .module(&module)?
            .generate_selected_fixture()
    })
    .expect("preloaded selected terminal");
    assert!(
        preloaded_emitted
            .artifact
            .contents()
            .contains("pub struct Item")
    );
}

#[test]
fn parser_records_filtered_deep_paths_and_disabled_enum_headers() {
    let mut config = selection_config();
    config.generate_enums = false;
    let source = "from enum import Enum\nclass Mode(Enum):\n    A = 1\nclass Foreign:\n    pass\nForeign.__module__ = '_private.origin'\nclass Imported:\n    pass\nImported.__module__ = 'live_origin'\nImported.__name__ = '_Hidden'\n_hidden = Foreign\nimport sys as _sys\nimport types as _types\n_private = _types.ModuleType('_private')\n_private.__path__ = []\n_origin = _types.ModuleType('_private.origin')\n_private.origin = _origin\n_origin.Foreign = Imported\n_sys.modules['_private'] = _private\n_sys.modules['_private.origin'] = _origin\nfrom _private.origin import Foreign as Alias\ndel _sys.modules['_private.origin']\ndel _sys.modules['_private']\n";
    let mut facts = AnnotationFacts::default();
    facts.enable_selection();

    let module = parse_source(&config, source, "live_acquisition_filtered", &mut facts)
        .expect("filtered source remains parseable");
    let selection = facts.selection().expect("selection sidecar enabled");

    assert!(
        module.enums.is_empty(),
        "disabled enum is omitted from the model"
    );
    assert!(
        selection
            .enum_headers
            .contains(&Path::from_py("live_acquisition_filtered.Mode"))
    );
    assert_eq!(
        blocked(&facts, "live_acquisition_filtered.Mode").kind,
        BlockedKind::Disabled
    );
    assert_eq!(
        blocked(&facts, "live_acquisition_filtered._hidden").kind,
        BlockedKind::Disabled
    );
    assert_eq!(
        blocked(&facts, "live_acquisition_filtered.Foreign").kind,
        BlockedKind::Disabled
    );
    assert_eq!(
        blocked(&facts, "live_acquisition_filtered.Alias").kind,
        BlockedKind::Disabled
    );
    assert_eq!(
        blocked(&facts, "live_origin._Hidden").kind,
        BlockedKind::Disabled
    );
    assert_eq!(
        blocked(&facts, "_private.origin"),
        BlockedLookup {
            kind: BlockedKind::Disabled,
            descendants: true,
        }
    );
}

#[test]
fn unsupported_and_filtered_class_roots_report_observed_boundaries() {
    let source = "from typing import ClassVar\nclass BadDescriptor:\n    def __get__(self, instance, owner): raise RuntimeError('blocked')\nclass C:\n    _hidden = 1\n    _annotation: int\n    static: ClassVar[int]\n    class Nested:\n        pass\n    bad_descriptor = BadDescriptor()\n";
    let config = selection_config();
    for (root, expected) in [
        ("live_acquisition_boundaries.C._hidden", "DisabledRoot"),
        ("live_acquisition_boundaries.C._annotation", "DisabledRoot"),
        ("live_acquisition_boundaries.C.static", "UnsupportedRoot"),
        ("live_acquisition_boundaries.C.Nested", "UnsupportedRoot"),
        (
            "live_acquisition_boundaries.C.Nested.deep",
            "UnacquiredRoot",
        ),
        (
            "live_acquisition_boundaries.C.bad_descriptor",
            "UnacquiredRoot",
        ),
    ] {
        let error = Codegen::new(config.clone())
            .with_live_selection(&[root], super::ReferencedTypes::Include)
            .expect("selection activation")
            .module_from_str(source, "live_acquisition_boundaries")
            .expect("boundary source registration")
            .generate_selected_fixture()
            .err()
            .expect("boundary root must fail honestly");
        assert!(
            error.to_string().contains(expected),
            "{root} produced an unexpected error: {error}"
        );
    }
}

#[test]
fn unvisited_child_filename_does_not_disable_an_acquired_direct_binding() {
    let directory = TempPackage::allocate("live-discovery-binding-collision");
    fs::write(
        directory.path().join("C.py"),
        "raise RuntimeError('unvisited child must not execute')\n",
    )
    .expect("write unvisited child");
    let package_path = serde_json::to_string(
        directory
            .path()
            .to_str()
            .expect("temporary package path is UTF-8"),
    )
    .expect("temporary package path serializes as JSON");
    let _fixture_lock = live_import_fixture_lock();
    for (declaration_index, declaration) in [
        "class C:\n    def leaf(self) -> int: return 1\n",
        "def C(value: int) -> int: return value\n",
        "C = 1\n",
        "from enum import Enum\nclass C(Enum):\n    Value = 1\n",
    ]
    .into_iter()
    .enumerate()
    {
        let source = format!("__path__ = [{package_path}]\n{declaration}");
        for (policy_index, policy) in [
            super::ReferencedTypes::Include,
            super::ReferencedTypes::Dynamic,
        ]
        .into_iter()
        .enumerate()
        {
            // Each live source registration owns a name/hash pair. Keep each fixture unique
            // instead of reusing a name for different source declarations.
            let module_name =
                format!("live_discovery_collision_{declaration_index}_{policy_index}");
            let selected_type = format!("{module_name}.C");
            let emitted = Codegen::new(selection_config())
                .with_live_selection(&[selected_type.as_str()], policy)
                .expect("selection activation")
                .module_from_str(&source, &module_name)
                .expect("direct binding registration")
                .generate_selected_fixture()
                .expect("the acquired direct binding wins over the unvisited filename");
            assert!(
                emitted
                    .selection
                    .expect("selected generation includes its selection manifest")
                    .selection
                    .retained
                    .contains_key(&selected_type)
            );
        }
    }

    // Discovery rejects the private package path, but the acquired integer's defining
    // module is builtins. Its allowed direct binding must still win that filename.
    Codegen::new(selection_config())
        .with_live_selection(
            &["_live_discovery_collision.C"],
            super::ReferencedTypes::Include,
        )
        .expect("direct binding selection activates")
        .module_from_str(
            &format!("__path__ = [{package_path}]\nC = 1\n"),
            "_live_discovery_collision",
        )
        .expect("direct binding source registers")
        .generate_selected_fixture()
        .expect("a discovery filter cannot disable an allowed direct property");

    let error = Codegen::new(selection_config())
        .with_live_selection(
            &["live_discovery_without_binding.C"],
            super::ReferencedTypes::Include,
        )
        .expect("direct binding selection activates")
        .module_from_str(
            &format!("__path__ = [{package_path}]\nvalue = 1\n"),
            "live_discovery_without_binding",
        )
        .expect("direct binding source registers")
        .generate_selected_fixture()
        .err()
        .expect("an unvisited child without a direct binding remains disabled");
    assert!(error.to_string().contains("DisabledRoot"), "{error}");
}

#[test]
fn flat_hierarchy_is_recorded_once_without_changing_legacy_model() {
    let config = selection_config();
    let source = "class Base:\n    def inherited(self) -> int: return 1\nclass Child(Base):\n    def own(self) -> int: return 2\n";
    let mut facts = AnnotationFacts::default();
    facts.enable_selection();
    let module = parse_source(&config, source, "live_acquisition_hierarchy", &mut facts)
        .expect("hierarchy source succeeds");

    let child = module
        .classes
        .iter()
        .find(|class| class.name == Path::from_py("live_acquisition_hierarchy.Child"))
        .expect("child class acquired");
    assert_eq!((child.base_class_paths()).len(), 0);
    let hierarchy = &facts
        .selection()
        .expect("selection sidecar enabled")
        .hierarchies[&Path::from_py("live_acquisition_hierarchy.Child")];
    assert!(hierarchy.complete);
    assert_eq!(
        hierarchy.direct_bases,
        vec![Path::from_py("live_acquisition_hierarchy.Base")]
    );
    assert!(
        hierarchy
            .mro
            .contains(&Path::from_py("live_acquisition_hierarchy.Base"))
    );
    assert_eq!(
        hierarchy.owners["inherited"],
        Path::from_py("live_acquisition_hierarchy.Base")
    );
}

#[test]
fn unavailable_hierarchy_marks_sidecar_incomplete() {
    let config = selection_config();
    let source = "def make():\n    class LocalBase:\n        pass\n    LocalBase.__qualname__ = ''\n    class Child(LocalBase):\n        pass\n    return Child\nChild = make()\n";
    let mut facts = AnnotationFacts::default();
    facts.enable_selection();
    let _module = parse_source(&config, source, "live_acquisition_unavailable", &mut facts)
        .expect("unavailable hierarchy remains parseable");

    let hierarchy = &facts
        .selection()
        .expect("selection sidecar enabled")
        .hierarchies[&Path::from_py("live_acquisition_unavailable.Child")];
    assert!(
        !hierarchy.complete,
        "unexpected complete hierarchy: {hierarchy:?}"
    );
}

#[test]
fn recovered_import_preserves_source_member_identity() {
    let unique = format!(
        "live_acquisition_recovered_{}_{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock after epoch")
            .as_nanos()
    );
    let package_dir = TempPackage::allocate(&unique);
    let package_root = package_dir.path().join(&unique);
    fs::create_dir(&package_root).expect("create package directory");
    fs::write(
        package_root.join("__init__.py"),
        "from .child import Foo as child\n",
    )
    .expect("write package");
    fs::write(
        package_root.join("child.py"),
        "class Foo:\n    def leaf(self) -> int: return 1\n",
    )
    .expect("write child");

    let _fixture_lock = live_import_fixture_lock();
    #[cfg(not(any(PyPy, GraalPy)))]
    Python::initialize();
    let result = Python::attach(|py| {
        // Hold the runtime lock across import and parsing, as a live session does. On a
        // free-threaded interpreter another test's stdlib restoration can otherwise
        // rebuild `pkgutil`'s globals mid-discovery and silently drop the child.
        let _runtime = crate::io_utils::acquire_python_runtime(py).expect("runtime lock");
        live_operation::prime(py).expect("runtime priming succeeds");
        let sys = py.import(pyo3::intern!(py, "sys")).expect("sys import");
        let sys_path = sys
            .getattr(pyo3::intern!(py, "path"))
            .expect("sys.path")
            .cast_into::<pyo3::types::PyList>()
            .expect("sys.path list");
        let parent = package_root
            .parent()
            .expect("package has parent")
            .to_string_lossy()
            .into_owned();
        let _sys_path_guard = SysPathEntryGuard::insert(&sys_path, parent.as_str());
        let import_name = CString::new(unique.as_str()).expect("name has no NUL");
        let package = py.import(import_name.as_c_str()).expect("package import");
        let mut config = selection_config();
        config.traverse_submodules = true;
        let mut facts = AnnotationFacts::default();
        facts.enable_selection();
        let module = Module::parse_named(&config, &package, Path::from_py(&unique), &mut facts)
            .expect("package parse");
        assert!(
            module.submodules.is_empty(),
            "shadowed child is recovered into parent"
        );
        assert!(
            module
                .classes
                .iter()
                .any(|class| class.name == Path::from_py(&format!("{unique}.child")))
        );
        let target = format!("{unique}.child.leaf");
        let source_member = format!("{unique}.child.Foo.leaf");
        assert_eq!(facts.member_owner(&target), Some(source_member.as_str()));
        assert!(facts.capture().is_none());

        let result = Codegen::new(config)
            .with_live_selection(&[target.as_str()], super::ReferencedTypes::Include)
            .expect("selection activation")
            .module_name(&unique)
            .expect("recovered package registration")
            .generate_selected_fixture();
        let Err(error) = result else {
            panic!("source owner outside the acquired graph was accepted");
        };
        assert!(
            error.to_string().contains("UnacquiredRoot"),
            "unexpected recovered-owner error: {error}"
        );

        let modules = sys
            .getattr(pyo3::intern!(py, "modules"))
            .expect("sys.modules")
            .cast_into::<pyo3::types::PyDict>()
            .expect("sys.modules dict");
        let _ = modules.del_item(import_name.as_c_str());
        let _ = modules.del_item(format!("{unique}.child"));
        Ok::<_, PyErr>(())
    });
    result.expect("recovered import test");
}

#[test]
fn recovered_disabled_enum_alias_keeps_known_identity() {
    let unique = format!(
        "live_acquisition_recovered_enum_{}_{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock after epoch")
            .as_nanos()
    );
    let package_dir = TempPackage::allocate(&unique);
    let package_root = package_dir.path().join(&unique);
    fs::create_dir(&package_root).expect("create package directory");
    fs::write(
        package_root.join("__init__.py"),
        "from .child import Mode as child\ndef use(value: 'child') -> 'child': return value\n",
    )
    .expect("write package");
    fs::write(
        package_root.join("child.py"),
        "from enum import Enum\nclass Mode(Enum):\n    A = 1\n",
    )
    .expect("write child");

    let _fixture_lock = live_import_fixture_lock();
    #[cfg(not(any(PyPy, GraalPy)))]
    Python::initialize();
    let result = Python::attach(|py| {
        // Hold the runtime lock across import and parsing, as a live session does. On a
        // free-threaded interpreter another test's stdlib restoration can otherwise
        // rebuild `pkgutil`'s globals mid-discovery and silently drop the child.
        let _runtime = crate::io_utils::acquire_python_runtime(py).expect("runtime lock");
        live_operation::prime(py).expect("runtime priming succeeds");
        let sys = py.import(pyo3::intern!(py, "sys")).expect("sys import");
        let sys_path = sys
            .getattr(pyo3::intern!(py, "path"))
            .expect("sys.path")
            .cast_into::<pyo3::types::PyList>()
            .expect("sys.path list");
        let parent = package_root
            .parent()
            .expect("package has parent")
            .to_string_lossy()
            .into_owned();
        let _sys_path_guard = SysPathEntryGuard::insert(&sys_path, parent.as_str());
        let import_name = CString::new(unique.as_str()).expect("name has no NUL");
        let package = py.import(import_name.as_c_str()).expect("package import");
        let mut config = selection_config();
        config.generate_enums = false;
        config.traverse_submodules = true;

        let mut facts = AnnotationFacts::default();
        facts.enable_selection();
        let module = Module::parse_named(&config, &package, Path::from_py(&unique), &mut facts)
            .expect("package parse");
        let alias = Path::from_py(&format!("{unique}.child"));
        assert_eq!((module.enums).len(), 0);
        let selection = facts.selection().expect("selection sidecar enabled");
        assert!(selection.enum_headers.contains(&alias));
        assert_eq!(selection.blocked[&alias].kind, BlockedKind::Disabled);

        let alias_name = alias.to_py();
        let disabled_root = Codegen::new(config.clone())
            .with_live_selection(&[alias_name.as_str()], super::ReferencedTypes::Include)
            .expect("selection activation")
            .module_name(&unique)
            .expect("package registration")
            .generate_selected_fixture()
            .err()
            .expect("disabled recovered enum root must fail");
        assert!(
            disabled_root.to_string().contains("DisabledRoot"),
            "unexpected disabled enum root error: {disabled_root}"
        );

        let function_root = format!("{unique}.use");
        let disabled_dependency = Codegen::new(config)
            .with_live_selection(&[function_root.as_str()], super::ReferencedTypes::Include)
            .expect("selection activation")
            .module_name(&unique)
            .expect("package registration")
            .generate_selected_fixture()
            .err()
            .expect("function with disabled enum dependency must fail");
        assert!(
            disabled_dependency
                .to_string()
                .contains("DisabledDependency"),
            "unexpected disabled enum dependency error: {disabled_dependency}"
        );

        let modules = sys
            .getattr(pyo3::intern!(py, "modules"))
            .expect("sys.modules")
            .cast_into::<pyo3::types::PyDict>()
            .expect("sys.modules dict");
        let _ = modules.del_item(import_name.as_c_str());
        let _ = modules.del_item(format!("{unique}.child"));
        Ok::<_, PyErr>(())
    });
    result.expect("recovered disabled enum test");
}

#[test]
fn failed_child_discards_partial_model_but_records_boundary() {
    let unique = format!(
        "live_acquisition_failed_child_{}_{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock after epoch")
            .as_nanos()
    );
    let package_dir = TempPackage::allocate(&unique);
    let package_root = package_dir.path().join(&unique);
    fs::create_dir(&package_root).expect("create package directory");
    fs::write(package_root.join("__init__.py"), "value = 1\n").expect("write package");
    fs::write(
        package_root.join("child.py"),
        "class _BadDescriptor:\n    def __get__(self, instance, owner): raise RuntimeError('inaccessible before rollback')\nclass AValid:\n    bad = _BadDescriptor()\n    def keep(self) -> int: return 1\nclass ZInvalid:\n    pass\nZInvalid.__module__ = 'bad..module'\n",
    )
    .expect("write partially invalid child");

    let _fixture_lock = live_import_fixture_lock();
    #[cfg(not(any(PyPy, GraalPy)))]
    Python::initialize();
    let result = Python::attach(|py| {
        // Hold the runtime lock across import and parsing, as a live session does. On a
        // free-threaded interpreter another test's stdlib restoration can otherwise
        // rebuild `pkgutil`'s globals mid-discovery and silently drop the child.
        let _runtime = crate::io_utils::acquire_python_runtime(py).expect("runtime lock");
        live_operation::prime(py).expect("runtime priming succeeds");
        let sys = py.import(pyo3::intern!(py, "sys")).expect("sys import");
        let sys_path = sys.getattr(pyo3::intern!(py, "path")).expect("sys.path");
        let sys_path = sys_path
            .cast_into::<pyo3::types::PyList>()
            .expect("sys.path list");
        let parent = package_root
            .parent()
            .expect("package has parent")
            .to_string_lossy()
            .into_owned();
        let _sys_path_guard = SysPathEntryGuard::insert(&sys_path, parent.as_str());
        let import_name = CString::new(unique.as_str()).expect("name has no NUL");
        let package = py.import(import_name.as_c_str()).expect("package import");
        let mut facts = AnnotationFacts::default();
        facts.enable_selection();
        let mut config = selection_config();
        config.traverse_submodules = true;
        let module = Module::parse_named(&config, &package, Path::from_py(&unique), &mut facts)
            .expect("package parse");
        let boundary = blocked(&facts, &format!("{unique}.child"));
        assert_eq!(boundary.kind, BlockedKind::Unacquired);
        assert!(boundary.descendants);
        assert_eq!((module.submodules).len(), 0);
        assert!(facts.capture().is_none());
        assert!(
            facts
                .selection()
                .expect("selection sidecar enabled")
                .hierarchies
                .keys()
                .all(|path| !path.starts_with(&Path::from_py(&format!("{unique}.child"))))
        );
        assert!(
            facts
                .get_type_declaration(&format!("{unique}.child.AValid"))
                .is_none()
        );
        let ordinary = Codegen::new(config.clone())
            .module_name(&unique)
            .expect("ordinary package registration")
            .generate_artifact_with_report()
            .expect("ordinary failed-child generation");
        let root = format!("{unique}.value");
        let selected = Codegen::new(config)
            .with_live_selection(&[&root], super::ReferencedTypes::Include)
            .expect("selection activation")
            .module_name(&unique)
            .expect("selected package registration")
            .generate_selected_fixture()
            .expect("selected failed-child generation");
        assert!(!ordinary.report.complete);
        assert_eq!(selected.generated.report.complete, ordinary.report.complete);
        super::semantic_tests::assert_manifest_artifact(&selected);
        assert!(
            !selected
                .semantic
                .as_ref()
                .expect("selected generation includes its semantic manifest")
                .acquisition
                .complete
        );
        assert_eq!(
            selected.generated.report.diagnostics,
            ordinary.report.diagnostics
        );
        assert!(ordinary.report.diagnostics.iter().any(|diagnostic| {
            diagnostic.code == "discovery_submodule_failed"
                && diagnostic.path == Some(format!("{unique}.child"))
        }));
        let modules = sys
            .getattr(pyo3::intern!(py, "modules"))
            .expect("sys.modules");
        let modules = modules
            .cast_into::<pyo3::types::PyDict>()
            .expect("sys.modules dict");
        let _ = modules.del_item(import_name.as_c_str());
        Ok::<_, PyErr>(())
    });
    result.expect("failed child remains a best-effort boundary");
}

#[test]
fn failed_dependency_records_unacquired_deep_origin() {
    let config = selection_config();
    let module = Module::from_ir(
        &config,
        &serde_json::from_value(serde_json::json!({
            "name": "live_acquisition_dependency",
            "is_package": false,
            "imports": [{
                "origin": "live_acquisition_missing.deep.Target",
                "target": "live_acquisition_dependency.Target"
            }]
        }))
        .expect("dependency fixture schema"),
    )
    .expect("dependency fixture module");
    let mut facts = AnnotationFacts::default();
    facts.enable_selection();
    let output = live_operation::with_session(LivePolicy::from_config(&config), |session| {
        session.discover_dependencies(&config, &[module], &mut facts)
    })
    .expect("dependency discovery remains best effort");
    assert_eq!((output.modules).len(), 0);
    assert_eq!(
        blocked(&facts, "live_acquisition_missing.deep.Target"),
        BlockedLookup {
            kind: BlockedKind::Unacquired,
            descendants: true,
        }
    );
}

#[test]
fn discovered_dependency_acquisition_reaches_selected_terminal() {
    let unique = format!(
        "live_acquisition_dependency_success_{}_{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock after epoch")
            .as_nanos()
    );
    let source = format!("from {unique} import terminal\n");

    let _fixture_lock = live_import_fixture_lock();
    #[cfg(not(any(PyPy, GraalPy)))]
    Python::initialize();
    let result = Python::attach(|py| -> crate::Result<_> {
        live_operation::prime(py)?;
        let dependency_source = "def terminal(value: int) -> int: return value\n";
        let dependency_source =
            CString::new(dependency_source).expect("dependency source has no NUL");
        let dependency_name = CString::new(unique.as_str()).expect("dependency name has no NUL");
        let dependency = PyModule::from_code(
            py,
            dependency_source.as_c_str(),
            pyo3::ffi::c_str!("live_acquisition_dependency_success.py"),
            dependency_name.as_c_str(),
        )?;
        let sys = py.import(pyo3::intern!(py, "sys"))?;
        let modules = sys
            .getattr(pyo3::intern!(py, "modules"))?
            .cast_into::<pyo3::types::PyDict>()
            .map_err(PyErr::from)?;
        modules.set_item(dependency_name.as_c_str(), &dependency)?;

        let config = Config {
            generate_dependencies: true,
            ..selection_config()
        };
        let root = format!("{unique}.terminal");
        let emitted = Codegen::new(config)
            .with_live_selection(&[root.as_str()], super::ReferencedTypes::Include)?
            .module_from_str(&source, "live_acquisition_dependency_consumer")?
            .generate_selected_fixture()?;
        assert!(emitted.artifact.contents().contains("pub fn terminal"));

        let _ = modules.del_item(dependency_name.as_c_str());
        Ok(emitted)
    })
    .expect("discovered dependency selected terminal");
    assert!(result.artifact.contents().contains("pub fn terminal"));
}
