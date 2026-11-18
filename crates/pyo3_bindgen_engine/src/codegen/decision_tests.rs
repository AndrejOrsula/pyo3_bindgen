use super::*;
use crate::annotation;
use crate::annotation::CallableKey;
use crate::emission::EmittedBindings;
use crate::schema::{FunctionKindIr, MethodKindIr};
use crate::syntax::common::function_definition::{MemberKind, MemberLocation, SignatureResult};
use quote::{ToTokens, quote};
use std::collections::{BTreeMap, BTreeSet};

fn config() -> Config {
    Config {
        generate_dependencies: false,
        traverse_submodules: false,
        ..Config::default()
    }
}

#[test]
fn analysis_identity_includes_observations_excluded_from_legacy_hashes() {
    use crate::annotation::{AnnotationObservation, CallableKind};
    let codegen = Codegen::new(config())
        .module_from_str("def f(value): return value\n", "analysis_fact_identity")
        .unwrap();
    let mut changed = codegen.clone();
    let mut observations = changed
        .annotation_facts
        .callable("analysis_fact_identity.f", CallableKind::Function)
        .clone();
    observations.return_annotation = AnnotationObservation::Unreadable;
    changed.annotation_facts.insert(
        CallableKey {
            path: "analysis_fact_identity.f".into(),
            kind: CallableKind::Function,
        },
        observations,
    );
    let original_legacy = codegen.clone().generate_artifact_with_report().unwrap();
    let changed_legacy = changed.clone().generate_artifact_with_report().unwrap();
    assert_eq!(
        original_legacy.report.operation_id,
        changed_legacy.report.operation_id
    );
    assert_eq!(
        original_legacy.artifact.bytes(),
        changed_legacy.artifact.bytes()
    );
    let original_analysis = codegen.generate_artifact_with_analysis().unwrap();
    let changed_analysis = changed.generate_artifact_with_analysis().unwrap();
    assert_ne!(
        original_analysis.analysis().operation_id(),
        changed_analysis.analysis().operation_id()
    );
    assert_eq!(
        original_analysis.generated().artifact.bytes(),
        changed_analysis.generated().artifact.bytes()
    );
}

fn emit(codegen: Codegen) -> EmittedBindings {
    codegen
        .generate_with_report_unemitted(EmissionPolicy::new(TokenStreamMetadata::Omitted), None)
        .unwrap()
}

type SignatureShape = (Vec<(String, String)>, String);

/// Inspect Rust syntax independently of the metadata collector. Synthetic helpers may
/// exist too, but every retained location must point to a real signature, exactly once.
pub(super) fn assert_emitted_positions(emitted: &EmittedBindings) {
    fn shape(signature: &syn::Signature) -> SignatureShape {
        let parameters = signature
            .inputs
            .iter()
            .filter_map(|arg| {
                let syn::FnArg::Typed(arg) = arg else {
                    return None;
                };
                let syn::Pat::Ident(name) = arg.pat.as_ref() else {
                    panic!("unexpected parameter")
                };
                (name.ident != "py")
                    .then(|| (name.ident.to_string(), arg.ty.to_token_stream().to_string()))
            })
            .collect();
        let syn::ReturnType::Type(_, result) = &signature.output else {
            return (parameters, String::new());
        };
        let syn::Type::Path(result) = result.as_ref() else {
            return (parameters, String::new());
        };
        let result = result
            .path
            .segments
            .last()
            .expect("a parsed type path has a segment");
        let syn::PathArguments::AngleBracketed(args) = &result.arguments else {
            return (parameters, String::new());
        };
        let Some(syn::GenericArgument::Type(result)) = args.args.first() else {
            return (parameters, String::new());
        };
        (parameters, result.to_token_stream().to_string())
    }
    fn walk(items: &[syn::Item], module: &str, actual: &mut BTreeMap<String, SignatureShape>) {
        for item in items {
            match item {
                syn::Item::Mod(item) => {
                    if let Some((_, items)) = &item.content {
                        let path = if module.is_empty() {
                            item.ident.to_string()
                        } else {
                            format!("{module}::{}", item.ident)
                        };
                        walk(items, &path, actual);
                    }
                }
                syn::Item::Fn(item) => {
                    actual.insert(
                        format!("{module}/module/{}", item.sig.ident),
                        shape(&item.sig),
                    );
                }
                syn::Item::Trait(item) => {
                    for member in &item.items {
                        if let syn::TraitItem::Fn(member) = member {
                            actual.insert(
                                format!("{module}/trait:{}/{}", item.ident, member.sig.ident),
                                shape(&member.sig),
                            );
                        }
                    }
                }
                syn::Item::Impl(item) => {
                    let owner = item.self_ty.to_token_stream().to_string();
                    let scope = item.trait_.as_ref().map_or_else(
                        || format!("inherent:{owner}"),
                        |(path, _)| format!("impl:{owner}:{}", path.to_token_stream()),
                    );
                    for member in &item.items {
                        if let syn::ImplItem::Fn(member) = member {
                            actual.insert(
                                format!("{module}/{scope}/{}", member.sig.ident),
                                shape(&member.sig),
                            );
                        }
                    }
                }
                _ => {}
            }
        }
    }
    let file = syn::parse2::<syn::File>(emitted.generated.tokens.clone()).unwrap();
    let mut actual = BTreeMap::new();
    walk(&file.items, "", &mut actual);
    let mut observed = BTreeSet::new();
    for module in &emitted.decisions.modules {
        for member in &module.signatures {
            let signature = &member.signature;
            for (_, parameter) in &signature.parameters {
                assert_eq!(
                    parameter.tokens.to_string(),
                    parameter.decision.borrowed.to_string()
                );
            }
            if let SignatureResult::Lowered(result) = &signature.result {
                assert_eq!(result.tokens.to_string(), result.decision.owned.to_string());
            }
            let expected = (
                signature
                    .parameters
                    .iter()
                    .map(|(name, typ)| (name.to_string(), typ.tokens.to_string()))
                    .collect(),
                match &signature.result {
                    SignatureResult::Lowered(typ) => typ.tokens.to_string(),
                    SignatureResult::Constructor => quote!(Self).to_string(),
                    SignatureResult::Setter => quote!(()).to_string(),
                },
            );
            for location in &member.locations {
                let scope = match location {
                    MemberLocation::Module => "module".into(),
                    MemberLocation::Trait(name) => format!("trait:{name}"),
                    MemberLocation::Inherent { class, .. } => format!("inherent:{class}"),
                    MemberLocation::TraitImplementation { class, trait_ident } => {
                        format!("impl:{class}:{trait_ident}")
                    }
                };
                let key = format!("{}/{scope}/{}", module.module.to_rs(), signature.ident);
                assert!(
                    observed.insert(key.clone()),
                    "duplicate retained location: {key}"
                );
                assert_eq!(
                    actual.get(&key),
                    Some(&expected),
                    "retained decision differs from generated Rust at {key}"
                );
            }
            match signature.kind {
                MemberKind::Callable(kind) => {
                    let facts = emitted
                        .decisions
                        .annotations
                        .callable(&member.bound_member.to_py(), kind);
                    assert_eq!(facts.bindings.len(), signature.parameters.len());
                }
                MemberKind::Getter | MemberKind::Setter => {
                    emitted
                        .decisions
                        .annotations
                        .property(&member.bound_member.to_py());
                }
            }
        }
    }
    assert!(!observed.is_empty());
}

#[test]
fn selected_decisions_match_ir_signatures_and_forwarder_suppression() {
    let schema: SchemaIr = serde_json::from_str(include_str!(
        "../../tests/fixtures/compatibility/schema.json"
    ))
    .unwrap();
    for forwarders in [false, true] {
        let emitted = emit(
            Codegen::new(Config {
                generate_inherent_forwarders: forwarders,
                ..config()
            })
            .modules_from_ir(schema.clone())
            .unwrap(),
        );
        assert_emitted_positions(&emitted);
        let actual_forwarders = emitted
            .decisions
            .modules
            .iter()
            .flat_map(|module| &module.signatures)
            .flat_map(|member| &member.locations)
            .filter(|location| {
                matches!(
                    location,
                    MemberLocation::Inherent {
                        delegate: Some(_),
                        ..
                    }
                )
            })
            .count();
        assert_eq!(actual_forwarders > 0, forwarders);
    }
}

#[test]
fn selected_decisions_keep_inferred_methods_and_omit_disabled_functions() {
    let mut schema: SchemaIr = serde_json::from_str(include_str!(
        "../../tests/fixtures/compatibility/schema.json"
    ))
    .unwrap();
    let mut unknown = schema.modules[0].classes[0].methods[0].clone();
    unknown.name = "compatibility.Base.inferred".into();
    unknown.kind = FunctionKindIr::Method {
        method_type: MethodKindIr::Unknown,
    };
    schema.modules[0].classes[0].methods.push(unknown);
    for functions in [true, false] {
        let emitted = emit(
            Codegen::new(Config {
                generate_functions: functions,
                ..config()
            })
            .modules_from_ir(schema.clone())
            .unwrap(),
        );
        assert_emitted_positions(&emitted);
        let members = emitted
            .decisions
            .modules
            .iter()
            .flat_map(|module| &module.signatures)
            .collect::<Vec<_>>();
        assert_eq!(
            members
                .iter()
                .any(|member| member.bound_member.to_py() == "compatibility.Base.inferred"),
            functions,
            "legacy finalization infers the unknown kind from its self receiver"
        );
        assert_eq!(
            members
                .iter()
                .any(|member| matches!(member.signature.kind, MemberKind::Callable(_))),
            functions
        );
        assert!(
            emitted.decisions.annotations.callable_count() > 0,
            "acquired and emitted counts are distinct"
        );
    }
}

#[test]
fn selected_decisions_use_actual_constructor_callable_property_and_raw_names() {
    let source = "\
from __future__ import annotations
def gen(value: int) -> int: return value
class Example:
    def __init__(self, value: int) -> None: pass
    def new(self) -> int: return 1
    def __call__(self, text: str) -> str: return text
    def call(self) -> int: return 2
    def set_bind(self) -> int: return 3
    @property
    def bind(self) -> str: return 'value'
    @bind.setter
    def bind(self, value: int) -> None: pass
";
    let emitted = emit(
        Codegen::new(Config {
            deduplicate_inherited_members: false,
            ..config()
        })
        .module_from_str(source, "decision_names")
        .unwrap(),
    );
    assert_emitted_positions(&emitted);
    let members = &emitted.decisions.modules[0].signatures;
    let find = |name: &str, kind| {
        members
            .iter()
            .find(|member| member.bound_member.to_py() == name && member.signature.kind == kind)
            .unwrap()
    };
    let method = MemberKind::Callable(annotation::CallableKind::Method);
    let constructor = find("decision_names.Example.__init__", method);
    assert_eq!(constructor.signature.ident, "new1");
    assert!(matches!(
        constructor.signature.result,
        SignatureResult::Constructor
    ));
    assert_eq!(
        find("decision_names.Example.__call__", method)
            .signature
            .ident,
        "call1"
    );
    assert_eq!(
        find("decision_names.Example.bind", MemberKind::Getter)
            .signature
            .ident,
        "get_bind"
    );
    let setter = find("decision_names.Example.bind", MemberKind::Setter);
    assert_eq!(setter.signature.ident, "set_bind1");
    assert_eq!(
        setter.signature.parameters[0].1.tokens.to_string(),
        ":: core :: primitive :: i64"
    );
    assert!(matches!(setter.signature.result, SignatureResult::Setter));
    assert_eq!(
        find(
            "decision_names.gen",
            MemberKind::Callable(annotation::CallableKind::Function)
        )
        .signature
        .ident,
        "r#gen"
    );
}

#[test]
fn selected_decisions_retain_only_emitted_cross_module_diamond_forwarders() {
    let schema: SchemaIr = serde_json::from_str(r#"{"modules":[
        {"name":"left","is_package":false,"classes":[
            {"name":"left.Value"},
            {"name":"left.A","methods":[{"name":"left.A.shared","kind":{"Method":{"method_type":"Instance"}},"params":[{"name":"self","kind":"PositionalOrKeyword"},{"name":"value","kind":"PositionalOrKeyword","annotation":"Value"}],"return_type":"Value"}]}
        ]},
        {"name":"right","is_package":false,"classes":[{"name":"right.B","methods":[{"name":"right.B.shared","kind":{"Method":{"method_type":"Instance"}},"params":[{"name":"self","kind":"PositionalOrKeyword"},{"name":"value","kind":"PositionalOrKeyword","annotation":"str"}],"return_type":"str"}]}]},
        {"name":"leaf","is_package":false,"classes":[{"name":"leaf.C","base_classes":["left.A","right.B"]}]}
    ]}"#).unwrap();
    for forwarders in [false, true] {
        let emitted = emit(
            Codegen::new(Config {
                generate_inherent_forwarders: forwarders,
                ..config()
            })
            .modules_from_ir(schema.clone())
            .unwrap(),
        );
        assert_emitted_positions(&emitted);
        let child = emitted
            .decisions
            .modules
            .iter()
            .find(|module| module.module.to_py() == "leaf")
            .unwrap();
        assert_eq!(
            child.signatures.len(),
            usize::from(forwarders),
            "ancestor validation must not retain un-emitted signatures"
        );
        if forwarders {
            let member = &child.signatures[0];
            assert_eq!(member.bound_member.to_py(), "left.A.shared");
            assert!(
                member.signature.parameters[0]
                    .1
                    .tokens
                    .to_string()
                    .contains("left :: Value")
            );
            assert_eq!(member.locations.len(), 1);
            let MemberLocation::Inherent {
                class,
                delegate: Some(delegate),
            } = &member.locations[0]
            else {
                panic!("expected the winning forwarder")
            };
            assert_eq!(class, "C");
            assert!(delegate.to_string().contains("left :: AMethods"));
        }
    }
}

#[test]
fn selected_decisions_exclude_the_losing_flat_model_and_ancestor_validation_replays() {
    use std::fmt::Write as _;

    let mut methods = String::new();
    for index in 0..40 {
        write!(methods, "    def method_{index}(self, value: int, text: str) -> int:\n        \"\"\"A substantial inherited method used to exercise adaptive normalization.\"\"\"\n        return value\n").unwrap();
    }
    let source = format!("class Base:\n{methods}\nclass Child(Base):\n    pass\n");
    let codegen = Codegen::new(config())
        .module_from_str(&source, "decision_candidates")
        .unwrap();
    let adaptive = emit(codegen.clone());
    assert_eq!(adaptive.selected_model, "deduplicated");
    assert_emitted_positions(&adaptive);
    assert!(
        !adaptive
            .decisions
            .modules
            .iter()
            .flat_map(|module| &module.signatures)
            .any(|member| member.bound_member.to_py() == "decision_candidates.Child.method_0")
    );
    let mut flat = codegen;
    flat.cfg.deduplicate_inherited_members = false;
    let flat = emit(flat);
    assert_emitted_positions(&flat);
    let inherited = flat
        .decisions
        .modules
        .iter()
        .flat_map(|module| &module.signatures)
        .filter(|member| member.bound_member.to_py() == "decision_candidates.Child.method_0")
        .collect::<Vec<_>>();
    assert_eq!(inherited.len(), 1);
    assert_eq!(
        inherited[0].locations.len(),
        2,
        "one declaration and one implementation"
    );
    assert_eq!(
        inherited[0]
            .declaring_class
            .as_ref()
            .map(Path::to_py)
            .as_deref(),
        Some("decision_candidates.Base")
    );
}
