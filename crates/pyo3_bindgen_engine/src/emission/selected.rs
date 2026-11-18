//! Candidate-local state for the private selected-emission proof.

use crate::planning::{
    KnownType, KnownTypeAvailability, LocalType, LocalTypes, Path, SelectedTypePolicy,
};
use crate::report::DomainDiagnostic;
use crate::resource::BudgetTracker;
#[cfg(test)]
use crate::resource::meter_trace;
use crate::syntax::Import;
use crate::syntax::naming::SymbolKind;
use crate::syntax::selected::{MemberScope, SelectedMembers};
use rustc_hash::FxHashMap as HashMap;
use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;

/// Snapshot an import's original resolution before selecting emitted declarations.
#[derive(Clone)]
pub(crate) struct PreparedImport {
    pub(crate) import: Import,
    pub(crate) resolved_python_origin: Path,
    pub(crate) emitted_origin: Path,
    pub(crate) alias: syn::Ident,
    pub(crate) kind: SymbolKind,
}

pub(crate) struct PreparedModule {
    pub(crate) imports: Vec<PreparedImport>,
    pub(crate) import_diagnostics: Vec<DomainDiagnostic>,
    pub(crate) local_types: LocalTypes,
}

/// The source catalog and naming inputs remain complete; only emission is selected.
pub(crate) struct SelectedEmission {
    pub(crate) members: SelectedMembers,
    catalog: BTreeMap<Path, KnownType>,
    policy: SelectedTypePolicy,
    retained_types: Rc<BTreeSet<Path>>,
    modules: RefCell<HashMap<Path, Rc<PreparedModule>>>,
    accounting: Option<Rc<SelectionAccounting>>,
}

/// Independently bound persistent selected-emission caches. A tracker clone preserves the
/// original terminal start time and peak-RSS baseline; it never starts another operation.
pub(crate) struct SelectionAccounting {
    budget: BudgetTracker,
    nodes: Cell<usize>,
    visits: Cell<usize>,
}

impl SelectionAccounting {
    pub(crate) fn charge(&self, amount: usize) -> crate::Result<()> {
        use crate::resource::{ResourceKind, ResourcePhase};
        #[cfg(test)]
        meter_trace::record(|| format!("accounting.charge {amount}"));
        let next = (self.nodes.get() as u128).saturating_add(amount as u128);
        self.budget.check_whole_resource(
            ResourceKind::ModelNodes,
            ResourcePhase::Emission,
            next,
        )?;
        self.nodes.set(usize::try_from(next).map_err(|_| {
            crate::PyBindgenError::CodegenError("selection cache accounting overflow".into())
        })?);
        self.visits.set(self.visits.get().saturating_add(1));
        if self.visits.get() % 128 == 0 || self.visits.get() == 1 {
            self.budget.checkpoint_wall(ResourcePhase::Emission)?;
            self.budget
                .checkpoint_peak_rss_delta(ResourcePhase::Emission)?;
        }
        Ok(())
    }
}

impl SelectedEmission {
    pub(crate) fn new(
        retained: BTreeSet<Path>,
        catalog: BTreeMap<Path, KnownType>,
        policy: SelectedTypePolicy,
    ) -> Self {
        Self {
            retained_types: Rc::new(retained.clone()),
            members: SelectedMembers::new(retained),
            catalog,
            policy,
            modules: RefCell::default(),
            accounting: None,
        }
    }

    pub(crate) fn with_budget(mut self, budget: &BudgetTracker) -> Self {
        let accounting = Rc::new(SelectionAccounting {
            budget: budget.clone(),
            nodes: Cell::new(0),
            visits: Cell::new(0),
        });
        self.members = self.members.with_accounting(accounting.clone());
        self.accounting = Some(accounting);
        self
    }

    pub(crate) fn charge(&self, amount: usize) -> crate::Result<()> {
        if let Some(accounting) = &self.accounting {
            accounting.charge(amount)?;
        }
        Ok(())
    }

    pub(crate) fn with_member_scopes(mut self, scopes: BTreeMap<Path, MemberScope>) -> Self {
        self.members = self.members.with_scopes(scopes);
        self
    }

    pub(crate) fn update_retained(&self, retained: BTreeSet<Path>) -> crate::Result<()> {
        // Include discovers additional structures while its enabled type decisions stay
        // fixed. Dynamic follows no type edges: mandatory closure must already contain
        // every retained canonical type before preparing any member.
        if self.policy == SelectedTypePolicy::Dynamic {
            for known in self.catalog.values() {
                if self.retained_types.contains(known.definition.as_ref())
                    != retained.contains(known.definition.as_ref())
                {
                    return Err(crate::PyBindgenError::CodegenError(
                        "dynamic selection changed canonical type availability after preparation"
                            .to_owned(),
                    ));
                }
            }
        }
        self.members.update_retained(retained);
        Ok(())
    }

    pub(crate) fn module(&self, path: &Path) -> Option<Rc<PreparedModule>> {
        self.modules.borrow().get(path).cloned()
    }

    pub(crate) fn remember_module(&self, path: Path, module: PreparedModule) {
        self.modules.borrow_mut().insert(path, Rc::new(module));
    }

    pub(crate) fn complete_namespace(
        &self,
        module: &Path,
        local: &HashMap<Path, LocalType>,
        global: &HashMap<Path, LocalType>,
        types: LocalTypes,
    ) -> crate::Result<LocalTypes> {
        fn preserve_emitted(
            selected: &SelectedEmission,
            known: &mut HashMap<Path, KnownType>,
            emitted: &HashMap<Path, LocalType>,
        ) -> crate::Result<()> {
            for (lookup, emitted) in emitted {
                selected.charge(1)?;
                let Some(definition) = &emitted.definition else {
                    continue;
                };
                known.entry(lookup.clone()).or_insert_with(|| KnownType {
                    definition: definition.clone(),
                    via_export: emitted.via_export.clone(),
                    is_enum: emitted.is_enum,
                    emitted: Some(emitted.clone()),
                    availability: KnownTypeAvailability::Enabled,
                });
            }
            Ok(())
        }
        let canonical_enum_identity = types.enum_alias_identity();
        let observed = |spec: &KnownType, emitted: Option<&LocalType>| {
            let mut known = spec.clone();
            // A disabled export does not disable its already-resolved canonical type.
            // Enum identity resolves to the canonical owner even when the authored spelling
            // came through an imported alias. Keep its bound spelling in enum-reference
            // evidence, but do not require a Rust re-export for the emitted type.
            let canonical = global.get(spec.definition.as_ref());
            let emitted = if canonical_enum_identity && spec.is_enum {
                canonical.or(emitted)
            } else {
                emitted.or(canonical)
            };
            if let Some(emitted) = emitted {
                debug_assert_eq!(
                    emitted.definition.as_deref(),
                    Some(spec.definition.as_ref()),
                    "emitted type definition must match known type definition"
                );
                known.is_enum = emitted.is_enum;
                known.via_export.clone_from(&emitted.via_export);
                known.emitted = Some(emitted.clone());
            }
            known
        };
        let mut known_global = HashMap::default();
        let mut known_local = HashMap::default();
        for (lookup, spec) in &self.catalog {
            self.charge(1)?;
            known_global.insert(lookup.clone(), observed(spec, global.get(lookup)));
            if lookup.parent().as_ref() == Some(module) {
                self.charge(1)?;
                let short = Path::from(lookup.name().clone());
                let observation = observed(spec, local.get(&short));
                known_local.insert(short, observation);
            }
            // Imported module descendants have both an unqualified alias spelling and
            // a qualified local spelling. Direct submodule declarations do not.
            if spec
                .via_export
                .as_ref()
                .is_some_and(|export| export.parent().as_ref() == Some(module))
            {
                self.charge(2)?;
                let short = Path::from(&lookup[module.len()..]);
                known_local.insert(short.clone(), observed(spec, local.get(&short)));
                known_local.insert(lookup.clone(), observed(spec, local.get(lookup)));
            }
        }
        preserve_emitted(self, &mut known_local, local)?;
        preserve_emitted(self, &mut known_global, global)?;
        Ok(types.with_selection(
            known_local,
            known_global,
            self.policy,
            self.retained_types.clone(),
        ))
    }
}

#[cfg(test)]
mod accounting_tests {
    use super::*;
    use crate::resource::BudgetTracker;
    use std::time::Duration;

    #[test]
    fn selected_namespace_growth_has_an_inclusive_independent_limit() {
        for maximum in [1, 2] {
            let path = Path::from_py("cache.Item");
            let selected = SelectedEmission::new(
                BTreeSet::new(),
                BTreeMap::from([(
                    path.clone(),
                    KnownType {
                        definition: Rc::new(path),
                        via_export: None,
                        is_enum: false,
                        emitted: None,
                        availability: KnownTypeAvailability::Enabled,
                    },
                )]),
                SelectedTypePolicy::Dynamic,
            )
            .with_budget(&BudgetTracker::new(crate::GenerationBudget {
                max_model_nodes: maximum,
                ..crate::GenerationBudget::default()
            }));
            let result = selected.complete_namespace(
                &Path::from_py("cache"),
                &HashMap::default(),
                &HashMap::default(),
                LocalTypes::default(),
            );
            if maximum == 1 {
                assert!(matches!(result,
                    Err(crate::PyBindgenError::ResourceLimitExceeded(error))
                    if error.kind == crate::ResourceKind::ModelNodes
                        && error.phase == crate::ResourcePhase::Emission
                        && error.observed == 2 && error.limit == 1
                ));
            } else {
                assert!(result.is_ok());
            }
        }
    }

    #[test]
    fn selected_cache_snapshot_keeps_the_terminal_wall_budget() {
        let selected = SelectedEmission::new(
            BTreeSet::new(),
            BTreeMap::new(),
            SelectedTypePolicy::Dynamic,
        )
        .with_budget(&BudgetTracker::new(crate::GenerationBudget {
            max_wall_time: Duration::ZERO,
            ..crate::GenerationBudget::default()
        }));
        assert!(matches!(selected.charge(1),
            Err(crate::PyBindgenError::ResourceLimitExceeded(error))
            if error.kind == crate::ResourceKind::WallTime
                && error.phase == crate::ResourcePhase::Emission
        ));
    }
}
