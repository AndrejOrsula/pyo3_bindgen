use super::*;
use crate::live_enum_values::RequestedFamily;
use crate::report::DomainSeverity;
use crate::runtime_sentinels::TestAttributeRestore;
use crate::schema::{FunctionIr, FunctionKindIr, MethodKindIr, ModuleIr};
use crate::syntax::ImportMode;
use crate::{io_utils, runtime_sentinels};
use pyo3::types::{PyAnyMethods, PyDict, PyDictMethods, PyType};
use std::path::PathBuf;
use std::time::SystemTime;
use std::{env, fs, iter, process, slice, time};

#[test]
fn aggregate_enum_member_cap_precedes_live_member_reads() {
    Python::initialize();
    Python::attach(|py| {
        let _runtime_permit = io_utils::acquire_python_runtime(py)
            .expect("module test should acquire the Python runtime permit");
        let globals = PyDict::new(py);
        py.run(
            pyo3::ffi::c_str!(
                r#"import enum
member_reads = []
class Counted(enum.IntFlag):
    FIRST = 1
    SECOND = 2
    def __getattribute__(self, name):
        if name in ('name', 'value'):
            member_reads.append(name)
        return super().__getattribute__(name)
member_reads.clear()
"#
            ),
            Some(&globals),
            None,
        )
        .expect("enum fixture should execute");
        let class = globals
            .get_item("Counted")
            .expect("enum fixture should expose Counted")
            .expect("Counted should be present in fixture globals")
            .cast_into::<PyType>()
            .expect("Counted should be a Python class");
        let mut remaining_members = 1;
        let error = PyEnum::parse_with_values(
            &Config::default(),
            &class,
            Path::from_py("fixture.Counted"),
            Some(RequestedFamily::FlagBits),
            &mut remaining_members,
        )
        .expect_err("an over-budget group must fail before visiting members");
        assert!(
            matches!(error, crate::PyBindgenError::CodegenError(message) if message.contains("total acquisition limit"))
        );
        let member_reads = globals
            .get_item("member_reads")
            .expect("enum fixture should expose member_reads")
            .expect("member_reads should be present in fixture globals")
            .extract::<Vec<String>>()
            .expect("member_reads should be a list of names");
        assert!(
            member_reads.is_empty(),
            "member reads occurred: {member_reads:?}"
        );
    });
}

#[test]
fn private_ir_lowering_rejects_module_method_invariant() {
    let ir = ModuleIr {
        name: "module_method_invariant".to_owned(),
        docstring: None,
        is_package: false,
        classes: Vec::new(),
        enums: Vec::new(),
        functions: vec![FunctionIr {
            name: "module_method_invariant.bound".to_owned(),
            kind: FunctionKindIr::Method {
                method_type: MethodKindIr::Instance,
            },
            params: Vec::new(),
            return_type: String::new(),
            docstring: None,
        }],
        properties: Vec::new(),
        submodules: Vec::new(),
        prelude: Vec::new(),
        imports: Vec::new(),
        type_vars: Vec::new(),
    };

    let error = Module::from_ir(&Config::default(), &ir)
        .expect_err("private IR bypass must reject module methods explicitly");
    match error {
        crate::PyBindgenError::CodegenError(message) => assert_eq!(
            message,
            "module lowering invariant violated: module-level function \
                 'module_method_invariant.bound' cannot use FunctionKindIr::Method"
        ),
        other => panic!("unexpected lowering error: {other:?}"),
    }
}

fn imported_fingerprint_fixture() -> Module {
    fn mark_imported(module: &mut Module) {
        module.ir_input_hash = None;
        for submodule in &mut module.submodules {
            mark_imported(submodule);
        }
    }
    let ir = serde_json::from_value(serde_json::json!({
        "name": "fingerprint_fixture",
        "docstring": "fixed fixture",
        "is_package": true,
        "prelude": ["Widget", "Mode"],
        "imports": [{
            "origin": "fingerprint_fixture.child.Item",
            "target": "fingerprint_fixture.Item"
        }],
        "type_vars": ["fingerprint_fixture.T"],
        "enums": [{
            "name": "fingerprint_fixture.Mode",
            "kind": "StrEnum",
            "variants": [{"py_name": "FAST", "value_repr": "'fast'"}],
            "aliases": [{
                "py_name": "QUICK",
                "target_py_name": "FAST",
                "value_repr": "'fast'"
            }]
        }],
        "classes": [{
            "name": "fingerprint_fixture.Widget",
            "docstring": "fixture class",
            "methods": [{
                "name": "fingerprint_fixture.Widget.render",
                "kind": {"Method": {"method_type": "Instance"}},
                "params": [
                    {
                        "name": "self",
                        "kind": "PositionalOrKeyword",
                        "annotation": "fingerprint_fixture.Widget"
                    },
                    {
                        "name": "values",
                        "kind": "PositionalOrKeyword",
                        "annotation": "list[int]",
                        "has_default": true
                    }
                ],
                "return_type": "str",
                "docstring": "render values"
            }],
            "properties": [{
                "name": "fingerprint_fixture.Widget.enabled",
                "py_type": "bool",
                "setter_type": "bool",
                "readonly": false,
                "docstring": "enabled state",
                "setter_docstring": "set enabled state"
            }]
        }],
        "functions": [{
            "name": "fingerprint_fixture.make_widget",
            "kind": "Function",
            "params": [{
                "name": "name",
                "kind": "KeywordOnly",
                "annotation": "str"
            }],
            "return_type": "fingerprint_fixture.Widget"
        }],
        "properties": [{
            "name": "fingerprint_fixture.version",
            "py_type": "int",
            "readonly": true
        }],
        "submodules": [{
            "name": "fingerprint_fixture.child",
            "is_package": false,
            "type_vars": ["fingerprint_fixture.child.Item"]
        }]
    }))
    .expect("imported-module fingerprint IR fixture should deserialize");
    let mut module = Module::from_ir(&Config::default(), &ir)
        .expect("imported-module fingerprint fixture should lower");

    mark_imported(&mut module);
    module
}

#[test]
fn imported_module_fingerprint_matches_expected_hash() {
    let module = imported_fingerprint_fixture();

    assert_eq!(
        module
            .input_hash()
            .expect("module input hash should compute"),
        "fnv1a64:fbbe4d94b534df57",
        "changing the imported-module fingerprint alters input hashes",
    );
}

#[test]
fn imported_module_fingerprint_ignores_non_shape_fields() {
    let module = imported_fingerprint_fixture();
    let expected = module
        .imported_module_fingerprint()
        .expect("imported-module fingerprint should serialize");

    let mut changed = module;
    changed.source_code = Some("print('not part of imported shape')".to_owned());
    changed.ir_input_hash = Some("fnv1a64:ffffffffffffffff".to_owned());
    changed.diagnostics.push(DomainDiagnostic {
        severity: DomainSeverity::Warning,
        code: "fixture_warning".into(),
        path: Some("fingerprint_fixture".to_owned()),
        message: "not part of imported shape".to_owned(),
    });

    assert_eq!(
        changed
            .imported_module_fingerprint()
            .expect("changed imported-module fingerprint should serialize"),
        expected
    );
}

#[test]
fn imported_module_fingerprint_tracks_shape_fields() {
    let module = imported_fingerprint_fixture();
    let expected = module
        .imported_module_fingerprint()
        .expect("imported-module fingerprint should serialize");

    let mut changed = module.clone();
    changed.docstring = Some("changed fixture".to_owned());
    assert_ne!(
        changed
            .imported_module_fingerprint()
            .expect("changed docstring fingerprint should serialize"),
        expected
    );

    let mut changed = module.clone();
    let mut import = changed.imports[0].clone();
    import.target = Path::from_py("fingerprint_fixture.OtherItem");
    changed.imports.push(import);
    assert_ne!(
        changed
            .imported_module_fingerprint()
            .expect("changed import fingerprint should serialize"),
        expected
    );

    let mut changed = module.clone();
    let mut submodule = changed.submodules[0].clone();
    submodule.name = Path::from_py("fingerprint_fixture.other_child");
    changed.submodules.push(submodule);
    assert_ne!(
        changed
            .imported_module_fingerprint()
            .expect("changed submodule fingerprint should serialize"),
        expected
    );

    let mut changed = module.clone();
    let mut py_enum = changed.enums[0].clone();
    py_enum.name = Path::from_py("fingerprint_fixture.OtherMode");
    changed.enums.push(py_enum);
    assert_ne!(
        changed
            .imported_module_fingerprint()
            .expect("changed enum fingerprint should serialize"),
        expected
    );

    let mut changed = module.clone();
    let mut class = changed.classes[0].clone();
    class.name = Path::from_py("fingerprint_fixture.OtherWidget");
    changed.classes.push(class);
    assert_ne!(
        changed
            .imported_module_fingerprint()
            .expect("changed class fingerprint should serialize"),
        expected
    );

    let mut changed = module.clone();
    changed.classes[0]
        .direct_base_classes
        .push(Path::from_py("fingerprint_fixture.Base"));
    assert_ne!(
        changed
            .imported_module_fingerprint()
            .expect("changed base fingerprint should serialize"),
        expected,
        "direct-base changes can alter MRO without changing dir() members",
    );

    let mut changed = module.clone();
    let mut function = changed.functions[0].clone();
    function.name = Path::from_py("fingerprint_fixture.other_widget");
    changed.functions.push(function);
    assert_ne!(
        changed
            .imported_module_fingerprint()
            .expect("changed function fingerprint should serialize"),
        expected
    );

    let mut reordered = module;
    let mut function = reordered.functions[0].clone();
    function.name = Path::from_py("fingerprint_fixture.other_widget");
    reordered.functions.push(function);
    let ordered_hash = reordered
        .imported_module_fingerprint()
        .expect("ordered imported-module fingerprint should serialize");
    reordered.functions.swap(0, 1);
    assert_ne!(
        reordered
            .imported_module_fingerprint()
            .expect("reordered fingerprint should serialize"),
        ordered_hash,
        "fingerprints must preserve generation-relevant vector order",
    );
}

#[test]
fn submodule_discovery_uses_canonical_pkgutil_and_restores_target_poison() {
    struct RemoveDirectory(PathBuf);
    impl Drop for RemoveDirectory {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
    Python::initialize();
    let unique = SystemTime::now()
        .duration_since(time::UNIX_EPOCH)
        .expect("system clock should be after the UNIX epoch")
        .as_nanos();
    let package_dir = env::temp_dir().join(format!(
        "pyo3_bindgen_pkgutil_guard_{}_{}",
        process::id(),
        unique,
    ));
    fs::create_dir_all(&package_dir).expect("temporary package directory should be created");
    let _package_dir_cleanup = RemoveDirectory(package_dir.clone());
    fs::write(package_dir.join("child.py"), "").expect("child module fixture should be written");

    let (discovered, poison_restored) = Python::attach(|py| {
        io_utils::with_suppressed_python_output(py, false, false, || {
            runtime_sentinels::prime(py)?;
            let pkgutil = py.import(pyo3::intern!(py, "pkgutil"))?;
            let _restore = TestAttributeRestore::new(py, &pkgutil, "iter_modules")?;
            let poison = py.eval(pyo3::ffi::c_str!("lambda paths: ()"), None, None)?;
            pkgutil.setattr(pyo3::intern!(py, "iter_modules"), &poison)?;

            let module = PyModule::new(py, "pkgutil_guard_fixture")?;
            module.setattr(
                pyo3::intern!(py, "__path__"),
                [package_dir.to_string_lossy().as_ref()],
            )?;
            let mut diagnostics = Vec::new();
            let result = runtime_sentinels::with_restored(py, || {
                Module::extract_submodules(
                    &Config::default(),
                    &module,
                    &Path::from_py("pkgutil_guard_fixture"),
                    &mut diagnostics,
                )
            });
            let poison_restored = pkgutil
                .getattr(pyo3::intern!(py, "iter_modules"))?
                .is(&poison);
            Ok((result, poison_restored))
        })
    })
    .expect("submodule discovery fixture should run");

    let discovered = discovered.expect("submodule discovery should succeed");
    assert!(
        discovered.contains(&Ident::from_py("child")),
        "a poisoned pkgutil.iter_modules silently dropped the real child module",
    );
    assert!(
        poison_restored,
        "the canonical-global guard did not restore the target's pkgutil mutation",
    );
}

#[test]
fn deduplicated_class_rejects_a_missing_inherited_member_plan() {
    let ir = serde_json::from_value(serde_json::json!({
        "name": "missing_plan",
        "is_package": false,
        "classes": [{"name": "missing_plan.A"}]
    }))
    .expect("missing-plan IR fixture should deserialize");
    let cfg = Config::default();
    let module = Module::from_ir(&cfg, &ir).expect("missing-plan module should lower");
    let mut diagnostics = Vec::new();
    let mut stats = GenerationStats::default();
    let plans = HashMap::default();
    let mut state = GenerationState::new(&mut diagnostics, &mut stats, &plans);
    let error = module
        .generate(
            &cfg,
            slice::from_ref(&module),
            &[],
            &HashMap::default(),
            &HashSet::default(),
            false,
            &ImportMode::Static(HashSet::default()),
            &mut state,
        )
        .expect_err("a required missing plan must not silently erase inherited members");
    assert!(
        error.to_string().contains(
            "inherited-member planning invariant violated: no plan for deduplicated class 'missing_plan.A'"
        ),
        "{error}"
    );
}

/// Reproduces the common `from .sub import Foo` + `__all__ = ["Foo"]` idiom: `Foo`
/// is only reachable through `self.imports` (classified as an `Import` by
/// `AttributeVariant::determine`, not as a class/enum/function/etc. directly owned
/// by this module). The prelude must still re-export it instead of silently
/// dropping it. This unit-level fixture exercises
/// `Module::generate`/`prelude_rust_ident` directly; public external IR covers the
/// same contract in the cross-root compile regression.
#[test]
fn prelude_reexports_all_listed_import_of_a_submodule_class() {
    let ir = serde_json::from_value(serde_json::json!({
        "name": "prelude_import_fixture",
        "is_package": true,
        "prelude": ["Foo"],
        "imports": [{
            "origin": "prelude_import_fixture.sub.Foo",
            "target": "prelude_import_fixture.Foo"
        }],
        "submodules": [{
            "name": "prelude_import_fixture.sub",
            "is_package": false,
            "classes": [{"name": "prelude_import_fixture.sub.Foo"}]
        }]
    }))
    .expect("prelude import IR fixture should deserialize");
    let module =
        Module::from_ir(&Config::default(), &ir).expect("prelude import module should lower");
    let top_level_modules = [module.clone()];

    let mut diagnostics = Vec::new();
    let mut stats = GenerationStats::default();
    let inherited_members = iter::once((
        Path::from_py("prelude_import_fixture.sub.Foo"),
        super::super::class::InheritedMemberPlan::default(),
    ))
    .collect();
    let mut state = GenerationState::new(&mut diagnostics, &mut stats, &inherited_members);
    let known_modules: HashSet<Path> = HashSet::default();
    let all_classes: HashMap<Path, &Class> = HashMap::default();
    let tokens = module
        .generate(
            &Config::default(),
            &top_level_modules,
            &[],
            &all_classes,
            &HashSet::default(),
            false,
            &ImportMode::Static(known_modules),
            &mut state,
        )
        .expect("prelude import module should generate");
    let syntax = syn::parse2(tokens).expect("generated module tokens should parse");
    let generated = prettyplease::unparse(&syntax);

    assert!(
        generated.contains("pub use self::sub::Foo;"),
        "expected the module-level re-export of the submodule class:\n{generated}"
    );
    // Bound the slice to just past the `pub mod prelude { ... }` block itself (it
    // is only ever a couple of short lines) so a match can't accidentally come
    // from the unrelated `pub mod sub { ... }` content emitted right after it.
    // Match on the literal opening brace (`"pub mod prelude {"`, not just
    // `"pub mod prelude"`) since the fixture's own top-level module name
    // ("prelude_import_fixture") starts with "prelude" and would otherwise match
    // its own `pub mod prelude_import_fixture {` declaration first.
    let prelude_start = generated
        .find("pub mod prelude {")
        .unwrap_or_else(|| panic!("expected a generated prelude module:\n{generated}"));
    let prelude_end = (prelude_start + 200).min(generated.len());
    let prelude_section = &generated[prelude_start..prelude_end];
    assert!(
        prelude_section.contains("Foo"),
        "prelude must re-export the `__all__`-listed class imported from a submodule, \
             instead of silently dropping it:\n{generated}"
    );
}
