use pyo3_bindgen_engine::capture::CaptureOptions;
use pyo3_bindgen_engine::selection::{SelectionOptions, SelectionOutputOptions};
use pyo3_bindgen_engine::{
    Codegen, Config, GenerationBudget, GenerationOptions, PyBindgenError, ResourceKind,
    ResourcePhase, SchemaIr,
};
use serde_json::json;

fn nested_ir() -> SchemaIr {
    serde_json::from_value(json!({
        "modules": [{
            "name": "nested_ir",
            "is_package": false,
            "classes": [
                { "name": "nested_ir.Base" },
                {
                    "name": "nested_ir.Base.Child",
                    "methods": [{
                        "name": "nested_ir.Base.Child.read",
                        "kind": { "Method": { "method_type": "Instance" } },
                        "params": [
                            { "name": "self", "kind": "PositionalOrKeyword" }
                        ],
                        "return_type": "int"
                    }]
                },
                { "name": "nested_ir.Inherits", "base_classes": ["nested_ir.Base"] }
            ]
        }]
    }))
    .expect("valid nested SchemaIr fixture")
}

#[test]
fn direct_ir_selection_aliases_inherited_nested_class_to_defining_wrapper() {
    let config = Config::builder()
        .traverse_submodules(false)
        .generate_provenance(false)
        .build();
    let selected = Codegen::new(config)
        .with_generation_options(GenerationOptions::new().with_nested_classes(true))
        .with_selection(SelectionOptions::new(["nested_ir.Inherits.Child.read"]))
        .expect("select inherited nested method")
        .modules_from_ir(nested_ir())
        .expect("validate canonical direct nested IR")
        .generate_artifact_with_selection_output(SelectionOutputOptions::default())
        .expect("emit selected inherited nested method and semantic manifest");

    let selected = selected.selected();
    let rust = selected.generated().artifact.contents();
    assert!(
        rust.contains("pub mod __nested_classes"),
        "nested namespace missing:\n{rust}"
    );
    assert!(
        rust.contains("pub struct ChildClass"),
        "nested wrapper missing:\n{rust}"
    );
    assert!(
        rust.contains("fn read"),
        "selected inherited method missing:\n{rust}"
    );
    assert!(
        selected
            .manifest()
            .roots()
            .contains(&"nested_ir.Inherits.Child.read".to_owned()),
        "selection manifest should preserve the requested inherited method root"
    );
    let manifest: serde_json::Value = serde_json::from_slice(selected.manifest_artifact().bytes())
        .expect("parse public semantic manifest");
    let nested_wrapper = manifest["wrappers"]
        .as_array()
        .expect("semantic manifest wrapper surfaces")
        .iter()
        .find(|wrapper| wrapper["python_path"] == "nested_ir.Base.Child")
        .expect("nested wrapper surface");
    assert_eq!(
        nested_wrapper["rust_path"], "nested_ir::__nested_classes::Base::Child::ChildClass",
        "inherited nested methods should resolve to the defining class wrapper"
    );
}

#[test]
fn inherited_nested_alias_uses_c3_owner_order() {
    let schema: SchemaIr = serde_json::from_value(json!({
        "modules": [{
            "name": "nested_c3",
            "is_package": false,
            "classes": [
                { "name": "nested_c3.X" },
                {
                    "name": "nested_c3.X.Nested",
                    "methods": [{
                        "name": "nested_c3.X.Nested.read",
                        "kind": { "Method": { "method_type": "Instance" } },
                        "params": [{ "name": "self", "kind": "PositionalOrKeyword" }],
                        "return_type": "int"
                    }]
                },
                { "name": "nested_c3.B", "base_classes": ["nested_c3.X"] },
                { "name": "nested_c3.C", "base_classes": ["nested_c3.X"] },
                {
                    "name": "nested_c3.C.Nested",
                    "methods": [{
                        "name": "nested_c3.C.Nested.read",
                        "kind": { "Method": { "method_type": "Instance" } },
                        "params": [{ "name": "self", "kind": "PositionalOrKeyword" }],
                        "return_type": "str"
                    }]
                },
                {
                    "name": "nested_c3.D",
                    "base_classes": ["nested_c3.B", "nested_c3.C"]
                }
            ]
        }]
    }))
    .expect("valid C3 nested-class fixture");
    let config = Config::builder()
        .traverse_submodules(false)
        .generate_provenance(false)
        .build();
    let selected = Codegen::new(config)
        .with_generation_options(GenerationOptions::new().with_nested_classes(true))
        .with_selection(SelectionOptions::new(["nested_c3.D.Nested.read"]))
        .expect("select inherited nested method")
        .modules_from_ir(schema)
        .expect("validate C3 nested-class fixture")
        .generate_artifact_with_selection_output(SelectionOutputOptions::default())
        .expect("emit selected C3 nested method");
    let manifest: serde_json::Value =
        serde_json::from_slice(selected.selected().manifest_artifact().bytes())
            .expect("parse public semantic manifest");
    let wrappers = manifest["wrappers"]
        .as_array()
        .expect("semantic manifest wrapper surfaces");
    assert!(
        wrappers
            .iter()
            .any(|wrapper| wrapper["python_path"] == "nested_c3.C.Nested"),
        "C3 winner must supply inherited nested wrapper: {wrappers:?}"
    );
    assert!(
        !wrappers
            .iter()
            .any(|wrapper| wrapper["python_path"] == "nested_c3.X.Nested"),
        "shadowed nested wrapper must not supply D.Nested: {wrappers:?}"
    );
}

#[test]
fn live_selection_accepts_nested_class_declaration_property() {
    let config = Config::builder()
        .traverse_submodules(false)
        .generate_provenance(false)
        .build();
    let source = "class Item:\n    pass\nclass Flat:\n    item: 'Item | None' = None\nclass Outer:\n    class Item:\n        pass\n    class Inner:\n        item: 'Outer.Item | None' = None\n        value: int = 0\n";
    let generated = Codegen::new(config)
        .with_generation_options(GenerationOptions::new().with_nested_classes(true))
        .with_selection(SelectionOptions::new([
            "nested_property.Flat.item",
            "nested_property.Outer.Inner.item",
            "nested_property.Outer.Inner.value",
        ]))
        .expect("select nested and top-level properties")
        .module_from_str(source, "nested_property")
        .expect("acquire nested property fixture")
        .generate()
        .expect("selected nested typed property must be acquirable")
        .to_string();

    assert!(
        generated.contains("fn item"),
        "selected property getter missing:\n{generated}"
    );
    assert!(
        generated.contains("fn set_item"),
        "selected property setter missing:\n{generated}"
    );
    assert!(
        generated.contains("ItemClass"),
        "nested property wrapper type missing:\n{generated}"
    );
}

#[test]
fn live_nested_class_module_metadata_errors_are_not_swallowed() {
    let config = Config::builder()
        .traverse_submodules(false)
        .generate_provenance(false)
        .build();
    let cases = [
        (
            "Inner",
            "__module__",
            "RuntimeError",
            "nested module metadata denied",
            "class Outer:\n    class Inner(metaclass=RejectMeta):\n        pass\n",
            "nested metadata",
            false,
        ),
        (
            "Inner",
            "__module__",
            "AttributeError",
            "nested module attribute denied",
            "class Outer:\n    class Inner(metaclass=RejectMeta):\n        pass\n",
            "nested metadata",
            false,
        ),
        (
            "Inner",
            "__qualname__",
            "RuntimeError",
            "nested qualname metadata denied",
            "class Outer:\n    class Inner(metaclass=RejectMeta):\n        pass\n",
            "nested metadata",
            false,
        ),
        (
            "Top",
            "__qualname__",
            "RuntimeError",
            "top-level qualname metadata denied",
            "class Top(metaclass=RejectMeta):\n    pass\n",
            "top-level metadata",
            false,
        ),
        (
            "Outer",
            "__module__",
            "RuntimeError",
            "owner module metadata denied",
            "class Root:\n    class Outer(metaclass=RejectMeta):\n        class Inner:\n            pass\n",
            "owner metadata",
            false,
        ),
        (
            "Outer",
            "__dict__",
            "RuntimeError",
            "owner dictionary metadata denied",
            "class Base:\n    class Inner:\n        pass\nclass Root:\n    class Outer(Base, metaclass=RejectMeta):\n        pass\n",
            "owner dictionary",
            true,
        ),
    ];
    let mut failures = Vec::new();
    for (
        case_index,
        (target_class, attribute, exception, message, declarations, class_name, inherited),
    ) in cases.into_iter().enumerate()
    {
        let source = format!(
            "class RejectMeta(type):\n    def __getattribute__(cls, name):\n        if type.__getattribute__(cls, '__name__') == {target_class:?} and name == {attribute:?}:\n            raise {exception}({message:?})\n        return super().__getattribute__(name)\n\n{declarations}"
        );
        let module_name = format!("nested_metadata_error_{case_index}");
        let result = Codegen::new(config.clone())
            .with_generation_options(GenerationOptions::new().with_nested_classes(true))
            .module_from_str(&source, &module_name)
            .map_or_else(Err, Codegen::generate_with_report);

        match result {
            Err(error) if error.to_string().contains(message) => {}
            Err(error) => failures.push(format!(
                "{class_name}: {attribute} {exception}: wrong error preserved: {error}"
            )),
            Ok(generated) => failures.push(format!(
                "{class_name}: {attribute} {exception}: swallowed as success; inherited={inherited}; diagnostics={:?}",
                generated.report.diagnostics,
            )),
        }
    }
    assert!(
        failures.is_empty(),
        "nested metadata errors were swallowed: {failures:#?}"
    );
}

#[test]
fn nested_owner_namespaces_are_bounded_before_ir_lowering_and_live_normalization() {
    let config = Config::builder()
        .traverse_submodules(false)
        .generate_provenance(false)
        .build();
    let reject_depth = |limit| GenerationBudget {
        max_recursion_depth: limit,
        ..GenerationBudget::default()
    };

    // `nested_ir` has one real module segment, one companion namespace, the
    // `Base` owner namespace, and the terminal `Child` class declaration: depth four.
    let rejected = Codegen::new(config.clone())
        .with_budget(reject_depth(3))
        .with_generation_options(GenerationOptions::new().with_nested_classes(true))
        .modules_from_ir(nested_ir())
        .expect("register the flat IR records")
        .generate()
        .expect_err("nested owner depth must be charged before IR lowering");
    assert!(
        matches!(
            rejected,
            PyBindgenError::ResourceLimitExceeded(error)
                if error.kind == ResourceKind::RecursionDepth
                    && error.phase == ResourcePhase::Validation
                    && error.observed == 4
                    && error.limit == 3
        ),
        "IR owner-depth rejection should report validation depth 4 over limit 3"
    );

    Codegen::new(config.clone())
        .with_budget(reject_depth(4))
        .with_generation_options(GenerationOptions::new().with_nested_classes(true))
        .modules_from_ir(nested_ir())
        .expect("register the flat IR records")
        .generate()
        .expect("allow the exact nested owner depth boundary");

    let source = "class Outer:\n    class Inner:\n        class Deep:\n            pass\n";
    let rejected = Codegen::new(config)
        .with_budget(reject_depth(4))
        .with_generation_options(GenerationOptions::new().with_nested_classes(true))
        .module_from_str(source, "nested_depth_probe")
        .expect("acquire source before normalized depth accounting")
        .generate()
        .expect_err("live nested module depth must be charged before normalization");
    assert!(
        matches!(
            rejected,
            PyBindgenError::ResourceLimitExceeded(error)
                if error.kind == ResourceKind::RecursionDepth
                    && error.phase == ResourcePhase::Normalization
                    && error.observed == 5
                    && error.limit == 4
        ),
        "live owner-depth rejection should report normalization depth 5 over limit 4"
    );
}

#[test]
fn replacing_nested_policy_before_registration_clears_live_acquisition_facts() {
    let source = "class Outer:\n    class Inner:\n        pass\n";
    let config = Config::builder()
        .traverse_submodules(false)
        .generate_provenance(false)
        .build();
    let default = Codegen::new(config.clone())
        .module_from_str(source, "nested_toggle")
        .expect("register default-policy source")
        .generate()
        .expect("emit default-policy source")
        .to_string();
    let replaced = Codegen::new(config.clone())
        .with_generation_options(GenerationOptions::new().with_nested_classes(true))
        .with_generation_options(GenerationOptions::new().with_nested_classes(false))
        .module_from_str(source, "nested_toggle")
        .expect("register replaced-policy source")
        .generate()
        .expect("emit replaced-policy source")
        .to_string();
    assert_eq!(
        default, replaced,
        "replacing policy before registration should clear stale acquisition facts"
    );
    assert!(
        !replaced.contains("__nested_classes"),
        "disabled nested policy should emit no nested namespace"
    );

    // Nested acquisition retains class and owner graphs. Reject a policy
    // replacement after registration instead of emitting with mixed policy.
    let late_disable = Codegen::new(config.clone())
        .with_generation_options(GenerationOptions::new().with_nested_classes(true))
        .module_from_str(source, "nested_toggle")
        .expect("register nested-policy source")
        .with_generation_options(GenerationOptions::new().with_nested_classes(false))
        .generate();
    let error = late_disable.expect_err("reject late nested policy replacement");
    assert!(
        error
            .to_string()
            .contains("nested classes must be enabled before source registration"),
        "{error}"
    );

    let late_enable = Codegen::new(config.clone())
        .module_from_str(source, "nested_toggle")
        .expect("register default-policy source")
        .with_generation_options(GenerationOptions::new().with_nested_classes(true))
        .generate();
    let error = late_enable.expect_err("reject late nested activation");
    assert!(
        error
            .to_string()
            .contains("nested classes must be enabled before source registration"),
        "{error}"
    );

    let capture = |options| {
        Codegen::new(config.clone())
            .with_generation_options(options)
            .with_capture(CaptureOptions::default().with_allow_partial(true))
            .expect("enable capture before registration")
            .module_from_str(source, "nested_toggle")
            .expect("register capture source")
            .capture()
            .expect("capture nested source under selected policy")
    };
    let default_capture = capture(GenerationOptions::new());
    let replaced_capture = capture(
        GenerationOptions::new()
            .with_nested_classes(true)
            .with_nested_classes(false),
    );
    assert_eq!(
        default_capture.artifact().bytes(),
        replaced_capture.artifact().bytes(),
        "replacing nested policy before capture registration should clear acquisition facts"
    );
    let envelope: serde_json::Value = serde_json::from_slice(replaced_capture.artifact().bytes())
        .expect("captured artifact should contain valid JSON");
    assert!(
        envelope["extensions"]["pyo3_bindgen.nested_classes"].is_null(),
        "capture with nested policy disabled should omit the nested metadata extension"
    );
}

#[test]
fn live_selection_preserves_function_local_class_alias_failures() {
    let source = "def make_local():\n    class Local:\n        def read(self) -> int:\n            return 7\n    return Local\nLocalAlias = make_local()\n";
    for (suffix, expected) in [
        ("LocalAlias", "UnsupportedRoot"),
        ("LocalAlias.read", "UnacquiredRoot"),
    ] {
        let root = format!("nested_local_selection.{suffix}");
        let error = Codegen::new(
            Config::builder()
                .traverse_submodules(false)
                .generate_provenance(false)
                .build(),
        )
        .with_generation_options(GenerationOptions::new().with_nested_classes(true))
        .with_selection(SelectionOptions::new([root.clone()]))
        .expect("accept the function-local alias selection")
        .module_from_str(source, "nested_local_selection")
        .expect("acquire the function-local alias fixture")
        .generate()
        .expect_err("function-local class aliases and descendants must remain unavailable");
        let PyBindgenError::CodegenError(message) = error else {
            panic!("unexpected error for {root}: {error}");
        };
        assert_eq!(
            message,
            format!("selected source: {expected}({root:?})"),
            "function-local ownership failure must remain unchanged at {root}"
        );
    }
}
