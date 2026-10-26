use super::*;
use crate::syntax::common::function_definition::ExportKind;
use quote::ToTokens;

#[test]
fn parser_branch_facts_distinguish_any_from_dynamic_protocols() {
    use crate::annotation::{AnnotationObservation, CallableKind, ParseCause};
    let schema: SchemaIr = serde_json::from_str(r#"{"modules":[{"name":"branches","is_package":false,"functions":[
        {"name":"branches.any","kind":"Function","return_type":"Any"},
        {"name":"branches.sequence","kind":"Function","return_type":"Sequence[int]"},
        {"name":"branches.nested","kind":"Function","return_type":"tuple[list[Any], Callable[[int], str], Iterable[int], Iterator[int], Mapping, property]"},
        {"name":"branches.ignored","kind":"Function","params":[{"name":"args","kind":"VarPositional","annotation":"Any"}]}
    ]}]}"#).unwrap();
    let emitted = Codegen::new(Config::default())
        .modules_from_ir(schema)
        .unwrap()
        .generate_with_report_unemitted(EmissionPolicy::new(TokenStreamMetadata::Omitted), None)
        .unwrap();
    let observed = |name: &str| {
        let AnnotationObservation::Declared { parse_facts, .. } = &emitted
            .decisions
            .annotations
            .callable(&format!("branches.{name}"), CallableKind::Function)
            .return_annotation
        else {
            panic!("expected a declared return annotation")
        };
        *parse_facts
    };
    assert!(observed("any").contains(ParseCause::ExplicitAny));
    assert!(!observed("sequence").contains(ParseCause::ExplicitAny));
    assert!(observed("sequence").contains(ParseCause::Sequence));
    for cause in [
        ParseCause::ExplicitAny,
        ParseCause::Callable,
        ParseCause::Iterable,
        ParseCause::Iterator,
        ParseCause::Mapping,
        ParseCause::ForbiddenName,
    ] {
        assert!(observed("nested").contains(cause), "missing {cause:?}");
    }
    let ignored = emitted
        .decisions
        .annotations
        .callable("branches.ignored", CallableKind::Function);
    let AnnotationObservation::Declared { parse_facts, .. } = &ignored.parameters[0].annotation
    else {
        panic!("IR retains the uninspected variadic spelling")
    };
    assert_eq!(*parse_facts, crate::annotation::ParseFacts::default());
}

#[test]
fn parser_branch_facts_follow_live_runtime_accessors_and_class_fields() {
    use crate::annotation::{
        AnnotationObservation, AnnotationOutcome, CallableKind, ParseCause, ParseFacts,
    };
    let source = indoc::indoc! {r#"
        import typing
        from typing import Any, Sequence
        def runtime(value: typing.Tuple[typing.Any, typing.Sequence[int]]) -> typing.Any:
            return value
        def malformed(value: "tuple[Any, dict[int]]") -> "tuple[Any, dict[int]]":
            return value
        class Fields:
            value: "Any"
            broken: "tuple[Any, dict[int]]"
            class_only: "typing.ClassVar[Any]"
            @property
            def item(self) -> "Any": return 1
            @item.setter
            def item(self, value: "Sequence[int]") -> None: pass
    "#};
    let codegen = Codegen::new(Config {
        generate_dependencies: false,
        traverse_submodules: false,
        ..Config::default()
    })
    .module_from_str(source, "parse_branches_live")
    .unwrap();
    let facts = &codegen.annotation_facts;
    let declared = |annotation: &AnnotationObservation| {
        let AnnotationObservation::Declared {
            outcome,
            parse_facts,
            ..
        } = annotation
        else {
            panic!("expected declared annotation: {annotation:?}")
        };
        (*outcome, *parse_facts)
    };
    let runtime = facts.callable("parse_branches_live.runtime", CallableKind::Function);
    let parameter = declared(&runtime.parameters[0].annotation).1;
    assert!(parameter.contains(ParseCause::ExplicitAny));
    assert!(parameter.contains(ParseCause::Sequence));
    assert!(
        declared(&runtime.return_annotation)
            .1
            .contains(ParseCause::ExplicitAny)
    );
    let accessor = facts.property("parse_branches_live.Fields.item");
    assert!(
        declared(&accessor.getter)
            .1
            .contains(ParseCause::ExplicitAny)
    );
    assert!(declared(&accessor.setter).1.contains(ParseCause::Sequence));
    assert!(
        declared(
            &facts
                .class_field("parse_branches_live.Fields.value")
                .annotation
        )
        .1
        .contains(ParseCause::ExplicitAny)
    );
    let malformed = facts.callable("parse_branches_live.malformed", CallableKind::Function);
    for annotation in [
        &malformed.parameters[0].annotation,
        &malformed.return_annotation,
        &facts
            .class_field("parse_branches_live.Fields.broken")
            .annotation,
    ] {
        assert_eq!(
            declared(annotation),
            (AnnotationOutcome::ParseFailed, ParseFacts::default())
        );
    }
    assert_eq!(
        declared(
            &facts
                .class_field("parse_branches_live.Fields.class_only")
                .annotation
        ),
        (AnnotationOutcome::NotLowered, ParseFacts::default())
    );
}

#[test]
fn parser_branch_facts_honor_live_and_ir_local_name_rewriting() {
    use crate::annotation::{AnnotationObservation, CallableKind, ParseFacts};
    let source = "class Any: pass\nclass Sequence: pass\ndef choose(value: 'Any') -> 'Sequence[int]': return value\n";
    let schema = serde_json::from_str(
        r#"{"modules":[{"name":"parse_shadowed","is_package":false,
        "classes":[{"name":"parse_shadowed.Any"},{"name":"parse_shadowed.Sequence"}],
        "functions":[{"name":"parse_shadowed.choose","kind":"Function",
            "params":[{"name":"value","kind":"PositionalOrKeyword","annotation":"Any"}],
            "return_type":"Sequence[int]"}]}]}"#,
    )
    .unwrap();
    let config = Config {
        generate_dependencies: false,
        traverse_submodules: false,
        ..Config::default()
    };
    for codegen in [
        Codegen::new(config.clone())
            .module_from_str(source, "parse_shadowed")
            .unwrap(),
        Codegen::new(config).modules_from_ir(schema).unwrap(),
    ] {
        let emitted = codegen
            .generate_with_report_unemitted(EmissionPolicy::new(TokenStreamMetadata::Omitted), None)
            .unwrap();
        let callable = emitted
            .decisions
            .annotations
            .callable("parse_shadowed.choose", CallableKind::Function);
        for annotation in [
            &callable.parameters[0].annotation,
            &callable.return_annotation,
        ] {
            let AnnotationObservation::Declared { parse_facts, .. } = annotation else {
                panic!("expected a declared annotation")
            };
            assert_eq!(
                *parse_facts,
                ParseFacts::default(),
                "local types are not typing protocol branches"
            );
        }
        let signature = emitted.decisions.modules[0]
            .signatures
            .iter()
            .find(|member| member.bound_member.to_py() == "parse_shadowed.choose")
            .unwrap();
        assert!(!signature.signature.parameters[0].1.decision.contains_py_any);
    }
}

fn public(visibility: &syn::Visibility) -> bool {
    matches!(visibility, syn::Visibility::Public(_))
}

/// Read explicit Rust exports independently of the emitter's metadata. Each syntactic
/// edge stays finite even when the exported item is a module containing further aliases.
fn exports_from_rust(items: &[syn::Item]) -> Vec<(String, String)> {
    fn resolve(module: &[String], relative: &[String]) -> Vec<String> {
        let mut path = module.to_vec();
        for part in relative {
            match part.as_str() {
                "self" => {}
                "super" => {
                    path.pop().expect("export cannot escape the Rust crate");
                }
                "crate" => path.clear(),
                _ => path.push(part.clone()),
            }
        }
        path
    }
    fn tree(
        item: &syn::UseTree,
        module: &[String],
        prefix: &[String],
        exports: &mut Vec<(String, String)>,
    ) {
        match item {
            syn::UseTree::Path(item) => {
                let mut prefix = prefix.to_vec();
                prefix.push(item.ident.to_string());
                tree(&item.tree, module, &prefix, exports);
            }
            syn::UseTree::Group(item) => {
                for item in &item.items {
                    tree(item, module, prefix, exports);
                }
            }
            syn::UseTree::Name(_) | syn::UseTree::Rename(_) => {
                let (name, alias) = match item {
                    syn::UseTree::Name(item) => (&item.ident, &item.ident),
                    syn::UseTree::Rename(item) => (&item.ident, &item.rename),
                    _ => panic!("the enclosing arm matches only names and renames"),
                };
                let mut relative = prefix.to_vec();
                relative.push(name.to_string());
                let origin = resolve(module, &relative);
                let mut target = module.to_vec();
                target.push(alias.to_string());
                exports.push((origin.join("::"), target.join("::")));
            }
            syn::UseTree::Glob(_) => panic!("fixture must expose explicit exports"),
        }
    }
    fn walk(items: &[syn::Item], module: &[String], exports: &mut Vec<(String, String)>) {
        for item in items {
            match item {
                syn::Item::Mod(item) => {
                    if let Some((_, items)) = &item.content {
                        let mut child = module.to_vec();
                        child.push(item.ident.to_string());
                        walk(items, &child, exports);
                    }
                }
                syn::Item::Use(item) if public(&item.vis) => {
                    assert!(item.leading_colon.is_none());
                    tree(&item.tree, module, &[], exports);
                }
                _ => {}
            }
        }
    }
    let mut exports = Vec::new();
    walk(items, &[], &mut exports);
    exports.sort();
    exports
}

fn type_aliases_from_rust(items: &[syn::Item]) -> Vec<(String, String)> {
    fn walk(items: &[syn::Item], module: &str, aliases: &mut Vec<(String, String)>) {
        for item in items {
            match item {
                syn::Item::Mod(item) => {
                    if let Some((_, items)) = &item.content {
                        let path = if module.is_empty() {
                            item.ident.to_string()
                        } else {
                            format!("{module}::{}", item.ident)
                        };
                        walk(items, &path, aliases);
                    }
                }
                syn::Item::Type(item) if public(&item.vis) => aliases.push((
                    format!("{module}::{}", item.ident),
                    item.ty.to_token_stream().to_string(),
                )),
                _ => {}
            }
        }
    }
    let mut aliases = Vec::new();
    walk(items, "", &mut aliases);
    aliases.sort();
    aliases
}

#[test]
fn selected_inventory_matches_type_aliases_and_all_explicit_exports() {
    let schema: SchemaIr = serde_json::from_str(
        r#"{"modules":[{"name":"edges","is_package":false,
            "type_vars":["edges.T","edges.type"],
            "classes":[{"name":"edges.prelude"}],
            "functions":[{"name":"edges.answer","kind":"Function","return_type":"int"}],
            "imports":[
                {"origin":"edges.child.Widget","target":"edges.Renamed"},
                {"origin":"edges.Renamed","target":"edges.Twice"},
                {"origin":"edges.answer","target":"edges.gen"}
            ],
            "prelude":["T","type","answer","Renamed","Twice","gen","child","prelude"],
            "submodules":[{"name":"edges.child","is_package":false,
                "classes":[{"name":"edges.child.Widget"}],
                "prelude":["Widget"]
            }]
        }]}"#,
    )
    .unwrap();
    for (imports, preludes, type_vars) in [
        (true, true, true),
        (false, true, true),
        (true, false, true),
        (true, true, false),
        (false, false, false),
    ] {
        // IR rejects an explicitly requested prelude target disabled by configuration.
        // Keep each successful fixture's requested surface consistent with its flags.
        let mut selected_schema = schema.clone();
        selected_schema.modules[0].prelude.retain(|name| {
            (imports || !matches!(name.as_str(), "Renamed" | "Twice" | "gen"))
                && (type_vars || !matches!(name.as_str(), "T" | "type"))
        });
        let emitted = Codegen::new(Config {
            generate_imports: imports,
            generate_preludes: preludes,
            generate_type_vars: type_vars,
            ..Config::default()
        })
        .modules_from_ir(selected_schema)
        .unwrap()
        .generate_with_report_unemitted(EmissionPolicy::new(TokenStreamMetadata::Omitted), None)
        .unwrap();
        let syntax = syn::parse2::<syn::File>(emitted.generated.tokens.clone()).unwrap();
        let mut exports = emitted
            .decisions
            .modules
            .iter()
            .flat_map(|module| &module.exports)
            .map(|export| {
                assert!(match export.kind {
                    ExportKind::Import => imports,
                    ExportKind::Prelude => preludes,
                });
                (export.origin.to_rs(), export.target.to_rs())
            })
            .collect::<Vec<_>>();
        exports.sort();
        assert_eq!(exports, exports_from_rust(&syntax.items));
        let mut aliases = emitted
            .decisions
            .modules
            .iter()
            .flat_map(|module| {
                module.type_aliases.iter().map(|alias| {
                    assert!(type_vars);
                    assert!(matches!(
                        alias.member.to_py().as_str(),
                        "edges.T" | "edges.type"
                    ));
                    (
                        format!("{}::{}", module.module.to_rs(), alias.ident),
                        alias.rust_type.to_string(),
                    )
                })
            })
            .collect::<Vec<_>>();
        aliases.sort();
        assert_eq!(aliases, type_aliases_from_rust(&syntax.items));
        assert_eq!(aliases.len(), if type_vars { 2 } else { 0 });
        if preludes {
            assert!(
                exports.contains(&("edges::prelude".into(), "edges::prelude1::prelude".into()))
            );
        }
        if imports {
            assert!(exports.contains(&("edges::answer".into(), "edges::r#gen".into())));
            assert!(exports.contains(&("edges::child::Widget".into(), "edges::Twice".into())));
        }
    }
    let error = Codegen::new(Config {
        generate_imports: false,
        ..Config::default()
    })
    .modules_from_ir(schema)
    .unwrap()
    .generate_with_report_unemitted(EmissionPolicy::new(TokenStreamMetadata::Omitted), None)
    .err()
    .expect("disabled explicit IR prelude targets must still fail");
    assert!(
        error
            .to_string()
            .contains("disabled by generation configuration")
    );
}

#[test]
fn ir_declarations_remain_known_when_type_output_is_disabled() {
    use crate::annotation::TypeDeclarationKind::{Nominal, TypeVariable};
    let schema = serde_json::from_str(
        r#"{"modules":[{"name":"known","is_package":false,
            "classes":[{"name":"known.Widget"}],
            "enums":[{"name":"known.Mode","kind":"Enum",
                "variants":[{"py_name":"VALUE","value_repr":"1"}]}],
            "type_vars":["known.T"],
            "functions":[{"name":"known.choose","kind":"Function",
                "params":[{"name":"mode","kind":"PositionalOnly","annotation":"known.Mode"}],
                "return_type":"known.Widget"}]
        }]}"#,
    )
    .unwrap();
    let emitted = Codegen::new(Config {
        generate_classes: false,
        generate_enums: false,
        generate_type_vars: false,
        ..Config::default()
    })
    .modules_from_ir(schema)
    .unwrap()
    .generate_with_report_unemitted(EmissionPolicy::new(TokenStreamMetadata::Omitted), None)
    .unwrap();
    for (name, kind) in [("Widget", Nominal), ("Mode", Nominal), ("T", TypeVariable)] {
        let path = format!("known.{name}");
        let declaration = emitted.decisions.annotations.type_declaration(&path);
        assert_eq!(declaration.kind, kind);
        assert_eq!(declaration.source_member, path);
    }
    assert!(emitted.decisions.modules[0].type_aliases.is_empty());
    let member = &emitted.decisions.modules[0].signatures[0].signature;
    assert!(member.parameters[0].1.decision.contains_py_any);
    let crate::syntax::common::function_definition::SignatureResult::Lowered(result) =
        &member.result
    else {
        panic!("ordinary function must have a lowered result")
    };
    assert!(result.decision.contains_py_any);
}

#[test]
fn live_declarations_distinguish_protocol_aliases_and_disabled_types() {
    use crate::annotation::TypeDeclarationKind::{Nominal, NonRuntimeProtocol, TypeVariable};
    let codegen = Codegen::new(Config {
        generate_classes: false,
        generate_enums: false,
        generate_type_vars: false,
        traverse_submodules: false,
        generate_dependencies: false,
        ..Config::default()
    })
    .module_from_str(
        indoc::indoc! {r#"
            import enum as _enum
            import typing as _typing
            class Widget:
                pass
            class Mode(_enum.Enum):
                VALUE = 1
            T = _typing.TypeVar("T")
            class Protocol(_typing.Protocol):
                def method(self) -> int:
                    ...
        "#},
        "known_live",
    )
    .unwrap();
    for (name, kind) in [
        ("Widget", Nominal),
        ("Mode", Nominal),
        ("T", TypeVariable),
        ("Protocol", NonRuntimeProtocol),
    ] {
        let path = format!("known_live.{name}");
        let declaration = codegen.annotation_facts.type_declaration(&path);
        assert_eq!(declaration.kind, kind);
        assert_eq!(declaration.source_member, path);
    }
    let emitted = codegen
        .generate_with_report_unemitted(EmissionPolicy::new(TokenStreamMetadata::Omitted), None)
        .unwrap();
    assert!(emitted.decisions.modules[0].type_aliases.is_empty());
    assert!(emitted.decisions.modules[0].signatures.is_empty());
}
