//! Class planning for shared builder names and inherited member collisions.

use super::{
    BuilderNames, Class, ImportModeView, InheritedMemberCollision, InheritedMemberPlan, Path,
};
use crate::annotation::AnnotationFacts;
use crate::overload::{CallableOwner, OverloadEmissionGroup};
use crate::syntax::ImportMode;
use crate::{Config, overload};
use std::collections::BTreeSet;

impl BuilderNames {
    pub(crate) fn build(
        cfg: &Config,
        all_classes: &rustc_hash::FxHashMap<Path, &Class>,
        import_mode: &ImportMode,
        annotations: Option<&AnnotationFacts>,
    ) -> Self {
        let mut names = super::super::naming::NameAllocator::default();
        let mut members = BTreeSet::new();
        if cfg.generate_classes {
            let mut classes = all_classes.values().copied().collect::<Vec<_>>();
            classes.sort_unstable_by_key(|class| class.name.to_py());
            for class in classes {
                if super::super::naming::rust_ident(
                    class.name.name(),
                    super::super::naming::SymbolKind::Class,
                )
                .is_none()
                {
                    continue;
                }
                let retained_mode = ImportModeView::from(import_mode);
                let flat_mode = import_mode.with_flat_live_model();
                let mode = if class.uses_dedup_model(&retained_mode) {
                    &retained_mode
                } else {
                    &flat_mode
                };
                let mut scope = class.member_name_allocator(cfg, mode);
                if cfg.generate_functions {
                    for method in &class.methods {
                        method.allocate_names(&mut scope, &mut Vec::new(), mode);
                    }
                }
                members.extend(
                    scope
                        .resolved_members()
                        .into_iter()
                        .map(|(python, rust)| (rust, python)),
                );
                if cfg.generate_properties {
                    for property in &class.properties {
                        property.plan_module_names(&mut scope);
                    }
                }
                if cfg.generate_functions {
                    if let Some(annotations) = annotations {
                        let class_overload_groups = annotations
                            .overload_emission_groups()
                            .iter()
                            .filter(|group| {
                                matches!(
                                    &group.owner,
                                    CallableOwner::Class(owner)
                                        if owner == &class.name.to_py()
                                )
                            });
                        for group in class_overload_groups {
                            for overload in &group.signatures {
                                let ident = overload::allocate_overload_name(
                                    &overload.function,
                                    overload.ordinal,
                                    &mut scope,
                                );
                                members.insert((
                                    ident.to_string(),
                                    overload.function.name.name().as_py().to_owned(),
                                ));
                            }
                        }
                    }
                }
                names.reserve_allocator(&scope);
            }
        }
        let entries = members
            .into_iter()
            .map(|key| {
                let stem = key.0.strip_prefix("r#").unwrap_or(&key.0);
                let entry = names.allocate(&format!("{stem}_builder"));
                (key, entry)
            })
            .collect();
        Self { entries }
    }
}

impl InheritedMemberPlan {
    #[cfg(test)]
    pub(crate) fn build(class: &Class, all_classes: &rustc_hash::FxHashMap<Path, &Class>) -> Self {
        Self::build_with_overloads(class, all_classes, &[])
    }

    pub(crate) fn build_with_overloads(
        class: &Class,
        all_classes: &rustc_hash::FxHashMap<Path, &Class>,
        overload_groups: &[OverloadEmissionGroup],
    ) -> Self {
        let mut own_names: rustc_hash::FxHashSet<String> = class
            .methods
            .iter()
            .map(|method| method.name.name().as_py().to_owned())
            .chain(
                class
                    .properties
                    .iter()
                    .map(|property| property.name.name().as_py().to_owned()),
            )
            .collect();
        own_names.extend(overload_member_names(&class.name, overload_groups));
        let mut indices = rustc_hash::FxHashMap::default();
        let mut collisions: Vec<InheritedMemberCollision> = Vec::new();
        for base in &class.base_classes {
            let Some(ancestor) = all_classes.get(base) else {
                continue;
            };
            let mut base_names: Vec<String> = ancestor
                .methods
                .iter()
                .map(|method| method.name.name().as_py().to_owned())
                .chain(
                    ancestor
                        .properties
                        .iter()
                        .map(|property| property.name.name().as_py().to_owned()),
                )
                .collect();
            let mut known_names: rustc_hash::FxHashSet<String> =
                base_names.iter().cloned().collect();
            base_names.extend(
                overload_member_names(&ancestor.name, overload_groups)
                    .filter(|name| known_names.insert(name.clone())),
            );
            for name in base_names {
                let index = *indices.entry(name.clone()).or_insert_with(|| {
                    collisions.push(InheritedMemberCollision {
                        name: name.clone(),
                        winner: base.clone(),
                        declarer_count: 0,
                    });
                    collisions.len() - 1
                });
                collisions[index].declarer_count += 1;
            }
        }
        collisions.retain(|entry| entry.declarer_count >= 2 && !own_names.contains(&entry.name));
        let mut winners: rustc_hash::FxHashMap<Path, rustc_hash::FxHashSet<String>> =
            rustc_hash::FxHashMap::default();
        for entry in &collisions {
            winners
                .entry(entry.winner.clone())
                .or_default()
                .insert(entry.name.clone());
        }
        Self {
            collisions,
            winners,
        }
    }
}

fn overload_member_names<'a>(
    owner: &Path,
    groups: &'a [OverloadEmissionGroup],
) -> impl Iterator<Item = String> + 'a {
    let owner = owner.to_py();
    groups.iter().filter_map(move |group| {
        if !matches!(
            &group.owner,
            CallableOwner::Class(group_owner) if group_owner == &owner
        ) {
            return None;
        }
        group
            .path
            .rsplit_once('.')
            .map(|(_, member)| member.to_owned())
    })
}
