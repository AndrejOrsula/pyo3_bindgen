use super::{
    Class, ClassMemberGenerationPolicy, InheritedMemberCollision, InheritedMemberPlan,
    MEMBER_GENERATION_CALLS,
};
use crate::planning::LocalType;
use crate::syntax::{Ident, ImportMode, ImportModeView, Path, SelectedMembers};
use crate::{
    ClassIr, Config, FunctionIr, FunctionKindIr, MethodKindIr, ModuleIr, ParameterIr,
    ParameterKindIr, SchemaIr,
};
use pyo3::prelude::*;
use pyo3::types::PyType;
use std::cell::Cell;
use std::collections::BTreeSet;
use std::ffi::CString;
use std::iter;
use std::rc::Rc;

#[test]
fn annotation_owner_with_colliding_mro_path_has_unknown_property_rank() {
    Python::initialize();
    Python::attach(|py| {
        let source = CString::new(
            "from typing import ClassVar\nclass Ancestor:\n    @property\n    def value(self) -> int:\n        return 1\n_Hidden = type('Clash', (Ancestor,), {})\n_Hidden.__module__ = __name__\n_Hidden.__qualname__ = 'Clash'\nclass Clash(_Hidden):\n    value: ClassVar[int]\n",
        )
        .expect("fixture source contains no NUL bytes");
        let module = PyModule::from_code(
            py,
            source.as_c_str(),
            pyo3::ffi::c_str!("ambiguous_property_owner.py"),
            pyo3::ffi::c_str!("ambiguous_property_owner"),
        )
        .expect("Python fixture module builds");
        let class = module
            .getattr("Clash")
            .expect("fixture defines Clash")
            .cast_into::<PyType>()
            .expect("Clash is a Python type");
        let annotation_owner = Class::canonical_live_class_path(class.as_any())
            .expect("fixture class has a canonical live path");

        assert_eq!(
            Class::annotation_runtime_order(&class, "value", &annotation_owner),
            None,
            "the duplicated path cannot establish which MRO declaration owns the annotation"
        );
    });
}

fn fixture(method_count: usize) -> ModuleIr {
    let classes = ["A", "B", "C"]
        .into_iter()
        .map(|name| {
            let qualified = format!("forwarder_work.{name}");
            ClassIr {
                name: qualified.clone(),
                base_classes: if name == "C" {
                    vec!["forwarder_work.A".into(), "forwarder_work.B".into()]
                } else {
                    vec![]
                },
                docstring: None,
                methods: if name == "C" {
                    vec![]
                } else {
                    (0..method_count)
                        .map(|index| FunctionIr {
                            name: format!("{qualified}.member_{index}"),
                            kind: FunctionKindIr::Method {
                                method_type: MethodKindIr::Instance,
                            },
                            params: vec![ParameterIr {
                                name: "self".into(),
                                kind: ParameterKindIr::PositionalOrKeyword,
                                annotation: String::new(),
                                has_default: false,
                            }],
                            return_type: if index % 2 == 0 { "int" } else { "str" }.into(),
                            docstring: None,
                        })
                        .collect()
                },
                properties: vec![],
            }
        })
        .collect();
    ModuleIr {
        name: "forwarder_work".into(),
        docstring: None,
        is_package: false,
        classes,
        enums: vec![],
        functions: vec![],
        properties: vec![],
        submodules: vec![],
        prelude: vec![],
        imports: vec![],
        type_vars: vec![],
    }
}

#[test]
fn additional_collisions_do_not_regenerate_winner_members() {
    for method_count in [1, 2, 8] {
        for enabled in [true, false] {
            let codegen = crate::Codegen::new(
                Config::builder()
                    .generate_inherent_forwarders(enabled)
                    .build(),
            )
            .modules_from_ir(SchemaIr {
                modules: vec![fixture(method_count)],
            })
            .expect("forwarder IR fixture is valid");
            MEMBER_GENERATION_CALLS.with(|calls| calls.set(0));
            let generated = codegen
                .generate_with_report()
                .expect("forwarder fixture generation succeeds");
            assert_eq!(
                MEMBER_GENERATION_CALLS.with(Cell::get),
                5,
                "three own-member generations plus two ordered ancestor validations; {method_count} collisions, forwarders={enabled}"
            );
            assert_eq!(
                generated
                    .report
                    .diagnostics
                    .iter()
                    .filter(|diagnostic| diagnostic.code == "class_ambiguous_without_forwarders")
                    .count(),
                if enabled { 0 } else { method_count }
            );
        }
    }
}

#[test]
fn inherited_plan_preserves_reference_scan_order_and_overrides() {
    let mut ir = fixture(3);
    // An own declaration suppresses the inherited name without reordering others.
    let overridden = ir.classes[0].methods[1].clone();
    ir.classes[2].methods.push(FunctionIr {
        name: "forwarder_work.C.member_1".into(),
        ..overridden
    });
    let module = super::super::Module::from_ir(&Config::default(), &ir)
        .expect("forwarder fixture module parses");
    let all_classes = module
        .classes
        .iter()
        .map(|class| (class.name.clone(), class))
        .collect();
    let class = &module.classes[2];
    let plan = InheritedMemberPlan::build(class, &all_classes);
    assert_eq!(
        plan.collisions,
        vec![
            InheritedMemberCollision {
                name: "member_0".into(),
                winner: Path::from_py("forwarder_work.A"),
                declarer_count: 2
            },
            InheritedMemberCollision {
                name: "member_2".into(),
                winner: Path::from_py("forwarder_work.A"),
                declarer_count: 2
            },
        ]
    );

    // Reference implementation of the removed production scan. Include duplicate
    // and missing raw ancestor entries to pin its private-input multiplicity rule.
    let reference = |class: &Class| {
        let mut names = Vec::new();
        let mut declarers: rustc_hash::FxHashMap<String, Vec<Path>> =
            rustc_hash::FxHashMap::default();
        for base in &class.base_classes {
            let Some(ancestor) = all_classes.get(base) else {
                continue;
            };
            let ancestor_member_names = ancestor
                .methods
                .iter()
                .map(|method| method.name.name().as_py())
                .chain(
                    ancestor
                        .properties
                        .iter()
                        .map(|property| property.name.name().as_py()),
                );
            for name in ancestor_member_names {
                declarers
                    .entry(name.to_owned())
                    .or_insert_with(|| {
                        names.push(name.to_owned());
                        Vec::new()
                    })
                    .push(base.clone());
            }
        }
        names
            .into_iter()
            .filter_map(|name| {
                let bases = &declarers[&name];
                let owns = class
                    .methods
                    .iter()
                    .any(|method| method.name.name().as_py() == name)
                    || class
                        .properties
                        .iter()
                        .any(|property| property.name.name().as_py() == name);
                (bases.len() >= 2 && !owns).then(|| InheritedMemberCollision {
                    name,
                    winner: bases[0].clone(),
                    declarer_count: bases.len(),
                })
            })
            .collect::<Vec<_>>()
    };
    for bases in [
        vec!["A", "B"],
        vec!["B", "A"],
        vec!["A", "Missing", "B", "A"],
        vec!["A"],
    ] {
        let mut class = class.clone();
        class.base_classes = bases
            .iter()
            .map(|name| Path::from_py(&format!("forwarder_work.{name}")))
            .collect();
        assert_eq!(
            InheritedMemberPlan::build(&class, &all_classes).collisions,
            reference(&class)
        );
    }
}

#[test]
fn selected_class_reuses_forwarder_signatures_for_final_assembly() {
    let cfg = Config::default();
    let module =
        super::super::Module::from_ir(&cfg, &fixture(3)).expect("forwarder fixture module parses");
    let all_classes = module
        .classes
        .iter()
        .map(|class| (class.name.clone(), class))
        .collect();
    let class = &module.classes[2];
    let plan = InheritedMemberPlan::build(class, &all_classes);
    let global = Rc::new(
        module
            .classes
            .iter()
            .map(|class| {
                (
                    class.name.clone(),
                    LocalType::try_from_path(class.name.clone(), false)
                        .expect("fixture class path is a valid local type"),
                )
            })
            .collect(),
    );
    let local_types = super::super::LocalTypes::from_maps(Rc::clone(&global), global, None);
    let mode = ImportMode::Static(iter::once(module.name.clone()).collect());
    let mode_view = ImportModeView::from(&mode);
    let enum_types = rustc_hash::FxHashSet::default();
    let mut retained = BTreeSet::from([module.name.clone()]);
    for class in &module.classes {
        retained.insert(class.name.clone());
        retained.extend(class.methods.iter().map(|method| method.name.clone()));
        retained.extend(
            class
                .properties
                .iter()
                .map(|property| property.name.clone()),
        );
    }
    // A full class surface includes each inherited lookup address as well as
    // the canonical ancestor members that supply its implementation.
    retained.extend(plan.collisions.iter().map(|collision| {
        class
            .name
            .join(&Path::from(Ident::from_py(&collision.name)))
    }));
    let selected = SelectedMembers::new(retained);

    let mut selected_signatures = Vec::new();
    let selected_first = class
        .generate(
            &cfg,
            &local_types,
            &enum_types,
            &mut Vec::new(),
            &mode_view,
            &all_classes,
            &plan,
            &mut selected_signatures,
            None,
            None,
            Some(&selected),
            None,
            false,
            None,
            false,
        )
        .expect("selected class generation succeeds");
    let selected_second = class
        .generate(
            &cfg,
            &local_types,
            &enum_types,
            &mut Vec::new(),
            &mode_view,
            &all_classes,
            &plan,
            &mut Vec::new(),
            None,
            None,
            Some(&selected),
            None,
            false,
            None,
            false,
        )
        .expect("selected class generation succeeds");
    let legacy = class
        .generate(
            &cfg,
            &local_types,
            &enum_types,
            &mut Vec::new(),
            &mode_view,
            &all_classes,
            &plan,
            &mut Vec::new(),
            None,
            None,
            None,
            None,
            false,
            None,
            false,
        )
        .expect("legacy class generation succeeds");
    assert_eq!(selected_first.to_string(), selected_second.to_string());
    assert_eq!(selected_first.to_string(), legacy.to_string());
}

#[test]
fn validated_signatures_match_legacy_winner_replay() {
    let cfg = Config::default();
    let mut ir = fixture(3);
    let mut unselected = ir.classes[0].methods[0].clone();
    unselected.name = "forwarder_work.A.unique_member".into();
    ir.classes[0].methods.push(unselected);
    let module = super::super::Module::from_ir(&cfg, &ir).expect("forwarder fixture module parses");
    let all_classes = module
        .classes
        .iter()
        .map(|class| (class.name.clone(), class))
        .collect();
    let class = &module.classes[2];
    let plan = InheritedMemberPlan::build(class, &all_classes);
    let global = Rc::new(
        module
            .classes
            .iter()
            .map(|class| {
                (
                    class.name.clone(),
                    LocalType::try_from_path(class.name.clone(), false)
                        .expect("fixture class path is a valid local type"),
                )
            })
            .collect(),
    );
    let local_types = super::super::LocalTypes::from_maps(Rc::clone(&global), global, None);
    let mode = ImportMode::Static(iter::once(module.name.clone()).collect());
    let mode_view = ImportModeView::from(&mode);
    let enum_types = rustc_hash::FxHashSet::default();
    let mut validated = class
        .validate_forwarder_ident_collisions(
            &local_types,
            &enum_types,
            &all_classes,
            &cfg,
            &mode_view,
            &plan,
            ClassMemberGenerationPolicy {
                call_builders: false,
                selected: None,
                explicit_none: false,
                annotations: None,
                async_adapters: false,
            },
        )
        .expect("fixture inherited identities are valid");
    assert_eq!(
        validated.members.len(),
        1,
        "only the selected winner needs retained signatures"
    );
    assert_eq!(
        validated.members[&Path::from_py("forwarder_work.A")].len(),
        3,
        "a winner's unrelated signatures must not be retained"
    );
    let render = |members: &[(String, Vec<super::super::Forwarder>)]| {
        members
            .iter()
            .map(|(name, forwarders)| {
                (
                    name.clone(),
                    forwarders
                        .iter()
                        .map(|forwarder| {
                            let super::super::Forwarder {
                                ident,
                                params,
                                args,
                                return_type,
                                ..
                            } = forwarder;
                            quote::quote! { #ident (#params) (#args) -> #return_type }.to_string()
                        })
                        .collect::<Vec<_>>(),
                )
            })
            .collect::<Vec<_>>()
    };
    for winner in plan.winners.keys() {
        let ancestor = all_classes[winner];
        let scope = local_types.scoped_to(ancestor.name.parent().unwrap_or_default());
        let mut legacy = ancestor
            .generate_members(
                &cfg,
                &scope,
                &mut Vec::new(),
                &mode_view,
                ClassMemberGenerationPolicy {
                    call_builders: false,
                    selected: None,
                    explicit_none: false,
                    annotations: None,
                    async_adapters: false,
                },
            )
            .expect("fixture inherited member generation succeeds");
        legacy.forwarders.retain(|(name, _)| {
            plan.collisions
                .iter()
                .any(|collision| &collision.winner == winner && &collision.name == name)
        });
        assert_eq!(
            render(&validated.members[winner]),
            render(&legacy.forwarders)
        );
    }

    validated.members.clear();
    let error = class
        .inherent_forwarders(
            &quote::format_ident!("C"),
            &quote::format_ident!("CMethods"),
            &[],
            &[],
            &local_types,
            &enum_types,
            &plan,
            &validated,
            None,
            &mut Vec::new(),
            &mut Vec::new(),
        )
        .expect_err("a lost validated winner must not silently erase forwarders");
    assert!(
        error.to_string().contains(
            "no validated signatures for winner 'forwarder_work.A' of class 'forwarder_work.C'"
        ),
        "{error}"
    );
}
