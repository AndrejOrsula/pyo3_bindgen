use pyo3_bindgen_engine::capture::{CaptureOptions, CaptureOutput};
use pyo3_bindgen_engine::selection::SelectionOptions;
use pyo3_bindgen_engine::{Codegen, Config};
use std::process::Command;
use std::{env, fs, process};

#[path = "../test_support/bounded_consumer.rs"]
mod bounded_consumer;
#[path = "../test_support/generated_text.rs"]
mod generated_text;

const SOURCE: &str = "from collections import namedtuple\n_Base = namedtuple('TokenInfo', 'type string')\nclass TokenInfo(_Base):\n    def kind(self) -> str:\n        return self.type\n";
const HIDDEN_DIRECT_BASE_SOURCE: &str = "class VisibleAncestor:\n    def value(self) -> int:\n        return 1\n_Hidden = type('Clash', (VisibleAncestor,), {})\n_Hidden.__module__ = __name__\n_Hidden.__qualname__ = 'Clash'\nclass Clash(_Hidden):\n    pass\nclass Derived(_Hidden):\n    pass\n";
const HIDDEN_DIRECT_BASE_REVERSED: &str = "class VisibleAncestor:\n    def value(self) -> int:\n        return 1\n_Hidden = type('Clash', (VisibleAncestor,), {})\n_Hidden.__module__ = __name__\n_Hidden.__qualname__ = 'Clash'\nclass Derived(_Hidden):\n    pass\nclass Clash(_Hidden):\n    pass\n";
const MULTIROOT_HIDDEN_SOURCE: &str = "class VisibleAncestor:\n    def value(self) -> int:\n        return 1\n_Hidden = type('Clash', (VisibleAncestor,), {})\n_Hidden.__module__ = 'ambiguous_mro_public'\n_Hidden.__qualname__ = 'Clash'\n";
const MULTIROOT_PUBLIC_SOURCE: &str = "class Clash:\n    pass\n";
const MULTIROOT_DERIVED_SOURCE: &str =
    "from ambiguous_mro_hidden import _Hidden\nclass Derived(_Hidden):\n    pass\n";
const OWNER_SOURCE: &str = "class VisibleAncestor:\n    def inherited(self) -> str:\n        return 'ancestor'\n    def shadowed(self) -> str:\n        return 'ancestor'\ndef _hidden_shadowed(self) -> str:\n    return 'hidden'\n_Hidden = type('Clash', (VisibleAncestor,), {'shadowed': _hidden_shadowed})\n_Hidden.__module__ = __name__\n_Hidden.__qualname__ = 'Clash'\nclass Clash(_Hidden):\n    pass\n";
const EXTERNAL_ACCESSOR_SOURCE: &str = "class Widget:\n    pass\ndef get_external(self) -> 'Widget':\n    return self._value\ndef set_value(self, value: 'Widget'):\n    self._value = value\n";
const CLASS_FIELD_ACCESSOR_SOURCE: &str = "from ext import get_external, set_value\nclass Widget:\n    pass\nclass Holder:\n    value: 'Widget'\n    @property\n    def value(self):\n        return getattr(self, '_value', None)\nHolder.value = Holder.value.setter(set_value)\nHolder.external = property(get_external)\n";
const INVALID_CLASS_ANNOTATION_SOURCE: &str =
    "class InvalidAnnotations:\n    __annotations__ = {1: int, 2: str}\n";

fn config() -> Config {
    Config {
        generate_dependencies: false,
        traverse_submodules: false,
        generate_provenance: false,
        ..Config::default()
    }
}

#[derive(Debug, Clone, Copy)]
enum RootOrder {
    PublicThenDerived,
    DerivedThenPublic,
}

fn multiroot_codegen(root_order: RootOrder, capture: Option<CaptureOptions>) -> Codegen {
    let mut codegen = Codegen::new(config());
    if let Some(options) = capture {
        codegen = codegen
            .with_capture(options)
            .expect("capture should activate before source registration");
    }
    codegen = codegen
        .module_from_str(MULTIROOT_HIDDEN_SOURCE, "ambiguous_mro_hidden")
        .expect("hidden helper module should load");
    if matches!(root_order, RootOrder::DerivedThenPublic) {
        codegen
            .module_from_str(MULTIROOT_DERIVED_SOURCE, "ambiguous_mro_derived")
            .expect("derived root should load")
            .module_from_str(MULTIROOT_PUBLIC_SOURCE, "ambiguous_mro_public")
            .expect("public root should load")
    } else {
        codegen
            .module_from_str(MULTIROOT_PUBLIC_SOURCE, "ambiguous_mro_public")
            .expect("public root should load")
            .module_from_str(MULTIROOT_DERIVED_SOURCE, "ambiguous_mro_derived")
            .expect("derived root should load")
    }
}

fn capture_namedtuple_source() -> CaptureOutput {
    Codegen::new(config())
        .with_capture(CaptureOptions::default().with_allow_partial(true))
        .expect("capture should activate before source registration")
        .module_from_str(SOURCE, "ambiguous_live_mro")
        .expect("namedtuple hierarchy should load")
        .capture()
        .expect("ambiguous hierarchy should produce partial capture")
}

#[test]
fn namedtuple_base_with_colliding_path_compiles_as_a_safe_redeclaration() {
    let generated = Codegen::new(config())
        .module_from_str(SOURCE, "ambiguous_live_mro")
        .expect("namedtuple hierarchy should load")
        .generate_artifact_with_report()
        .expect("namedtuple hierarchy should generate")
        .artifact
        .contents()
        .to_owned();

    let mut consumer = bounded_consumer::OwnedTempDir::allocate("ambiguous_live_mro")
        .expect("consumer tempdir should be allocated");
    fs::create_dir(consumer.path().join("src")).unwrap();
    fs::write(consumer.path().join("src/lib.rs"), generated).unwrap();
    let pyo3_version = env!("PYO3_BINDGEN_PYO3_VERSION");
    fs::write(
        consumer.path().join("Cargo.toml"),
        format!(
            "[package]\nname = \"pyo3_bindgen_ambiguous_live_mro_consumer\"\nversion = \"0.0.0\"\nedition = \"2024\"\npublish = false\n\n[workspace]\n\n[dependencies]\npyo3 = {{ version = \"={pyo3_version}\", features = [\"auto-initialize\"] }}\n"
        ),
    )
    .unwrap();

    let mut command = Command::new(env::var("CARGO").unwrap_or_else(|_| "cargo".into()));
    command
        .args(["check", "--offline", "--quiet"])
        .current_dir(consumer.path())
        .env("CARGO_TARGET_DIR", consumer.path().join("target"))
        .env("CARGO_BUILD_JOBS", "2")
        .env("CARGO_PROFILE_DEV_DEBUG", "0")
        .env("CARGO_INCREMENTAL", "0");
    let result = consumer
        .run(&mut command, bounded_consumer::cargo_command_timeout())
        .expect("consumer Cargo process should run");
    assert!(
        result.status.success(),
        "generated namedtuple consumer failed:\n{}\n{}",
        result.stdout,
        result.stderr,
    );
}

#[test]
fn mixed_accessor_capture_preserves_each_annotation_module_on_replay() {
    let captured = Codegen::new(config())
        .with_capture(CaptureOptions::default().with_allow_partial(true))
        .expect("capture should activate before source registration")
        .module_from_str(EXTERNAL_ACCESSOR_SOURCE, "ext")
        .expect("external accessor module should load")
        .module_from_str(CLASS_FIELD_ACCESSOR_SOURCE, "pkg")
        .expect("class field module should load")
        .capture()
        .expect("mixed-accessor modules should capture");
    let property = captured
        .schema()
        .modules
        .iter()
        .flat_map(|module| &module.classes)
        .find(|class| class.name == "pkg.Holder")
        .and_then(|class| {
            class
                .properties
                .iter()
                .find(|property| property.name == "pkg.Holder.value")
        })
        .expect("Holder.value should be captured");
    assert_eq!(
        property.py_type, "pkg.Widget",
        "getter annotation should resolve in the class module"
    );
    assert_eq!(
        property.setter_type.as_deref(),
        Some("ext.Widget"),
        "setter annotation should retain its defining module"
    );
    let external_getter = captured
        .schema()
        .modules
        .iter()
        .flat_map(|module| &module.classes)
        .find(|class| class.name == "pkg.Holder")
        .and_then(|class| {
            class
                .properties
                .iter()
                .find(|property| property.name == "pkg.Holder.external")
        })
        .expect("external getter should be captured");
    assert_eq!(
        external_getter.py_type, "ext.Widget",
        "external getter annotation should retain its defining module"
    );

    let replay = Codegen::new(config())
        .modules_from_ir(captured.schema().clone())
        .expect("mixed-accessor capture schema should replay")
        .generate_artifact_with_report()
        .expect("replayed mixed-accessor schema should generate");
    let generated = replay.artifact.contents();
    assert!(
        generated.contains("pub struct Holder"),
        "Holder binding should be emitted"
    );
    assert!(
        generated.contains("::pyo3::PyResult<Widget>"),
        "class-module getter annotation should use the local Widget"
    );
    assert!(
        generated.contains("p_value: &super::ext::Widget"),
        "setter parameter should use the external Widget"
    );
    assert!(
        generated_text::declares_fn(generated, "external"),
        "external property getter should be emitted"
    );
    assert!(
        generated.contains("::pyo3::PyResult<super::ext::Widget>"),
        "external getter return should use the defining module's Widget"
    );
}

#[test]
fn capture_preserves_each_unreadable_class_annotation_entry_occurrence() {
    let captured = Codegen::new(config())
        .with_capture(CaptureOptions::default().with_allow_partial(true))
        .expect("capture should activate before source registration")
        .module_from_str(
            INVALID_CLASS_ANNOTATION_SOURCE,
            "ambiguous_annotation_failures",
        )
        .expect("invalid annotation fixture should load")
        .capture()
        .expect("unreadable annotation entries should produce partial capture");
    let failures = captured
        .manifest()
        .assessment()
        .discovery()
        .observations()
        .iter()
        .filter(|observation| {
            observation.code() == "capture_class_annotation_entry_unreadable"
                && observation.path() == Some("ambiguous_annotation_failures.InvalidAnnotations")
        })
        .collect::<Vec<_>>();
    assert_eq!(
        failures.len(),
        1,
        "the invalid annotation mapping should produce one grouped diagnostic"
    );
    assert_eq!(
        failures[0].occurrences(),
        2,
        "both unreadable annotation entries should be counted"
    );
}

#[test]
fn stdlib_namedtuple_collisions_capture_as_incomplete_and_replay_safely() {
    let captured = capture_namedtuple_source();
    let class = &captured.schema().modules[0].classes[0];
    assert_eq!(
        class.name, "ambiguous_live_mro.TokenInfo",
        "capture should retain the public namedtuple class identity"
    );
    assert!(
        class.base_classes.is_empty(),
        "ambiguous hidden base must not become a self edge"
    );
    assert!(
        !captured.manifest().assessment().complete(),
        "ambiguous MRO identity must retain the existing incomplete-capture diagnostic"
    );
    let hierarchy_failures = captured
        .manifest()
        .assessment()
        .discovery()
        .observations()
        .iter()
        .filter(|observation| {
            observation.code() == "capture_class_hierarchy_unavailable"
                && observation.path() == Some("ambiguous_live_mro.TokenInfo")
        })
        .collect::<Vec<_>>();
    assert_eq!(
        hierarchy_failures.len(),
        1,
        "ambiguous MRO should produce one hierarchy diagnostic"
    );
    assert_eq!(
        hierarchy_failures[0].occurrences(),
        1,
        "the namedtuple hierarchy failure should be counted once"
    );

    let replay = Codegen::new(config())
        .modules_from_ir(captured.schema().clone())
        .expect("partial capture schema should replay")
        .generate_artifact_with_report()
        .expect("replayed hierarchy should generate");
    assert!(
        replay
            .artifact
            .contents()
            .contains("pub trait TokenInfoMethods"),
        "safe replay should still emit the public class methods trait"
    );
    assert!(
        !replay
            .artifact
            .contents()
            .contains("TokenInfoMethods: TokenInfoMethods"),
        "replay must not restore the ambiguous self edge"
    );
}

#[test]
fn hidden_direct_base_collision_never_becomes_a_public_ancestor_edge() {
    for (module_name, source) in [
        ("ambiguous_direct_base", HIDDEN_DIRECT_BASE_SOURCE),
        (
            "ambiguous_direct_base_reversed",
            HIDDEN_DIRECT_BASE_REVERSED,
        ),
    ] {
        let generated = Codegen::new(config())
            .module_from_str(source, module_name)
            .expect("colliding hierarchy should load")
            .generate_artifact_with_report()
            .expect("colliding hierarchy should generate")
            .artifact
            .contents()
            .to_owned();
        assert!(
            !generated.contains("DerivedMethods: ClashMethods"),
            "hidden same-path base must not create a trait edge: {module_name}"
        );
        assert!(
            !generated.contains("From<Derived> for Clash"),
            "hidden same-path base must not create an upcast: {module_name}"
        );

        let captured = Codegen::new(config())
            .with_capture(CaptureOptions::default().with_allow_partial(true))
            .expect("capture should activate before source registration")
            .module_from_str(source, module_name)
            .expect("colliding hierarchy should load")
            .capture()
            .expect("incomplete hierarchy should produce partial capture");
        assert!(
            !captured.manifest().assessment().complete(),
            "ambiguous graph path should retain incomplete-capture diagnostics"
        );
        let classes = &captured.schema().modules[0].classes;
        let clash = classes
            .iter()
            .find(|class| class.name == format!("{module_name}.Clash"))
            .expect("public class should be captured");
        let derived = classes
            .iter()
            .find(|class| class.name == format!("{module_name}.Derived"))
            .expect("derived class should be captured");
        assert!(
            clash.base_classes.is_empty(),
            "ambiguous public class must not retain a base edge: {module_name}"
        );
        assert!(
            derived.base_classes.is_empty(),
            "hidden direct base must not resolve to public Clash: {module_name}"
        );

        let replay = Codegen::new(config())
            .modules_from_ir(captured.schema().clone())
            .expect("partial capture schema should replay")
            .generate_artifact_with_report()
            .expect("partial capture should generate safely");
        assert!(
            !replay
                .artifact
                .contents()
                .contains("DerivedMethods: ClashMethods"),
            "replay must not invent a public ancestor edge: {module_name}"
        );
        assert!(
            !replay
                .artifact
                .contents()
                .contains("From<Derived> for Clash"),
            "replay must not invent a public upcast: {module_name}"
        );
    }
}

#[test]
fn ambiguity_propagates_across_roots_in_either_acquisition_order() {
    for root_order in [RootOrder::PublicThenDerived, RootOrder::DerivedThenPublic] {
        let generated = multiroot_codegen(root_order, None)
            .generate_artifact_with_report()
            .expect("multi-root graph should generate")
            .artifact
            .contents()
            .to_owned();
        assert!(
            !generated.contains("DerivedMethods: ClashMethods"),
            "separate-root collision must not create a trait edge; order={root_order:?}"
        );
        assert!(
            !generated.contains("From<Derived> for Clash"),
            "separate-root collision must not create an upcast; order={root_order:?}"
        );

        let captured = multiroot_codegen(
            root_order,
            Some(CaptureOptions::default().with_allow_partial(true)),
        )
        .capture()
        .expect("multi-root graph should produce partial capture");
        assert!(
            !captured.manifest().assessment().complete(),
            "global path collision must mark capture incomplete; order={root_order:?}"
        );
        let classes = captured
            .schema()
            .modules
            .iter()
            .flat_map(|module| module.classes.iter())
            .collect::<Vec<_>>();
        let derived = classes
            .iter()
            .find(|class| class.name == "ambiguous_mro_derived.Derived")
            .expect("derived root class should be captured");
        assert!(
            derived.base_classes.is_empty(),
            "capture must omit the hidden base alias; order={root_order:?}"
        );
        let replay = Codegen::new(config())
            .modules_from_ir(captured.schema().clone())
            .expect("captured graph should replay")
            .generate_artifact_with_report()
            .expect("captured graph should generate safely");
        assert!(
            !replay
                .artifact
                .contents()
                .contains("DerivedMethods: ClashMethods"),
            "replay must not restore the hidden edge; order={root_order:?}"
        );
        assert!(
            !replay
                .artifact
                .contents()
                .contains("From<Derived> for Clash"),
            "replay must not restore the hidden upcast; order={root_order:?}"
        );
    }
}

#[test]
fn shadowed_child_discards_unrecovered_class_identity_evidence() {
    pyo3::Python::initialize();
    let scratch = bounded_consumer::OwnedTempDir::allocate("ambiguous_mro_recovery")
        .expect("recovery fixture directory should be allocated");
    let module_name = format!("ambiguous_mro_recovery_{}", process::id());
    let package = scratch.path().join(&module_name);
    fs::create_dir(&package).expect("package directory should be created");
    fs::write(
        package.join("__init__.py"),
        "from .shadowed import Widget as shadowed\nclass Base:\n    def value(self) -> int:\n        return 1\nclass Derived(Base):\n    pass\n",
    )
    .expect("package source should be written");
    fs::write(
        package.join("shadowed.py"),
        format!(
            "class Widget:\n    pass\n_Shadow = type('Base', (), {{}})\n_Shadow.__module__ = {module_name:?}\n_Shadow.__qualname__ = 'Base'\nclass Other(_Shadow):\n    pass\n"
        ),
    )
    .expect("shadowed module source should be written");

    let generated = pyo3::Python::attach(|py| {
        use pyo3::types::PyAnyMethods;

        Codegen::prime_live_runtime(py).expect("live runtime should prime before import");
        let sys = py.import("sys").expect("sys should import");
        let sys_path = sys.getattr("path").expect("sys.path should be available");
        let search_path = scratch.path().to_string_lossy().into_owned();
        sys_path
            .call_method1("insert", (0, search_path.as_str()))
            .expect("fixture root should be importable");
        let result = {
            let module = py
                .import(&module_name)
                .expect("recovery package should import");
            let emitted = Codegen::new(Config {
                traverse_submodules: true,
                ..config()
            })
            .module(&module)
            .expect("package module should load")
            .generate_artifact_with_report()
            .expect("recovery graph should generate");
            let recovery_observed = emitted
                .report
                .diagnostics
                .iter()
                .any(|diagnostic| diagnostic.code == "submodule_shadowed_by_import");
            Ok::<_, pyo3::PyErr>((emitted.artifact.contents().to_owned(), recovery_observed))
        };
        let modules = sys.getattr("modules").expect("sys.modules should exist");
        let child_name = format!("{module_name}.shadowed");
        let _ = modules.del_item(child_name.as_str());
        let _ = modules.del_item(module_name.as_str());
        let index = sys_path
            .call_method1("index", (search_path.as_str(),))
            .and_then(|index| index.extract::<usize>())
            .expect("fixture root should remain on sys.path");
        sys_path
            .del_item(index)
            .expect("fixture root should be removed from sys.path");
        result.expect("recovery codegen should complete")
    });
    let (generated, recovery_observed) = generated;
    assert!(
        recovery_observed,
        "fixture must exercise shadowed-child recovery"
    );

    assert!(
        generated.contains("pub trait DerivedMethods: BaseMethods"),
        "unrecovered child classes must not poison the retained Base hierarchy:\n{generated}"
    );
}

#[test]
fn colliding_mro_field_owner_keeps_its_actual_annotation_module() {
    pyo3::Python::initialize();
    let package_name = format!("ambiguous_mro_field_scope_{}", process::id());
    let child_name = format!("{package_name}.child");
    let package_source = format!(
        "class VisibleAncestor:\n    pass\nclass Widget:\n    pass\n_Hidden = type('Clash', (VisibleAncestor,), {{'__slots__': ('value',), '__annotations__': {{'value': 'Widget'}}}})\n_Hidden.__module__ = {package_name:?}\n_Hidden.__qualname__ = 'child.Clash'\n"
    );
    let child_source = format!(
        "from {package_name} import _Hidden\nclass Widget:\n    pass\nclass Clash(_Hidden):\n    pass\nclass Derived(_Hidden):\n    pass\n"
    );
    let captured = Codegen::new(Config::default())
        .with_capture(CaptureOptions::default().with_allow_partial(true))
        .expect("capture should be enabled")
        .module_from_str(&package_source, &package_name)
        .expect("package module should load")
        .module_from_str(&child_source, &child_name)
        .expect("child module should load")
        .capture()
        .expect("colliding MRO should produce partial capture");

    let classes = captured
        .schema()
        .modules
        .iter()
        .flat_map(|module| &module.classes)
        .collect::<Vec<_>>();
    let derived = classes
        .iter()
        .find(|class| class.name == format!("{package_name}.child.Derived"))
        .unwrap_or_else(|| panic!("derived class should be captured; classes: {classes:?}"));
    let value = derived
        .properties
        .iter()
        .find(|property| {
            property
                .name
                .rsplit_once('.')
                .is_some_and(|(_, name)| name == "value")
        })
        .expect("inherited slot field should be captured");
    let expected = format!("{package_name}.Widget");
    assert_eq!(value.py_type, expected);
    assert_eq!(value.setter_type.as_deref(), Some(expected.as_str()));
}

#[test]
fn actual_stdlib_namedtuple_classes_have_no_self_edges() {
    for (module, classes) in [
        ("tokenize", &["TokenInfo"][..]),
        (
            "urllib",
            &["DefragResult", "ParseResult", "SplitResult"][..],
        ),
    ] {
        let generated = Codegen::new(Config {
            traverse_submodules: module == "urllib",
            ..config()
        })
        .module_name(module)
        .expect("stdlib module should import")
        .generate_artifact_with_report()
        .expect("stdlib module should generate")
        .artifact
        .contents()
        .to_owned();
        for class in classes {
            assert!(
                generated.contains(&format!("pub trait {class}Methods")),
                "expected namedtuple class {class} in {module} output"
            );
            assert!(
                !generated.contains(&format!("{class}Methods: {class}Methods")),
                "{module}.{class} must not inherit its own trait"
            );
            assert!(
                !generated.contains(&format!("From<{class}> for {class}")),
                "{module}.{class} must not emit a reflexive From impl"
            );
        }
    }
}

#[test]
fn ambiguous_nearest_member_owner_does_not_fall_through_to_emitted_ancestor() {
    let generated = Codegen::new(Config {
        generate_inherent_forwarders: false,
        ..config()
    })
    .module_from_str(OWNER_SOURCE, "ambiguous_owner_barrier")
    .expect("colliding hierarchy should load")
    .generate_artifact_with_report()
    .expect("colliding hierarchy should generate")
    .artifact
    .contents()
    .to_owned();

    assert!(generated.contains("pub trait ClashMethods: VisibleAncestorMethods"));
    assert_eq!(
        generated.matches("fn shadowed").count(),
        2,
        "ambiguous hidden owner must keep the shadow on Clash while retaining the ancestor member"
    );
    assert_eq!(
        generated.matches("fn inherited").count(),
        1,
        "unambiguous ancestor member should remain inherited through its emitted trait"
    );
}

#[test]
fn selection_rejects_incomplete_ambiguous_hierarchy_dependencies() {
    let error = Codegen::new(config())
        .with_selection(SelectionOptions::new(["ambiguous_owner_barrier"]))
        .expect("selection should activate")
        .module_from_str(OWNER_SOURCE, "ambiguous_owner_barrier")
        .expect("colliding hierarchy should load")
        .generate_artifact_with_report()
        .expect_err("selection must reject unavailable ambiguous owner dependencies");
    let message = error.to_string();
    assert!(message.contains("UnacquiredDependency"), "{message}");
    assert!(
        message.contains("ambiguous_owner_barrier.Clash.__init__")
            && message.contains("ambiguous_owner_barrier.Clash"),
        "selection diagnostic must identify the unacquired member and owner: {message}"
    );
}
