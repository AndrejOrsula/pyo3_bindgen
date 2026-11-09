//! Discovered-child acquisition and projection of retained recovery facts.

use super::SubmoduleParseContext;
use crate::annotation::AnnotationFacts;
use crate::report::DomainDiagnostic;
use crate::selection::acquisition::DescendantScope;
use crate::syntax::{Class, Function, Ident, Import, Module, Path, Property, PyEnum, TypeVar};
use itertools::Itertools;
use pyo3::prelude::*;

fn acquired_binding(
    path: &Path,
    classes: &[Class],
    enums: &[PyEnum],
    type_vars: &[TypeVar],
    functions: &[Function],
    properties: &[Property],
    imports: &[Import],
) -> bool {
    classes.iter().any(|item| item.name == *path)
        || enums.iter().any(|item| item.name == *path)
        || type_vars.iter().any(|item| item.name == *path)
        || functions.iter().any(|item| item.name == *path)
        || properties.iter().any(|item| item.name == *path)
        || imports.iter().any(|item| item.target == *path)
}

impl<'py> SubmoduleParseContext<'_, 'py> {
    pub(super) fn project_discovery_blocks(&mut self) {
        let Self {
            facts,
            discovery_facts,
            classes,
            enums,
            type_vars,
            functions,
            properties,
            imports,
            ..
        } = self;
        if let (Some(discovery), Some(selection)) =
            (discovery_facts.selection(), facts.selection_mut())
        {
            for (path, blocked) in &discovery.blocked {
                if !acquired_binding(
                    path, classes, enums, type_vars, functions, properties, imports,
                ) {
                    selection.record_blocked(
                        path.clone(),
                        blocked.kind,
                        if blocked.descendants {
                            DescendantScope::Subtree
                        } else {
                            DescendantScope::Exact
                        },
                    );
                }
            }
        }
    }

    pub(super) fn project_disabled_submodules(&mut self) {
        let Self {
            facts,
            name,
            submodules_to_process,
            classes,
            enums,
            type_vars,
            functions,
            properties,
            imports,
            ..
        } = self;
        if let Some(selection) = facts.selection_mut() {
            for submodule_name in &*submodules_to_process {
                let path = name.join(&submodule_name.clone().into());
                // A filesystem discovery address is not necessarily the package's
                // current attribute binding. Preserve an already acquired direct
                // binding (or import route) when its spelling also names a child file.
                if acquired_binding(
                    &path, classes, enums, type_vars, functions, properties, imports,
                ) {
                    continue;
                }
                selection.record_blocked(
                    path,
                    crate::selection::acquisition::BlockedKind::Disabled,
                    DescendantScope::Subtree,
                );
            }
        }
    }

    fn acquire_submodule(
        &self,
        submodule_name: &Ident,
        full_submodule_name: &Path,
        full_submodule_name_py: &str,
    ) -> Result<Bound<'py, PyModule>, String> {
        let py = self.module.py();
        let module = self.module;
        match py.import(full_submodule_name_py) {
            Ok(submodule) => Ok(submodule),
            Err(import_error) => {
                let import_error = import_error.to_string();
                match module.getattr(submodule_name.as_py()) {
                    Ok(attr) => attr.cast_into::<PyModule>().map_err(|error| {
                        format!(
                            "could not import submodule '{full_submodule_name}': {import_error}; fallback attribute lookup succeeded but the value was not a module: {error}"
                        )
                    }),
                    Err(getattr_error) => Err(format!(
                        "could not import submodule '{full_submodule_name}': {import_error}; fallback attribute lookup failed: {getattr_error}"
                    )),
                }
            }
        }
    }

    fn acquire_shadowed_submodule(
        &mut self,
        full_submodule_name: &Path,
        full_submodule_name_py: &str,
    ) -> (Result<Module, String>, AnnotationFacts) {
        let cfg = self.cfg;
        let py = self.module.py();
        let facts = &mut *self.facts;
        let options = self.options;
        let enum_observations = &mut *self.enum_observations;
        let remaining_members = &mut *self.remaining_members;
        // Recovery needs only the direct shadowing member. Disabling recursive
        // traversal prevents recording descendant discovery facts for a module
        // that is intentionally not emitted as a module at all.
        let mut recovery_cfg = cfg.clone();
        recovery_cfg.traverse_submodules = false;
        // Only the recovered member becomes part of this module. Retaining
        // other child facts could overwrite an earlier explicit registration.
        let mut recovery_facts = facts.new_scope();
        let recovery = py
            .import(full_submodule_name_py)
            .map_err(|error| {
                format!("could not import shadowed submodule '{full_submodule_name}': {error}")
            })
            .and_then(|module| {
                Module::parse_with_enum_values(
                    &recovery_cfg,
                    &module,
                    &mut recovery_facts,
                    options,
                    enum_observations,
                    remaining_members,
                )
                .map_err(|error| {
                    format!("could not parse shadowed submodule '{full_submodule_name}': {error}")
                })
            });
        (recovery, recovery_facts)
    }

    fn project_shadowed_members(
        &mut self,
        submodule: Module,
        conflicting_origin: Path,
        conflicting_target: Path,
        recovery_facts: &mut AnnotationFacts,
    ) -> usize {
        let Self {
            facts,
            imports,
            classes,
            enums,
            type_vars,
            functions,
            properties,
            ..
        } = self;
        let mut recovered_items = 0;
        let recovered_enum_model = submodule
            .enums
            .iter()
            .any(|py_enum| py_enum.name == conflicting_origin);
        // It could be any attribute, so all of them need to be checked.
        if let Some(import) = submodule
            .imports
            .into_iter()
            .find(|import| import.target == conflicting_origin)
        {
            // Rebuild through `Import::new` rather than reassigning
            // `target` in place: `import_type` is a cached function
            // of (origin, target), so mutating `target` alone would
            // leave it stale. Reconstructing keeps the invariant.
            imports.push(Import::new(import.origin, conflicting_target.clone()));
            recovered_items += 1;
        }
        if let Some(mut class) = submodule
            .classes
            .into_iter()
            .find(|class| class.name == conflicting_origin)
        {
            facts.recover_class(
                recovery_facts,
                &class.name.to_py(),
                &conflicting_target.to_py(),
            );
            class.name = conflicting_target.clone();
            classes.push(class);
            recovered_items += 1;
        }
        if let Some(mut py_enum) = submodule
            .enums
            .into_iter()
            .find(|py_enum| py_enum.name == conflicting_origin)
        {
            facts.recover_type_declaration(
                recovery_facts,
                &py_enum.name.to_py(),
                &conflicting_target.to_py(),
            );
            py_enum.name = conflicting_target.clone();
            enums.push(py_enum);
            recovered_items += 1;
        }
        if !recovered_enum_model
            && recovery_facts
                .selection()
                .is_some_and(|selection| selection.enum_headers.contains(&conflicting_origin))
        {
            // Disabled enums are intentionally absent from the legacy
            // model, but their already-classified header still belongs to
            // the recovered alias. Rebind that sidecar fact without
            // inventing a model item or changing recovery diagnostics.
            facts.recover_type_declaration(
                recovery_facts,
                &conflicting_origin.to_py(),
                &conflicting_target.to_py(),
            );
        }
        if let Some(mut type_var) = submodule
            .type_vars
            .into_iter()
            .find(|type_var| type_var.name == conflicting_origin)
        {
            facts.recover_type_declaration(
                recovery_facts,
                &type_var.name.to_py(),
                &conflicting_target.to_py(),
            );
            type_var.name = conflicting_target.clone();
            type_vars.push(type_var);
            recovered_items += 1;
        }
        if let Some(mut function) = submodule
            .functions
            .into_iter()
            .find(|function| function.name == conflicting_origin)
        {
            facts.recover_callable(
                recovery_facts,
                &function.name.to_py(),
                &conflicting_target.to_py(),
            );
            function.name = conflicting_target.clone();
            functions.push(function);
            recovered_items += 1;
        }
        if let Some(mut property) = submodule
            .properties
            .into_iter()
            .find(|property| property.name == conflicting_origin)
        {
            facts.recover_property(
                recovery_facts,
                &property.name.to_py(),
                &conflicting_target.to_py(),
            );
            property.name = conflicting_target;
            properties.push(property);
            recovered_items += 1;
        }
        recovered_items
    }

    fn report_shadowed_recovery(
        &mut self,
        recovered_items: usize,
        full_submodule_name: &Path,
        full_submodule_name_py: String,
    ) {
        let facts = &mut *self.facts;
        let diagnostics = self.diagnostics;
        let (code, message) = if recovered_items == 0 {
            (
                "discovery_submodule_skipped",
                format!(
                    "Submodule '{full_submodule_name}' was shadowed by an import and had no recoverable matching member; the child was skipped."
                ),
            )
        } else {
            (
                "discovery_submodule_truncated",
                format!(
                    "Submodule '{full_submodule_name}' was shadowed by an import; recovered {recovered_items} matching member(s), but the child module was not emitted."
                ),
            )
        };
        if recovered_items == 0 {
            if let Some(selection) = facts.selection_mut() {
                selection.record_blocked(
                    full_submodule_name.clone(),
                    crate::selection::acquisition::BlockedKind::Disabled,
                    DescendantScope::Subtree,
                );
            }
        }
        diagnostics.borrow_mut().push(DomainDiagnostic::warning(
            code,
            full_submodule_name_py,
            message,
        ));
    }

    fn recover_shadowed_submodule(
        &mut self,
        full_submodule_name: &Path,
        full_submodule_name_py: String,
        conflicting_import: &Import,
    ) {
        // A same-named attribute (e.g. `from .foo import Foo as foo`)
        // shadows the `foo` submodule. Rust cannot bind both a module
        // and another item under one name, so the attribute wins and
        // the submodule is not emitted. Only the shadowing member is
        // recovered below; any OTHER members of the submodule are
        // unreachable through this name and are dropped. Surface that,
        // rather than dropping the whole submodule silently.
        crate::report::warn(
            &mut self.diagnostics.borrow_mut(),
            "submodule_shadowed_by_import",
            full_submodule_name_py.clone(),
            format!(
                "Submodule '{full_submodule_name}' is shadowed by a same-named imported attribute; the attribute is generated instead. Members of the submodule other than that attribute will not be generated."
            ),
        );

        let conflicting_origin = conflicting_import.origin.clone();
        let conflicting_target = conflicting_import.target.clone();
        // Retain the scope's Python identity pins through recovery diagnostics.
        let (recovery, mut recovery_facts) =
            self.acquire_shadowed_submodule(full_submodule_name, &full_submodule_name_py);
        match recovery {
            Ok(submodule) => {
                let recovered_items = self.project_shadowed_members(
                    submodule,
                    conflicting_origin,
                    conflicting_target,
                    &mut recovery_facts,
                );
                self.report_shadowed_recovery(
                    recovered_items,
                    full_submodule_name,
                    full_submodule_name_py,
                );
            }
            Err(error) => {
                self.report_submodule_failure(full_submodule_name, full_submodule_name_py, error);
            }
        }
    }

    fn report_submodule_failure(
        &mut self,
        full_submodule_name: &Path,
        full_submodule_name_py: String,
        error: String,
    ) {
        let facts = &mut *self.facts;
        let diagnostics = self.diagnostics;
        if let Some(selection) = facts.selection_mut() {
            selection.record_blocked(
                full_submodule_name.clone(),
                crate::selection::acquisition::BlockedKind::Unacquired,
                DescendantScope::Subtree,
            );
        }
        diagnostics.borrow_mut().push(DomainDiagnostic::warning(
            "discovery_submodule_failed",
            full_submodule_name_py,
            error,
        ));
    }

    pub(super) fn parse_children(&mut self) -> Vec<Module> {
        let conflicting_imports = self.conflicting_imports;
        let mut submodules_to_process = std::mem::take(&mut self.submodules_to_process)
            .into_iter()
            .collect_vec();
        submodules_to_process.sort_unstable();
        let mut parsed_submodules = Vec::with_capacity(submodules_to_process.len());
        for submodule_name in submodules_to_process {
            let full_submodule_name = self.name.join(&submodule_name.clone().into());
            let full_submodule_name_py = full_submodule_name.to_py();
            self.diagnostics.borrow_mut().push(DomainDiagnostic::info(
                "discovery_submodule_attempted",
                full_submodule_name_py.clone(),
                format!("Attempting to discover submodule '{full_submodule_name}'."),
            ));

            // Handle submodules that are overwritten by imports separately
            if let Some(conflicting_import) = conflicting_imports
                .iter()
                .find(|import| import.target == full_submodule_name)
            {
                self.recover_shadowed_submodule(
                    &full_submodule_name,
                    full_submodule_name_py,
                    conflicting_import,
                );
                continue;
            }

            // Try to import both as a package and as an attribute of the current module.
            // Keep both failures so best-effort omission remains path-qualified and
            // actionable instead of ending in the previous `.ok()`-based silence.
            let submodule = self.acquire_submodule(
                &submodule_name,
                &full_submodule_name,
                &full_submodule_name_py,
            );
            let submodule = match submodule {
                Ok(submodule) => submodule,
                Err(error) => {
                    self.report_submodule_failure(
                        &full_submodule_name,
                        full_submodule_name_py,
                        error,
                    );
                    continue;
                }
            };

            match Module::parse_with_enum_values(
                self.cfg,
                &submodule,
                self.facts,
                self.options,
                self.enum_observations,
                self.remaining_members,
            ) {
                Ok(submodule) => {
                    parsed_submodules.push(submodule);
                    self.diagnostics.borrow_mut().push(DomainDiagnostic::info(
                        "discovery_submodule_emitted",
                        full_submodule_name_py,
                        format!("Discovered submodule '{full_submodule_name}' was emitted."),
                    ));
                }
                Err(error) => {
                    self.report_submodule_failure(
                        &full_submodule_name,
                        full_submodule_name_py,
                        format!(
                            "Could not parse discovered submodule '{full_submodule_name}': {error}"
                        ),
                    );
                }
            }
        }
        parsed_submodules
    }
}
