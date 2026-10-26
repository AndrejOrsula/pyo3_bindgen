#![allow(clippy::unwrap_used)]
use pyo3_bindgen_engine::analysis::{AnalyzedArtifact, RustScope};
use quote::ToTokens;
use std::collections::BTreeMap;

type Key = (String, String, String, Option<String>);

// prettyplease can add tuple trailing commas to the final artifact. Compare syntax
// after formatting the same type context, without weakening names or nested types.
fn canonical_type(value: &str) -> String {
    let typ: syn::Type = syn::parse_str(value)
        .unwrap_or_else(|error| panic!("failed to parse emitted Rust type `{value}`: {error}"));
    prettyplease::unparse(&syn::parse_quote!(type Binding = #typ;))
}

fn signature(
    slots: &mut BTreeMap<Key, String>,
    module: &str,
    scope: &str,
    signature: &syn::Signature,
) {
    let syn::ReturnType::Type(_, typ) = &signature.output else {
        return;
    };
    let syn::Type::Path(path) = typ.as_ref() else {
        return;
    };
    let Some(result) = path
        .path
        .segments
        .last()
        .filter(|segment| segment.ident == "PyResult")
    else {
        return;
    };
    let syn::PathArguments::AngleBracketed(arguments) = &result.arguments else {
        panic!(
            "generated `{}` has non-generic PyResult return type",
            signature.ident
        );
    };
    let Some(syn::GenericArgument::Type(result)) = arguments.args.first() else {
        panic!("generated `{}` has no PyResult value type", signature.ident);
    };
    let key = |parameter| {
        (
            module.to_owned(),
            scope.to_owned(),
            signature.ident.to_string(),
            parameter,
        )
    };
    let return_key = key(None);
    let return_key_description = format!("{return_key:?}");
    assert!(
        slots
            .insert(return_key, result.to_token_stream().to_string())
            .is_none(),
        "duplicate generated return slot {return_key_description}"
    );
    for parameter in &signature.inputs {
        let syn::FnArg::Typed(parameter) = parameter else {
            continue;
        };
        let syn::Pat::Ident(name) = parameter.pat.as_ref() else {
            panic!(
                "generated `{}` has unsupported parameter pattern `{}`",
                signature.ident,
                parameter.pat.to_token_stream()
            );
        };
        if name.ident != "py" {
            let parameter_key = key(Some(name.ident.to_string()));
            let parameter_key_description = format!("{parameter_key:?}");
            assert!(
                slots
                    .insert(parameter_key, parameter.ty.to_token_stream().to_string())
                    .is_none(),
                "duplicate generated parameter slot {parameter_key_description}"
            );
        }
    }
}

fn uses(
    tree: &syn::UseTree,
    module: &[String],
    prefix: &[String],
    exports: &mut Vec<(String, String)>,
) {
    match tree {
        syn::UseTree::Path(path) => {
            let mut prefix = prefix.to_vec();
            prefix.push(path.ident.to_string());
            uses(&path.tree, module, &prefix, exports);
        }
        syn::UseTree::Group(group) => {
            for item in &group.items {
                uses(item, module, prefix, exports);
            }
        }
        syn::UseTree::Name(_) | syn::UseTree::Rename(_) => {
            let (name, alias) = match tree {
                syn::UseTree::Name(name) => (&name.ident, &name.ident),
                syn::UseTree::Rename(name) => (&name.ident, &name.rename),
                _ => unreachable!(),
            };
            let mut origin = module.to_vec();
            for segment in prefix.iter().cloned().chain([name.to_string()]) {
                match segment.as_str() {
                    "self" => {}
                    "super" => {
                        origin
                            .pop()
                            .expect("super import must have a parent module");
                    }
                    "crate" => origin.clear(),
                    _ => origin.push(segment),
                }
            }
            let mut target = module.to_vec();
            target.push(alias.to_string());
            exports.push((origin.join("::"), target.join("::")));
        }
        syn::UseTree::Glob(_) => panic!("fixture exports must be explicit"),
    }
}

fn walk(
    items: &[syn::Item],
    module: &[String],
    slots: &mut BTreeMap<Key, String>,
    exports: &mut Vec<(String, String)>,
) {
    let path = module.join("::");
    for item in items {
        match item {
            syn::Item::Mod(item) => {
                if let Some((_, items)) = &item.content {
                    let mut nested = module.to_vec();
                    nested.push(item.ident.to_string());
                    walk(items, &nested, slots, exports);
                }
            }
            syn::Item::Fn(item) => signature(slots, &path, "module", &item.sig),
            syn::Item::Trait(item) => {
                for member in &item.items {
                    if let syn::TraitItem::Fn(member) = member {
                        signature(slots, &path, &format!("trait:{}", item.ident), &member.sig);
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
                        signature(slots, &path, &scope, &member.sig);
                    }
                }
            }
            syn::Item::Type(item) if matches!(item.vis, syn::Visibility::Public(_)) => {
                let alias_key = (path.clone(), "alias".into(), item.ident.to_string(), None);
                let alias_key_description = format!("{alias_key:?}");
                assert!(
                    slots
                        .insert(alias_key, item.ty.to_token_stream().to_string())
                        .is_none(),
                    "duplicate generated type alias slot {alias_key_description}"
                );
            }
            syn::Item::Use(item) if matches!(item.vis, syn::Visibility::Public(_)) => {
                uses(&item.tree, module, &[], exports);
            }
            _ => {}
        }
    }
}

/// Independent syntax inventory, including a reverse coverage check for these fixtures.
pub fn assert_matches(analyzed: &AnalyzedArtifact) {
    let syntax = syn::parse_file(analyzed.generated().artifact.contents())
        .expect("analyzed generated artifact should contain valid Rust syntax");
    let mut slots = BTreeMap::new();
    let mut exports = Vec::new();
    walk(&syntax.items, &[], &mut slots, &mut exports);
    let mut nodes = analyzed.analysis().positions().len() + analyzed.analysis().exports().len();
    for position in analyzed.analysis().positions() {
        for mapping in position.mappings() {
            nodes += 1 + mapping.components().len() + mapping.locations().len();
            for location in mapping.locations() {
                let scope = match location.scope() {
                    RustScope::Module => "module".into(),
                    RustScope::TypeAlias => "alias".into(),
                    RustScope::Inherent { class, .. } => format!("inherent:{class}"),
                    RustScope::Trait { name } => format!("trait:{name}"),
                    RustScope::TraitImplementation { class, trait_name } => {
                        format!("impl:{class}:{trait_name}")
                    }
                    other => panic!("unknown scope {other:?}"),
                };
                let key = (
                    mapping.rust_module().to_owned(),
                    scope,
                    location.member().to_owned(),
                    location.parameter().map(str::to_owned),
                );
                assert_eq!(
                    slots.remove(&key).as_deref().map(canonical_type),
                    Some(canonical_type(mapping.emitted_type())),
                    "missing/duplicate/wrong location {key:?}"
                );
            }
        }
    }
    // These named support conversions have no source annotation position. Source
    // fixtures deliberately use different names; everything else must be explained.
    slots.retain(|(_, _, name, _), _| {
        !matches!(
            name.as_str(),
            "from_py_name"
                | "from_py_any"
                | "into_py_any"
                | "extract"
                | "try_downcast"
                | "downcast"
                | "__pyo3_bindgen_resolve_py_type"
                | "pyo3_embed_python_source_code"
        )
    });
    assert!(slots.is_empty(), "unexplained source positions: {slots:#?}");
    assert_eq!(analyzed.analysis().model_nodes(), nodes);
    exports.sort();
    let mut observed = analyzed
        .analysis()
        .exports()
        .iter()
        .map(|edge| (edge.origin().to_owned(), edge.target().to_owned()))
        .collect::<Vec<_>>();
    observed.sort();
    assert_eq!(observed, exports);
}
