use pyo3_bindgen_engine::capture::{CaptureLossReason, CaptureOptions};
use pyo3_bindgen_engine::selection::SelectionOptions;
use pyo3_bindgen_engine::{
    Codegen, Config, ExternalIrMetadata, GenerationOptions, MetadataFamily, MetadataStatus,
};
use quote::ToTokens;
use std::fs;
use std::process::Command;

#[path = "../test_support/bounded_consumer.rs"]
mod bounded_consumer;

const PARITY_SOURCE: &str = r#"
class Parent:
    def inherited_a(self) -> int:
        return 1

    def inherited_b(self) -> int:
        return 2

    def inherited_c(self) -> int:
        return 3

    def inherited_d(self) -> int:
        return 4

    def inherited_e(self) -> int:
        return 5

    def inherited_f(self) -> int:
        return 6

    def inherited_g(self) -> int:
        return 7

    def inherited_h(self) -> int:
        return 8


class Outer(Parent):
    class Inner(Parent):
        def __init__(self, value: int):
            self._value = value

        @property
        def value(self) -> int:
            return self._value

        @value.setter
        def value(self, value: int):
            self._value = value

        def add(self, amount: int) -> int:
            self._value += amount
            return self._value

        @staticmethod
        def twice(value: int) -> int:
            return value * 2

        @classmethod
        def from_value(cls, value: int) -> "Inner":
            return cls(value)

        def same_local(self, other: "Inner") -> "Inner":
            return other

        def same_qualified(self, other: "Outer.Inner") -> "Outer.Inner":
            return other

        def same_forward(self, other: "Outer.Inner.Deep") -> "Outer.Inner.Deep":
            return other

        class Deep(Parent):
            def __init__(self, value: int):
                self.value = value

            def increment(self) -> int:
                self.value += 1
                return self.value

    class Item(Parent):
        def __init__(self, label: str):
            self.label = label

        def get_label(self) -> str:
            return self.label


class Other(Parent):
    class Item(Parent):
        def __init__(self, number: int):
            self.number = number

        def get_number(self) -> int:
            return self.number


class Base(Parent):
    class Child(Parent):
        def __init__(self, value: int):
            self.value = value

        def read(self) -> int:
            return self.value


class Inherits(Base):
    pass


class InheritsAgain(Base):
    pass


class InheritsThird(Base):
    pass


class InheritsFourth(Base):
    pass


class InheritsFifth(Base):
    pass


class InheritsSixth(Base):
    pass


class InheritsSeventh(Base):
    pass


class InheritsEighth(Base):
    pass


class InheritsNinth(Base):
    pass


class Shadows(Base):
    class Child(Parent):
        def __init__(self, value: str):
            self.value = value

        def read(self) -> str:
            return self.value


from __MODULE__ import Outer as OuterAlias

def echo_alias(value: OuterAlias.Inner) -> OuterAlias.Inner:
    return value
"#;

const SOURCE: &str = r#"
class Outer:
    class Inner:
        def __init__(self, value: int):
            self._value = value

        @property
        def value(self) -> int:
            return self._value

        @value.setter
        def value(self, value: int):
            self._value = value

        def add(self, amount: int) -> int:
            self._value += amount
            return self._value

        @staticmethod
        def twice(value: int) -> int:
            return value * 2

        @classmethod
        def from_value(cls, value: int) -> "Inner":
            return cls(value)

        def same_local(self, other: "Inner") -> "Inner":
            return other

        def same_qualified(self, other: "Outer.Inner") -> "Outer.Inner":
            return other

        def same_forward(self, other: "Outer.Inner.Deep") -> "Outer.Inner.Deep":
            return other

        class Deep:
            def __init__(self, value: int):
                self.value = value

            def increment(self) -> int:
                self.value += 1
                return self.value

    class Item:
        def __init__(self, label: str):
            self.label = label

        def get_label(self) -> str:
            return self.label


class Other:
    class Item:
        def __init__(self, number: int):
            self.number = number

        def get_number(self) -> int:
            return self.number


class Base:
    class Child:
        def __init__(self, value: int):
            self.value = value

        def read(self) -> int:
            return self.value

    def make_base_child(self) -> "Child":
        return Base.Child(17)


class Inherits(Base):
    pass


class Shadows(Base):
    class Child:
        def __init__(self, value: str):
            self.value = value

        def read(self) -> str:
            return self.value


from __MODULE__ import Outer as OuterAlias

def echo_alias(value: OuterAlias.Inner) -> OuterAlias.Inner:
    return value
"#;

const INHERITED_ROLE_BASE: &str = r#"
class Base:
    @classmethod
    def class_role(cls, self: int, value: str) -> str:
        return f"{cls.__name__}:{self}:{value}"
"#;

const INHERITED_ROLE_CHILD: &str = r"
from __BASE_MODULE__ import Base

class Outer:
    class Inner(Base):
        pass
";

const METHOD_ROLES_SOURCE: &str = r#"
class RoleControls:
    @classmethod
    def class_role(cls, self: int, value: str) -> str:
        return f"{cls.__name__}:{self}:{value}"

    @staticmethod
    def static_role(self: int, value: str) -> str:
        return f"{self}:{value}"

    def instance_role(self, value: int) -> int:
        return value + 1

class Outer:
    class Inner:
        def __init__(self, value: int):
            self.value = value

        @classmethod
        def class_role(cls, self: int, value: str) -> str:
            return f"{cls.__name__}:{self}:{value}"

        @staticmethod
        def static_role(self: int, value: str) -> str:
            return f"{self}:{value}"

        def instance_role(self, value: int) -> int:
            return self.value + value

    class CDict(dict):
        pass

    class CBytes(bytes):
        pass
"#;

fn config() -> Config {
    config_with_inheritance_deduplication(true)
}

fn config_with_inheritance_deduplication(enabled: bool) -> Config {
    Config::builder()
        .traverse_submodules(false)
        .deduplicate_inherited_members(enabled)
        .generate_dependencies(false)
        .generate_provenance(false)
        .build()
}

fn options() -> GenerationOptions {
    GenerationOptions::new().with_nested_classes(true)
}

fn source(module_name: &str) -> String {
    SOURCE.replace("__MODULE__", module_name)
}

fn parity_source(module_name: &str) -> String {
    PARITY_SOURCE.replace("__MODULE__", module_name)
}

fn live_codegen(module_name: &str) -> Codegen {
    Codegen::new(config())
        .with_generation_options(options())
        .module_from_str(&source(module_name), module_name)
        .expect("register nested Python module")
}

fn parity_live_codegen(module_name: &str) -> Codegen {
    Codegen::new(config())
        .with_generation_options(options())
        .module_from_str(&parity_source(module_name), module_name)
        .expect("register nested parity Python module")
}

fn artifact(codegen: Codegen) -> String {
    let generated = codegen
        .generate_artifact_with_report()
        .expect("generate nested-class bindings");
    generated.artifact.contents().to_owned()
}

fn without_source_embedding(rust: &str) -> String {
    let mut file = syn::parse_file(rust).expect("parse generated artifact");
    for item in &mut file.items {
        if let syn::Item::Mod(module) = item {
            if let Some((_, items)) = &mut module.content {
                items.retain(|item| {
                    !matches!(item, syn::Item::Fn(function)
                        if function.sig.ident == "pyo3_embed_python_source_code")
                });
            }
        }
    }
    prettyplease::unparse(&file)
}

#[test]
fn flat_class_baseline_keeps_nested_policy_inert_and_confirms_ir_model_difference() {
    let source = "class Flat:\n    def read(self) -> int:\n        return 3\n";
    let live = artifact(
        Codegen::new(config())
            .module_from_str(source, "nested_flat_control")
            .expect("register flat baseline source"),
    );
    let disabled = artifact(
        Codegen::new(config())
            .with_generation_options(GenerationOptions::new().with_nested_classes(false))
            .module_from_str(source, "nested_flat_control")
            .expect("register explicitly disabled flat source"),
    );
    assert_eq!(live, disabled);
    assert!(!live.contains("__nested_classes"));
    assert!(!live.contains("#[repr(transparent)]"));

    let captured = Codegen::new(config())
        .with_capture(CaptureOptions::default().with_allow_partial(true))
        .expect("enable flat baseline capture")
        .module_from_str(source, "nested_flat_control")
        .expect("register flat baseline capture source")
        .capture()
        .expect("capture flat baseline source");
    let replayed = artifact(
        Codegen::new(config())
            .modules_from_ir(captured.schema().clone())
            .expect("register flat baseline external IR"),
    );
    assert!(replayed.contains("#[repr(transparent)]"));
    assert!(!replayed.contains("__nested_classes"));
}

fn generated_diff(expected: &str, actual: &str, context: &str) -> Option<String> {
    if expected == actual {
        return None;
    }
    let mismatch = expected
        .chars()
        .zip(actual.chars())
        .position(|(left, right)| left != right)
        .unwrap_or_else(|| expected.len().min(actual.len()));
    let start = mismatch.saturating_sub(160);
    let end = mismatch + 320;
    Some(format!(
        "{context}: generated output differs at byte {mismatch} (expected {} bytes, actual {} bytes)\nexpected: {:?}\nactual: {:?}",
        expected.len(),
        actual.len(),
        expected.get(start..end.min(expected.len())),
        actual.get(start..end.min(actual.len())),
    ))
}

#[test]
fn nested_live_ir_capture_replay_and_metadata_agree() {
    let baseline = Codegen::new(config())
        .module_from_str(&parity_source("nested_parity"), "nested_parity")
        .expect("register default-policy module");
    let baseline = artifact(baseline);
    let explicitly_disabled = Codegen::new(config())
        .with_generation_options(GenerationOptions::new().with_nested_classes(false))
        .module_from_str(&parity_source("nested_parity"), "nested_parity")
        .expect("register disabled-policy module");
    assert_eq!(baseline, artifact(explicitly_disabled));

    let live = artifact(parity_live_codegen("nested_parity"));
    for expected in [
        "pub trait PyObjectBase",
        "pub mod __nested_classes",
        "pub mod Outer",
        "pub mod Inner",
        "pub struct InnerClass",
        "pub mod Deep",
        "pub struct DeepClass",
        "pub mod Other",
        "pub struct ItemClass",
    ] {
        assert!(live.contains(expected), "missing `{expected}`:\n{live}");
    }
    assert!(
        live.contains("nested_parity.Outer.Inner"),
        "canonical nested path missing:\n{live}"
    );

    let captured = Codegen::new(config())
        .with_generation_options(options())
        .with_capture(CaptureOptions::default().with_allow_partial(true))
        .expect("enable nested capture")
        .module_from_str(&parity_source("nested_parity"), "nested_parity")
        .expect("register capture source")
        .capture()
        .unwrap_or_else(|failure| {
            panic!(
                "complete nested capture expected: {failure}; assessment: {:#?}",
                failure.assessment()
            )
        });
    assert!(captured.manifest().assessment().discovery().complete());
    let captured_inner = captured
        .schema()
        .modules
        .iter()
        .flat_map(|module| &module.classes)
        .find(|class| class.name.ends_with(".Outer.Inner"))
        .expect("captured schema retains canonical nested Inner class");
    let captured_forward = captured_inner
        .methods
        .iter()
        .find(|method| method.name.ends_with(".same_forward"))
        .expect("captured schema retains same_forward method");
    let captured_forward_param = captured_forward
        .params
        .iter()
        .find(|parameter| parameter.name == "other")
        .expect("captured same_forward parameter");
    assert!(
        captured_forward_param.annotation.contains("Deep")
            && captured_forward.return_type.contains("Deep"),
        "capture lost nested forward annotations: param={:?}, return={:?}",
        captured_forward_param.annotation,
        captured_forward.return_type,
    );
    let captured_factory = captured_inner
        .methods
        .iter()
        .find(|method| method.name.ends_with(".from_value"))
        .expect("captured schema retains nested classmethod");
    assert!(
        captured_factory.return_type.contains("Inner"),
        "capture lost the nested classmethod self return: {:?}",
        captured_factory.return_type
    );
    let captured_alias = captured
        .schema()
        .modules
        .iter()
        .flat_map(|module| &module.functions)
        .find(|function| function.name.ends_with(".echo_alias"))
        .expect("captured schema retains imported nested class alias function");
    let captured_alias_param = captured_alias
        .params
        .iter()
        .find(|parameter| parameter.name == "value")
        .expect("captured echo_alias value parameter");
    assert!(
        captured_alias_param.annotation.contains("Inner")
            && captured_alias.return_type.contains("Inner"),
        "capture lost imported nested alias annotation: param={:?}, return={:?}",
        captured_alias_param.annotation,
        captured_alias.return_type,
    );

    let metadata =
        ExternalIrMetadata::from_envelope_json(captured.schema(), captured.artifact().bytes())
            .expect("read nested capture metadata");
    assert_eq!(
        metadata.status(MetadataFamily::NestedClasses),
        MetadataStatus::Recognized
    );

    let replayed = Codegen::new(config())
        .with_generation_options(options())
        .with_external_ir_metadata(metadata)
        .expect("attach nested metadata before IR registration")
        .modules_from_ir(captured.schema().clone())
        .expect("register captured nested IR");
    let expected = without_source_embedding(&live);
    let replayed = without_source_embedding(&artifact(replayed));
    let replay_diff = generated_diff(&expected, &replayed, "captured IR replay");

    // Programmatic SchemaIr derives the same owner chain from classes retained in
    // the real module registry, without needing an envelope extension.
    let direct_ir = Codegen::new(config())
        .with_generation_options(options())
        .modules_from_ir(captured.schema().clone())
        .expect("register direct nested IR");
    let direct = without_source_embedding(&artifact(direct_ir));
    let direct_diff = generated_diff(&expected, &direct, "direct IR generation");
    assert!(
        replay_diff.is_none() && direct_diff.is_none(),
        "{}\n{}",
        replay_diff.unwrap_or_default(),
        direct_diff.unwrap_or_default(),
    );
}

#[test]
fn selected_nested_method_retains_canonical_owners() {
    let selected = Codegen::new(config())
        .with_generation_options(options())
        .with_selection(SelectionOptions::new(["nested_selected.Outer.Inner.add"]))
        .expect("select nested method")
        .module_from_str(&source("nested_selected"), "nested_selected")
        .expect("register selected nested module")
        .generate_artifact_with_selection()
        .expect("generate selected nested method");
    let rust = selected.generated().artifact.contents();
    assert!(rust.contains("pub mod __nested_classes"), "{rust}");
    assert!(rust.contains("pub struct InnerClass"), "{rust}");
    assert!(rust.contains("fn add"), "{rust}");
    assert!(
        !rust.contains("pub struct ItemClass"),
        "unselected sibling leaked:\n{rust}"
    );
    assert!(
        selected
            .manifest()
            .roots()
            .contains(&"nested_selected.Outer.Inner.add".to_owned())
    );
}

#[test]
fn selected_nested_self_annotation_keeps_original_owner() {
    let selected = Codegen::new(config())
        .with_generation_options(options())
        .with_selection(SelectionOptions::new([
            "nested_selected.Outer.Inner.same_local",
        ]))
        .expect("select nested-self method")
        .module_from_str(&source("nested_selected"), "nested_selected")
        .expect("register nested module")
        .generate_artifact_with_selection()
        .expect("generate selected nested-self method");
    let rust = selected.generated().artifact.contents();
    assert_method_return(rust, "same_local", "InnerClass");
}

#[test]
fn unverified_class_bound_signature_does_not_use_nested_alias_in_selected_output() {
    let source = "class Outer:\n    class Inner:\n        def echo(self, other: 'Inner') -> 'Inner':\n            return other\n\nOuter.Inner.echo.__qualname__ = 'echo'\n";
    let full = artifact(
        Codegen::new(config())
            .with_generation_options(options())
            .module_from_str(source, "unverified_owner")
            .expect("register full unverified-owner module"),
    );
    let selected = Codegen::new(config())
        .with_generation_options(options())
        .with_selection(SelectionOptions::new(["unverified_owner.Outer.Inner.echo"]))
        .expect("select class-bound unverified-owner method")
        .module_from_str(source, "unverified_owner")
        .expect("register selected unverified-owner module")
        .generate_artifact_with_selection()
        .expect("generate selected unverified-owner method");
    let selected = selected.generated().artifact.contents();

    assert_method_signature_uses_dynamic_types(&full, "echo");
    assert_method_signature_uses_dynamic_types(selected, "echo");
}

#[test]
fn selected_nested_child_uses_declaring_owner_over_same_name_shadow() {
    for deduplicated in [true, false] {
        let selected = Codegen::new(config_with_inheritance_deduplication(deduplicated))
            .with_generation_options(options())
            .with_selection(SelectionOptions::new([
                "nested_selected.Shadows.make_base_child",
            ]))
            .expect("select inherited nested-child method")
            .module_from_str(&source("nested_selected"), "nested_selected")
            .expect("register nested shadow source")
            .generate_artifact_with_selection()
            .expect("generate selected nested-child method");
        assert_method_return(
            selected.generated().artifact.contents(),
            "make_base_child",
            "__nested_classes::Base::Child::ChildClass",
        );
    }
}

fn assert_method_return(rust: &str, method: &str, expected: &str) {
    fn collect(items: &[syn::Item], method: &str, returns: &mut Vec<String>) {
        for item in items {
            match item {
                syn::Item::Mod(module) => {
                    if let Some((_, items)) = &module.content {
                        collect(items, method, returns);
                    }
                }
                syn::Item::Impl(implementation) => {
                    for item in &implementation.items {
                        if let syn::ImplItem::Fn(function) = item {
                            if function.sig.ident == method {
                                returns.push(function.sig.output.to_token_stream().to_string());
                            }
                        }
                    }
                }
                syn::Item::Trait(declaration) => {
                    for item in &declaration.items {
                        if let syn::TraitItem::Fn(function) = item {
                            if function.sig.ident == method {
                                returns.push(function.sig.output.to_token_stream().to_string());
                            }
                        }
                    }
                }
                _ => {}
            }
        }
    }
    let parsed = syn::parse_file(rust).expect("generated Rust should parse");
    let mut returns = Vec::new();
    collect(&parsed.items, method, &mut returns);
    assert!(!returns.is_empty(), "generated method {method} is missing");
    for output in returns {
        assert!(
            output.replace(' ', "").contains(expected),
            "{method} must return {expected}, got {output}"
        );
    }
}

fn assert_method_signature_uses_dynamic_types(rust: &str, method: &str) {
    fn collect(items: &[syn::Item], method: &str, signatures: &mut Vec<syn::Signature>) {
        for item in items {
            match item {
                syn::Item::Mod(module) => {
                    if let Some((_, items)) = &module.content {
                        collect(items, method, signatures);
                    }
                }
                syn::Item::Impl(implementation) => {
                    for item in &implementation.items {
                        if let syn::ImplItem::Fn(function) = item {
                            if function.sig.ident == method {
                                signatures.push(function.sig.clone());
                            }
                        }
                    }
                }
                syn::Item::Trait(declaration) => {
                    for item in &declaration.items {
                        if let syn::TraitItem::Fn(function) = item {
                            if function.sig.ident == method {
                                signatures.push(function.sig.clone());
                            }
                        }
                    }
                }
                _ => {}
            }
        }
    }

    let parsed = syn::parse_file(rust).expect("generated Rust should parse");
    let mut signatures = Vec::new();
    collect(&parsed.items, method, &mut signatures);
    assert!(
        !signatures.is_empty(),
        "generated method {method} is missing"
    );
    for signature in signatures {
        let inputs = signature.inputs.to_token_stream().to_string();
        let output = signature.output.to_token_stream().to_string();
        assert!(
            inputs.contains("impl :: pyo3 :: IntoPyObject")
                || inputs.contains("impl pyo3 :: IntoPyObject")
                || inputs.contains("impl IntoPyObject"),
            "{method} must leave its unverified nested input dynamic, got {inputs}"
        );
        assert!(
            output.contains("Bound < 'py , :: pyo3 :: types :: PyAny >")
                || output.contains("Bound < 'py , pyo3 :: types :: PyAny >")
                || output.contains("Bound < 'py , PyAny >"),
            "{method} must leave its unverified nested return dynamic, got {output}"
        );
    }
}

#[test]
fn selected_nested_typed_property_runs_in_generated_consumer() {
    let source = "class Outer:\n    class Item:\n        pass\n    class Inner:\n        item: 'Outer.Item | None' = None\n";
    let selected = Codegen::new(config())
        .with_generation_options(options())
        .with_selection(SelectionOptions::new([
            "nested_property_consumer.Outer.Inner.item",
        ]))
        .expect("select nested typed property")
        .module_from_str(source, "nested_property_consumer")
        .expect("register nested typed property fixture")
        .generate_artifact_with_selection()
        .expect("generate selected nested typed property");
    let generated = selected.generated().artifact.contents();
    assert!(generated.contains("ItemClass"), "{generated}");
    assert!(generated.contains("fn set_item"), "{generated}");
    run_selected_property_consumer(generated);
}

#[test]
fn companion_namespace_is_allocated_after_ordinary_names() {
    let rust = artifact(
        Codegen::new(config())
            .with_generation_options(options())
            .module_from_str(
                "class __nested_classes: pass\nclass Outer:\n    class Inner: pass\n",
                "collision_pkg",
            )
            .expect("register colliding nested module"),
    );
    let file = syn::parse_file(&rust).expect("parse generated collision fixture");
    let pkg = file
        .items
        .iter()
        .find_map(|item| match item {
            syn::Item::Mod(module) if module.ident == "collision_pkg" => module.content.as_ref(),
            _ => None,
        })
        .expect("find generated Python module");
    let companions = pkg
        .1
        .iter()
        .filter_map(|item| match item {
            syn::Item::Mod(module) if module.ident.to_string().starts_with("__nested_classes") => {
                Some(module.ident.to_string())
            }
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(companions.len(), 1, "{rust}");
    assert_eq!(companions[0], "__nested_classes1", "{rust}");
    assert!(rust.contains("pub struct InnerClass"), "{rust}");
}

#[test]
fn function_local_class_alias_is_omitted_and_capture_reports_loss() {
    let source = "
def make_local():
    class Local:
        def read(self) -> int:
            return 7
    return Local

LocalAlias = make_local()
";
    let generated = artifact(
        Codegen::new(config())
            .with_generation_options(options())
            .module_from_str(source, "nested_local_negative")
            .expect("register local-class fixture"),
    );
    assert!(
        !generated.contains("pub struct LocalAlias"),
        "function-local class must not become an importable wrapper:\n{generated}"
    );

    let captured = Codegen::new(config())
        .with_generation_options(options())
        .with_capture(CaptureOptions::default().with_allow_partial(true))
        .expect("enable partial capture")
        .module_from_str(source, "nested_local_negative")
        .expect("register local-class capture fixture")
        .capture()
        .expect("partial capture should retain the representable subset");
    assert!(
        captured
            .manifest()
            .assessment()
            .losses()
            .iter()
            .any(|loss| {
                loss.reason() == CaptureLossReason::NestedOwnership
                    && loss.symbol().ends_with("LocalAlias")
            }),
        "expected an explicit nested-ownership loss for the function-local class alias: {:?}",
        captured.manifest().assessment().losses()
    );
}

#[test]
fn nested_wrappers_run_real_python_lookup_in_both_rust_editions() {
    let live = artifact(live_codegen("pkg"));
    for edition in ["2021", "2024"] {
        run_runtime_consumer(&live, edition, true);
    }
}

#[test]
fn nested_python_and_c_descriptors_keep_method_roles_and_explicit_self() {
    let generated = artifact(
        Codegen::new(config())
            .with_generation_options(options())
            .module_from_str(METHOD_ROLES_SOURCE, "nested_method_roles")
            .expect("register nested method-role source"),
    );
    for edition in ["2021", "2024"] {
        run_method_roles_consumer(&generated, edition);
    }
}

#[test]
fn inherited_nested_classmethod_uses_actual_child_owner_across_modules() {
    let captured = Codegen::new(config())
        .with_generation_options(options())
        .with_capture(CaptureOptions::default().with_allow_partial(true))
        .expect("enable cross-module nested capture")
        .module_from_str(INHERITED_ROLE_BASE, "nested_method_base_capture")
        .expect("register captured base module")
        .module_from_str(
            &INHERITED_ROLE_CHILD.replace("__BASE_MODULE__", "nested_method_base_capture"),
            "nested_method_child_capture",
        )
        .expect("register captured nested child module")
        .capture()
        .expect("capture inherited nested classmethod");
    let captured_schema = serde_json::to_value(captured.schema())
        .expect("serialize captured nested classmethod schema");
    let inner = captured_schema["modules"]
        .as_array()
        .expect("captured modules")
        .iter()
        .flat_map(|module| module["classes"].as_array().into_iter().flatten())
        .find(|class| {
            class["name"]
                .as_str()
                .is_some_and(|name| name.ends_with(".Outer.Inner"))
        })
        .expect("captured schema contains nested child class");
    let class_method = inner["methods"]
        .as_array()
        .expect("captured methods")
        .iter()
        .find(|method| {
            method["name"]
                .as_str()
                .is_some_and(|name| name.ends_with(".class_role"))
        })
        .expect("captured schema contains inherited classmethod");
    assert_eq!(
        class_method["kind"]["Method"]["method_type"], "Class",
        "capture must retain classmethod binding: {class_method}",
    );
    assert!(
        class_method["params"]
            .as_array()
            .is_some_and(|params| params.iter().any(|parameter| parameter["name"] == "self")),
        "capture must retain explicit self argument: {class_method}",
    );

    let base_name = "nested_method_base_runtime";
    let child_name = "nested_method_child_runtime";
    let generated = artifact(
        Codegen::new(config())
            .with_generation_options(options())
            .module_from_str(INHERITED_ROLE_BASE, base_name)
            .expect("register runtime base module")
            .module_from_str(
                &INHERITED_ROLE_CHILD.replace("__BASE_MODULE__", base_name),
                child_name,
            )
            .expect("register runtime nested child module"),
    );
    for edition in ["2021", "2024"] {
        run_inherited_nested_classmethod_consumer(&generated, edition, base_name, child_name);
    }
}

#[test]
fn flat_nested_self_alias_survives_same_name_descendant() {
    let generated = artifact(
        Codegen::new(config_with_inheritance_deduplication(false))
            .with_generation_options(options())
            .module_from_str(&source("pkg"), "pkg")
            .expect("register explicit-flat nested source"),
    );
    run_runtime_consumer(&generated, "2021", false);
}

#[test]
fn deduplicated_parity_artifact_compiles_inside_an_outer_rust_module() {
    let generated = artifact(parity_live_codegen("nested_parity"));
    run_compile_consumer(&generated, "2021");
}

#[test]
fn nested_literal_helpers_compile_with_flat_control() {
    let nested = Codegen::new(config())
        .with_generation_options(GenerationOptions::new().with_nested_classes(true).with_literal_unions(true))
        .module_from_str(
            "from typing import Literal\nclass Outer:\n    class Inner:\n        def choose(self, value: Literal['a', 'b']) -> Literal['a', 'b']:\n            return value\n",
            "nested_literal_helpers",
        )
        .expect("register nested Literal source");
    let nested = artifact(nested);
    assert!(
        nested.contains("super::super::super::Pyo3BindgenLiteralUnion"),
        "{nested}"
    );
    run_compile_consumer(&nested, "2021");

    let flat = Codegen::new(config())
        .with_generation_options(GenerationOptions::new().with_literal_unions(true))
        .module_from_str(
            "from typing import Literal\nclass Inner:\n    def choose(self, value: Literal['a', 'b']) -> Literal['a', 'b']:\n        return value\n",
            "flat_literal_helpers",
        )
        .expect("register flat Literal source");
    run_compile_consumer(&artifact(flat), "2024");
}

#[test]
fn nested_collection_helpers_compile_with_flat_control() {
    let nested_schema: pyo3_bindgen_engine::SchemaIr = serde_json::from_str(
        r#"{"modules":[{"name":"pkg","docstring":null,"is_package":true,"classes":[{"name":"pkg.Outer","base_classes":[],"docstring":null,"methods":[],"properties":[]},{"name":"pkg.Outer.Inner","base_classes":[],"docstring":null,"methods":[{"name":"pkg.Outer.Inner.children","kind":{"Method":{"method_type":"Instance"}},"params":[{"name":"self","kind":"PositionalOrKeyword","annotation":"","has_default":false}],"return_type":"Collection[int]","docstring":null}],"properties":[]}],"enums":[],"functions":[],"properties":[],"submodules":[],"prelude":[],"imports":[],"type_vars":[]}]}"#,
    )
    .expect("parse nested Collection IR");
    let nested = Codegen::new(config())
        .with_generation_options(GenerationOptions::new().with_nested_classes(true))
        .modules_from_ir(nested_schema)
        .expect("register nested Collection IR");
    let nested = artifact(nested);
    assert!(
        nested.contains("super::super::super::super::PyCollection"),
        "{nested}"
    );
    run_compile_consumer(&nested, "2021");

    let flat_schema: pyo3_bindgen_engine::SchemaIr = serde_json::from_str(
        r#"{"modules":[{"name":"pkg","docstring":null,"is_package":true,"classes":[{"name":"pkg.Inner","base_classes":[],"docstring":null,"methods":[{"name":"pkg.Inner.children","kind":{"Method":{"method_type":"Instance"}},"params":[{"name":"self","kind":"PositionalOrKeyword","annotation":"","has_default":false}],"return_type":"Collection[int]","docstring":null}],"properties":[]}],"enums":[],"functions":[],"properties":[],"submodules":[],"prelude":[],"imports":[],"type_vars":[]}]}"#,
    )
    .expect("parse flat Collection IR");
    let flat = Codegen::new(config())
        .modules_from_ir(flat_schema)
        .expect("register flat Collection IR");
    run_compile_consumer(&artifact(flat), "2024");
}

fn run_compile_consumer(generated: &str, edition: &str) {
    let mut directory =
        bounded_consumer::OwnedTempDir::allocate(&format!("nested_parity_compile_{edition}"))
            .expect("allocate bounded parity consumer directory");
    let root = directory.path().to_path_buf();
    fs::create_dir(root.join("src")).expect("create parity consumer source directory");
    fs::write(
        root.join("Cargo.toml"),
        format!(
            "[package]\nname = \"nested_parity_consumer\"\nversion = \"0.0.0\"\nedition = \"{edition}\"\n\n[workspace]\n\n[dependencies]\npyo3 = {{ version = \"=0.30.1\", features = [\"auto-initialize\"] }}\n"
        ),
    )
    .expect("write parity consumer manifest");
    fs::write(
        root.join("src/lib.rs"),
        format!("mod arbitrary_outer {{\n{generated}\n}}\n"),
    )
    .expect("write parity consumer source");

    let mut command = Command::new(std::env::var("CARGO").unwrap_or_else(|_| "cargo".into()));
    command
        .args(["check", "--offline", "--quiet"])
        .current_dir(&root)
        .env("CARGO_INCREMENTAL", "0")
        .env("CARGO_BUILD_JOBS", "2")
        .env("CARGO_PROFILE_DEV_DEBUG", "0")
        .env("CARGO_TARGET_DIR", root.join("target"));
    let output = directory
        .run(&mut command, bounded_consumer::cargo_command_timeout())
        .unwrap_or_else(|error| panic!("bounded parity compile failed: {error}"));
    if !output.status.success() {
        directory.retain();
        panic!(
            "edition {edition} deduplicated parity artifact failed compilation; retained {}\nstdout:\n{}\nstderr:\n{}",
            root.display(),
            output.stdout,
            output.stderr,
        );
    }
}

fn run_inherited_nested_classmethod_consumer(
    generated: &str,
    edition: &str,
    base_name: &str,
    child_name: &str,
) {
    let mut directory = bounded_consumer::OwnedTempDir::allocate(&format!(
        "nested_inherited_classmethod_{edition}"
    ))
    .expect("allocate inherited nested-classmethod consumer directory");
    let root = directory.path().to_path_buf();
    fs::create_dir(root.join("src")).expect("create inherited consumer source directory");
    fs::write(
        root.join("Cargo.toml"),
        format!(
            "[package]\nname = \"nested_inherited_classmethod_consumer\"\nversion = \"0.0.0\"\nedition = \"{edition}\"\n\n[workspace]\n\n[dependencies]\npyo3 = {{ version = \"=0.30.1\", features = [\"auto-initialize\"] }}\n"
        ),
    )
    .expect("write inherited consumer manifest");
    let consumer_source = format!(
        r#"
mod arbitrary_outer {{
{generated}
}}

#[cfg(test)]
mod tests {{
    #[test]
    fn inherited_nested_classmethod_binds_child_and_keeps_explicit_self() -> pyo3::PyResult<()> {{
        pyo3::Python::attach(|py| {{
            super::arbitrary_outer::{base_name}::pyo3_embed_python_source_code(py)?;
            super::arbitrary_outer::{child_name}::pyo3_embed_python_source_code(py)?;
            let result = super::arbitrary_outer::{child_name}::__nested_classes::Outer::Inner::InnerClass::class_role(
                py,
                73,
                "cross-module",
            )?;
            assert_eq!(result, "Inner:73:cross-module");
            Ok(())
        }})
    }}
}}
"#
    );
    fs::write(root.join("src/lib.rs"), consumer_source).expect("write inherited consumer source");

    let mut command = Command::new(std::env::var("CARGO").unwrap_or_else(|_| "cargo".into()));
    command
        .args(["test", "--offline", "--quiet"])
        .current_dir(&root)
        .env("CARGO_INCREMENTAL", "0")
        .env("CARGO_BUILD_JOBS", "2")
        .env("CARGO_PROFILE_DEV_DEBUG", "0")
        .env("CARGO_TARGET_DIR", root.join("target"));
    let output = directory
        .run(&mut command, bounded_consumer::cargo_command_timeout())
        .unwrap_or_else(|error| panic!("bounded inherited consumer failed: {error}"));
    assert!(
        output.status.success(),
        "edition {edition} inherited nested-classmethod consumer failed\nstdout:\n{}\nstderr:\n{}",
        output.stdout,
        output.stderr
    );
    assert!(
        output.stdout.contains("1 passed"),
        "edition {edition} inherited consumer did not execute runtime assertions:\n{}",
        output.stdout
    );
}

fn run_method_roles_consumer(generated: &str, edition: &str) {
    let mut directory =
        bounded_consumer::OwnedTempDir::allocate(&format!("nested_method_roles_{edition}"))
            .expect("allocate nested method-role consumer directory");
    let root = directory.path().to_path_buf();
    fs::create_dir(root.join("src")).expect("create method-role consumer source directory");
    fs::write(
        root.join("Cargo.toml"),
        format!(
            "[package]\nname = \"nested_method_roles_consumer\"\nversion = \"0.0.0\"\nedition = \"{edition}\"\n\n[workspace]\n\n[dependencies]\npyo3 = {{ version = \"=0.30.1\", features = [\"auto-initialize\"] }}\n"
        ),
    )
    .expect("write method-role consumer manifest");
    let consumer_source = format!(
        r#"
mod arbitrary_outer {{
{generated}
}}

#[cfg(test)]
mod tests {{
    use super::arbitrary_outer::nested_method_roles;
    use super::arbitrary_outer::nested_method_roles::RoleControlsMethods;
    use super::arbitrary_outer::nested_method_roles::__nested_classes::Outer::Inner::InnerClassMethods;
    use pyo3::types::PyAnyMethods;

    #[test]
    fn nested_roles_preserve_receiver_and_explicit_self() -> pyo3::PyResult<()> {{
        pyo3::Python::attach(|py| {{
            nested_method_roles::pyo3_embed_python_source_code(py)?;

            let inner = nested_method_roles::__nested_classes::Outer::Inner::InnerClass::new(py, 9)?;
            assert_eq!(inner.instance_role(py, 4)?, 13);
            assert_eq!(
                nested_method_roles::__nested_classes::Outer::Inner::InnerClass::class_role(
                    py,
                    31,
                    "nested",
                )?,
                "Inner:31:nested",
            );
            assert_eq!(
                nested_method_roles::__nested_classes::Outer::Inner::InnerClass::static_role(
                    py,
                    32,
                    "static",
                )?,
                "32:static",
            );

            let controls = nested_method_roles::RoleControls::from_py_any(
                py.import("nested_method_roles")?.getattr("RoleControls")?.call0()?,
            )?;
            assert_eq!(controls.instance_role(py, 4)?, 5);
            assert_eq!(
                nested_method_roles::RoleControls::class_role(py, 33, "top")?,
                "RoleControls:33:top",
            );
            assert_eq!(
                nested_method_roles::RoleControls::static_role(py, 34, "top")?,
                "34:top",
            );

            let fromkeys = nested_method_roles::__nested_classes::Outer::CDict::CDictClass::fromkeys(
                py,
                ["nested"],
                7_i64,
            )?;
            assert_eq!(
                fromkeys.extract::<std::collections::HashMap<String, i64>>()?,
                std::collections::HashMap::from([("nested".to_owned(), 7_i64)]),
            );
            let from = pyo3::types::PyBytes::new(py, b"ab");
            let to = pyo3::types::PyBytes::new(py, b"cd");
            let table = nested_method_roles::__nested_classes::Outer::CBytes::CBytesClass::maketrans(
                py,
                from.as_any(),
                to.as_any(),
            )?;
            let table = table.extract::<Vec<u8>>()?;
            assert_eq!(table[b'a' as usize], b'c');
            assert_eq!(table[b'b' as usize], b'd');
            Ok(())
        }})
    }}
}}
"#
    );
    fs::write(root.join("src/lib.rs"), consumer_source).expect("write method-role consumer source");

    let mut command = Command::new(std::env::var("CARGO").unwrap_or_else(|_| "cargo".into()));
    command
        .args(["test", "--offline", "--quiet"])
        .current_dir(&root)
        .env("CARGO_INCREMENTAL", "0")
        .env("CARGO_BUILD_JOBS", "2")
        .env("CARGO_PROFILE_DEV_DEBUG", "0")
        .env("CARGO_TARGET_DIR", root.join("target"));
    let output = directory
        .run(&mut command, bounded_consumer::cargo_command_timeout())
        .unwrap_or_else(|error| panic!("bounded method-role consumer failed: {error}"));
    assert!(
        output.status.success(),
        "edition {edition} nested method-role consumer failed\nstdout:\n{}\nstderr:\n{}",
        output.stdout,
        output.stderr
    );
    assert!(
        output.stdout.contains("1 passed"),
        "edition {edition} method-role consumer did not execute runtime assertions:\n{}",
        output.stdout
    );
}

fn run_selected_property_consumer(generated: &str) {
    let mut directory =
        bounded_consumer::OwnedTempDir::allocate("selected_nested_property_consumer")
            .expect("allocate selected nested-property consumer directory");
    let root = directory.path().to_path_buf();
    fs::create_dir(root.join("src")).expect("create selected consumer source directory");
    fs::write(
        root.join("Cargo.toml"),
        "[package]\nname = \"selected_nested_property_consumer\"\nversion = \"0.0.0\"\nedition = \"2024\"\n\n[workspace]\n\n[dependencies]\npyo3 = { version = \"=0.30.1\", features = [\"auto-initialize\"] }\n",
    )
    .expect("write selected consumer manifest");
    fs::write(
        root.join("src/lib.rs"),
        format!(
            r#"
{generated}

#[cfg(test)]
mod tests {{
    use super::nested_property_consumer::__nested_classes::Outer::Inner::InnerClassMethods;
    use super::nested_property_consumer;
    use pyo3::types::PyAnyMethods;

    #[test]
    fn selected_property_uses_the_nested_wrapper_type() -> pyo3::PyResult<()> {{
        pyo3::Python::attach(|py| {{
            nested_property_consumer::pyo3_embed_python_source_code(py)?;
            let python_item = py
                .import("nested_property_consumer")?
                .getattr("Outer")?
                .getattr("Item")?
                .call0()?;
            let item = super::nested_property_consumer::__nested_classes::Outer::Item::ItemClass::from_py_any(
                python_item,
            )?;
            let python_inner = py
                .import("nested_property_consumer")?
                .getattr("Outer")?
                .getattr("Inner")?
                .call0()?;
            let inner = super::nested_property_consumer::__nested_classes::Outer::Inner::InnerClass::from_py_any(
                python_inner,
            )?;
            inner.set_item(py, Some(item.clone_ref(py)))?;
            let observed = inner.item(py)?.expect("typed property value");
            assert!(observed.as_any(py).is(item.as_any(py)));
            inner.set_item(py, None)?;
            assert!(inner.item(py)?.is_none());
            Ok(())
        }})
    }}
}}
"#
        ),
    )
    .expect("write selected consumer source");

    let mut command = Command::new(std::env::var("CARGO").unwrap_or_else(|_| "cargo".into()));
    command
        .args(["test", "--offline", "--quiet"])
        .current_dir(&root)
        .env_remove("LD_PRELOAD")
        .env("RUSTUP_AUTO_INSTALL", "0")
        .env("CARGO_INCREMENTAL", "0")
        .env("CARGO_BUILD_JOBS", "2")
        .env("CARGO_PROFILE_DEV_DEBUG", "0")
        .env("CARGO_TARGET_DIR", root.join("target"));
    let output = directory
        .run(&mut command, bounded_consumer::cargo_command_timeout())
        .unwrap_or_else(|error| panic!("bounded selected-property consumer failed: {error}"));
    if !output.status.success() {
        directory.retain();
        panic!(
            "selected nested-property consumer failed; retained {}\nstdout:\n{}\nstderr:\n{}",
            root.display(),
            output.stdout,
            output.stderr,
        );
    }
}

fn run_runtime_consumer(generated: &str, edition: &str, deduplicated: bool) {
    let method_trait = if deduplicated {
        "BaseMethods"
    } else {
        "ShadowsMethods"
    };
    let base_child_call = format!(
        r#"
            let shadows = pkg::Shadows::from_py_any(
                py.import("pkg")?.getattr("Shadows")?.call0()?,
            )?;
            let base_child: __nested_classes::Base::Child::ChildClass =
                pkg::{method_trait}::make_base_child(&shadows, py)?;
"#
    );
    let signatures = ["pub fn from_value", "pub fn echo_alias"]
        .into_iter()
        .map(|needle| {
            let declaration = generated.find(needle).map_or_else(
                || format!("{needle}: not found"),
                |start| {
                    generated[start..]
                        .lines()
                        .take(7)
                        .collect::<Vec<_>>()
                        .join("\n")
                },
            );
            format!("{needle}:\n{declaration}")
        })
        .collect::<Vec<_>>()
        .join("\n");
    let mut directory =
        bounded_consumer::OwnedTempDir::allocate(&format!("nested_classes_{edition}"))
            .expect("allocate bounded nested consumer directory");
    let root = directory.path();
    fs::create_dir(root.join("src")).expect("create generated consumer source directory");
    fs::write(
        root.join("Cargo.toml"),
        format!(
            "[package]\nname = \"nested_classes_consumer\"\nversion = \"0.0.0\"\nedition = \"{edition}\"\n\n[workspace]\n\n[dependencies]\npyo3 = {{ version = \"=0.30.1\", features = [\"auto-initialize\"] }}\n"
        ),
    )
    .expect("write consumer manifest");
    fs::write(
        root.join("src/lib.rs"),
        format!(
            r#"
mod arbitrary_outer {{
{generated}
}}

#[cfg(test)]
mod tests {{
    use super::arbitrary_outer::pkg;
    use super::arbitrary_outer::pkg::__nested_classes;
    use super::arbitrary_outer::pkg::__nested_classes::Outer::Inner::InnerClassMethods;
    use super::arbitrary_outer::pkg::__nested_classes::Outer::Inner::Deep::DeepClassMethods;
    use super::arbitrary_outer::pkg::__nested_classes::Outer::Item::ItemClassMethods;
    use super::arbitrary_outer::pkg::__nested_classes::Base::Child::ChildClassMethods;
    use pyo3::types::PyAnyMethods;

    #[test]
    fn nested_class_methods_use_real_owner_attribute_lookup() -> pyo3::PyResult<()> {{
        pyo3::Python::attach(|py| {{
            pkg::pyo3_embed_python_source_code(py)?;

            // `pkg` is the source module. `Outer` is a class attribute, never a
            // Python module, so this proves owner traversal uses getattr at each step.
            let outer = py.import("pkg")?.getattr("Outer")?;
            assert!(!outer.is_instance_of::<pyo3::types::PyModule>());
            let python_inner = outer.getattr("Inner")?;

            let inner = __nested_classes::Outer::Inner::InnerClass::new(py, 5)?;
            assert!(inner.as_any(py).is_instance(&python_inner)?);
            assert_eq!(inner.value(py)?, 5);
            inner.set_value(py, 8)?;
            assert_eq!(inner.add(py, 4)?, 12);
            assert_eq!(__nested_classes::Outer::Inner::InnerClass::twice(py, 6)?, 12);
            let from_class = __nested_classes::Outer::Inner::InnerClass::from_value(py, 13)?;
            assert_eq!(from_class.value(py)?, 13);

            let peer = __nested_classes::Outer::Inner::InnerClass::new(py, 21)?;
            let echoed = inner.same_local(py, &peer)?;
            assert!(echoed.as_any(py).is_instance(python_inner.as_any())?);
            let echoed = inner.same_qualified(py, &peer)?;
            assert!(echoed.as_any(py).is_instance(python_inner.as_any())?);
            let deep = __nested_classes::Outer::Inner::Deep::DeepClass::new(py, 30)?;
            let python_deep = python_inner.getattr("Deep")?;
            let echoed = inner.same_forward(py, &deep)?;
            assert!(echoed.as_any(py).is_instance(python_deep.as_any())?);

            let echoed = pkg::echo_alias(py, &peer)?;
            assert!(echoed.as_any(py).is_instance(python_inner.as_any())?);

            assert_eq!(deep.increment(py)?, 31);

            let outer_item = __nested_classes::Outer::Item::ItemClass::new(py, "outer")?;
            let other_item = __nested_classes::Other::Item::ItemClass::new(py, 42)?;
            assert_eq!(outer_item.get_label(py)?, "outer");
            assert_eq!(
                __nested_classes::Other::Item::ItemClassMethods::get_number(&other_item, py)?,
                42,
            );

            let base = __nested_classes::Base::Child::ChildClass::new(py, 9)?;
            let base_child = py.import("pkg")?.getattr("Base")?.getattr("Child")?;
            let inherited_child = py
                .import("pkg")?
                .getattr("Inherits")?
                .getattr("Child")?;
            assert!(inherited_child.is(base_child.as_any()));
            let inherited = __nested_classes::Base::Child::ChildClass::from_py_any(
                inherited_child.call1((9,))?,
            )?;
            assert_eq!(base.read(py)?, inherited.read(py)?);
            let shadow = __nested_classes::Shadows::Child::ChildClass::new(py, "shadow")?;
            assert_eq!(
                __nested_classes::Shadows::Child::ChildClassMethods::read(&shadow, py)?,
                "shadow",
            );
            {base_child_call}
            assert!(base_child.as_any(py).is_instance(
                py.import("pkg")?.getattr("Base")?.getattr("Child")?.as_any(),
            )?);

            let alias = py.import("pkg")?.getattr("OuterAlias")?.getattr("Inner")?;
            assert!(python_inner.is(alias.as_any()));
            Ok(())
        }})
    }}
}}
"#
        ),
    )
    .expect("write runtime consumer");

    let mut command = Command::new(std::env::var("CARGO").unwrap_or_else(|_| "cargo".into()));
    command
        .args(["test", "--offline", "--quiet"])
        .current_dir(root)
        .env("CARGO_INCREMENTAL", "0")
        .env("CARGO_BUILD_JOBS", "2")
        .env("CARGO_PROFILE_DEV_DEBUG", "0")
        .env("CARGO_TARGET_DIR", root.join("target"));
    let output = directory
        .run(&mut command, bounded_consumer::cargo_command_timeout())
        .unwrap_or_else(|error| panic!("bounded nested consumer failed: {error}"));
    assert!(
        output.status.success(),
        "edition {edition} nested consumer failed\nstdout:\n{}\nstderr:\n{}\nGenerated signatures:\n{}",
        output.stdout,
        output.stderr,
        signatures
    );
    assert!(
        output.stdout.contains("1 passed"),
        "edition {edition} consumer did not execute the runtime assertion:\n{}",
        output.stdout
    );
}
