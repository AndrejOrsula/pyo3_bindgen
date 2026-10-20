//! Submodule and prelude glue: live submodule discovery, prelude extraction, and
//! prelude re-export generation.

use super::{EmittedImport, Module, PreludeExtraction, live_attribute_module_path};
use crate::{
    Config, Result,
    annotation::AnnotationFacts,
    report::DomainDiagnostic,
    syntax::{
        Ident, Path,
        naming::{NameAllocator, SymbolKind, rust_ident},
    },
};
use itertools::Itertools;
use pyo3::prelude::*;
use rustc_hash::{FxHashMap as HashMap, FxHashSet as HashSet};

impl Module {
    #[cfg(test)]
    pub(super) fn extract_submodules(
        cfg: &Config,
        module: &Bound<'_, PyModule>,
        module_name: &Path,
        diagnostics: &mut Vec<DomainDiagnostic>,
    ) -> Result<HashSet<Ident>> {
        Self::extract_submodules_observed(cfg, module, module_name, diagnostics, None)
    }

    pub(super) fn extract_submodules_observed(
        cfg: &Config,
        module: &Bound<'_, PyModule>,
        module_name: &Path,
        diagnostics: &mut Vec<DomainDiagnostic>,
        facts: Option<&mut AnnotationFacts>,
    ) -> Result<HashSet<Ident>> {
        let py = module.py();
        let mut facts = facts;

        // Extract the paths of the module
        let module_paths = module
            .getattr(pyo3::intern!(py, "__path__"))?
            .try_iter()?
            .map(|x| Ok(x?.to_string()))
            .collect::<Result<Vec<_>>>()?;

        // Extract the names of all submodules via `pkgutil.iter_modules`
        let iter_modules = crate::runtime_sentinels::attr(
            py,
            crate::runtime_sentinels::StdlibModule::Pkgutil,
            "iter_modules",
        )?;
        iter_modules
            .call1((module_paths,))?
            .try_iter()?
            .map(|submodule| {
                let submodule_name = submodule?.getattr(pyo3::intern!(py, "name"))?.to_string();
                Ident::try_from_py(&submodule_name, || {
                    format!("pkgutil returned an empty submodule name for module '{module_name}'")
                })
            })
            // Filter based on various configurable conditions
            .filter_map(|submodule_name| match submodule_name {
                Ok(submodule_name)
                    if cfg.is_attr_allowed(
                        &submodule_name,
                        module_name,
                        &py.get_type::<PyModule>(),
                    ) =>
                {
                    Some(Ok(submodule_name))
                }
                Ok(submodule_name) => {
                    let full_submodule_name = module_name.join(&submodule_name.into());
                    if let Some(facts) = facts.as_deref_mut() {
                        if let Some(selection) = facts.selection_mut() {
                            selection.record_blocked(
                                full_submodule_name.clone(),
                                crate::selection::acquisition::BlockedKind::Disabled,
                                true,
                            );
                        }
                    }
                    diagnostics.push(DomainDiagnostic::info(
                        "discovery_submodule_attempted",
                        full_submodule_name.to_py(),
                        format!(
                            "Attempting to discover submodule '{full_submodule_name}'."
                        ),
                    ));
                    diagnostics.push(DomainDiagnostic::warning(
                        "discovery_submodule_skipped",
                        full_submodule_name.to_py(),
                        format!(
                            "Discovered submodule '{full_submodule_name}' was excluded by configuration policy."
                        ),
                    ));
                    None
                }
                Err(error) => Some(Err(error)),
            })
            .collect()
    }

    pub(super) fn extract_prelude<'py>(
        cfg: &Config,
        module: &Bound<'py, PyModule>,
        module_name: &Path,
        attr_names: &[Ident],
        diagnostics: &mut Vec<DomainDiagnostic>,
    ) -> Result<PreludeExtraction<'py>> {
        // Read `__all__` without invoking a custom module accessor when the exact value is
        // present in the module dictionary. A genuinely absent `__all__` is ordinary and
        // remains absent; unlike `PyModuleMethods::index`, this never creates an empty list.
        let index = match Self::lookup_module_attr(module, "__all__") {
            Ok(index) => Some(index),
            Err(error)
                if error.is_instance_of::<pyo3::exceptions::PyAttributeError>(module.py()) =>
            {
                None
            }
            Err(error) => {
                crate::report::warn(
                    diagnostics,
                    "attribute_access_failed",
                    module_name.to_py(),
                    format!(
                        "Cannot access attribute '__all__' of '{module_name}': {error}. Prelude bindings will not be generated."
                    ),
                );
                None
            }
        };

        let mut index_attr_names = Vec::new();
        if let Some(index) = index {
            match index.try_iter() {
                Ok(iter) => {
                    let mut iteration_failed = false;
                    for item in iter {
                        let item = match item {
                            Ok(item) => item,
                            Err(error) => {
                                crate::report::warn(
                                    diagnostics,
                                    "attribute_access_failed",
                                    module_name.to_py(),
                                    format!(
                                        "Cannot iterate attribute '__all__' of '{module_name}': {error}. Prelude bindings will not be generated."
                                    ),
                                );
                                iteration_failed = true;
                                break;
                            }
                        };
                        let attr_name = item.to_string();
                        index_attr_names.push(Ident::try_from_py(&attr_name, || {
                            format!(
                                "module '{module_name}' __all__ contains an empty attribute name"
                            )
                        })?);
                    }
                    if iteration_failed {
                        index_attr_names.clear();
                    }
                }
                Err(error) => {
                    crate::report::warn(
                        diagnostics,
                        "attribute_access_failed",
                        module_name.to_py(),
                        format!(
                            "Cannot iterate attribute '__all__' of '{module_name}': {error}. Prelude bindings will not be generated."
                        ),
                    );
                }
            }
        }
        index_attr_names = index_attr_names.into_iter().unique().collect();

        // Compare the index with public attrs of the module
        // Return an empty vector if they are identical (no need to generate a prelude)
        {
            let public_attr_names_set: HashSet<_> = attr_names
                .iter()
                .filter(|attr_name| !attr_name.as_py().starts_with('_'))
                .cloned()
                .collect();
            let index_attr_names_set: HashSet<_> = index_attr_names.iter().cloned().collect();

            if index_attr_names_set == public_attr_names_set {
                return Ok(PreludeExtraction::default());
            }
        }

        // Resolve every allowed `__all__` member exactly once. The cached object then
        // feeds re-export/type filtering and the later `__dir__` traversal. Keep every
        // successful allowed resolution, including names filtered out of the prelude.
        let mut resolved_names = Vec::with_capacity(index_attr_names.len());
        let mut resolved_attrs = HashMap::default();
        let mut failed_names = HashSet::default();
        for attr_name in index_attr_names {
            if !cfg.is_name_allowed(&attr_name) {
                continue;
            }
            match Self::lookup_module_attr(module, attr_name.as_py()) {
                Ok(attr) => {
                    resolved_names.push(attr_name.clone());
                    resolved_attrs.insert(attr_name, attr);
                }
                Err(error) => {
                    crate::report::warn(
                        diagnostics,
                        "attribute_access_failed",
                        module_name.to_py(),
                        format!(
                            "Cannot get attribute '{attr_name}' of '{module_name}' even though it is listed in its `__all__`: {error}. Prelude binding will not be generated."
                        ),
                    );
                    failed_names.insert(attr_name);
                }
            }
        }

        // If the generation of dependencies is disabled, retain only reexports.
        if !cfg.generate_dependencies {
            let mut retained = Vec::with_capacity(resolved_names.len());
            for attr_name in resolved_names {
                let attr = resolved_attrs
                    .get(&attr_name)
                    .expect("resolved names and attributes are populated together");
                if let Some(root_module) = module_name.root() {
                    let attr_module = live_attribute_module_path(
                        module.py(),
                        attr,
                        &attr.get_type(),
                        module_name,
                    )?;
                    if attr_module.starts_with(&root_module) {
                        retained.push(attr_name);
                    }
                }
            }
            resolved_names = retained;
        }

        // Retain only allowed attributes
        resolved_names.retain(|attr_name| {
            let attr = resolved_attrs
                .get(attr_name)
                .expect("resolved names and attributes are populated together");
            let attr_type = attr.get_type();
            cfg.is_attr_allowed(attr_name, module_name, &attr_type)
        });

        // The prelude re-exports carry no inherent order -- they lower to a single
        // `pub use ...::{...}` group -- yet `__all__` is otherwise emitted verbatim. Some
        // modules (numpy, for one) build `__all__` from a `set`, whose iteration order is
        // randomized per interpreter process (`PYTHONHASHSEED`). Preserving that order
        // makes the generated bindings, and their input-hash fingerprint, differ from run
        // to run -- non-reproducible output that also defeats `--check` drift detection.
        // Sort by the Python-facing name for a stable, reproducible order independent of
        // how upstream happened to construct `__all__`.
        resolved_names.sort_unstable_by(|a, b| a.as_py().cmp(b.as_py()));

        Ok(PreludeExtraction {
            names: resolved_names,
            resolved_attrs,
            failed_names,
        })
    }

    pub(super) fn generate_prelude(
        &self,
        cfg: &Config,
        name_plan: &NameAllocator,
        emitted_imports: &[EmittedImport<'_>],
        rust_module_path: &Path,
        decisions: &mut Vec<crate::syntax::common::function_definition::ExportDecision>,
        selected: Option<&crate::syntax::selected::SelectedMembers>,
    ) -> proc_macro2::TokenStream {
        // Skip if the prelude is empty
        if self.prelude.is_empty() {
            return proc_macro2::TokenStream::new();
        }

        // Generate the prelude content (re-export all prelude items)
        let export_idents = self
            .prelude
            .iter()
            .filter(|ident| {
                selected.is_none_or(|selected| {
                    selected.retains(&self.name.concat(&Path::from((*ident).clone())))
                })
            })
            .filter_map(|ident| self.prelude_rust_ident(ident, cfg, name_plan, emitted_imports))
            .collect::<Vec<_>>();
        let exports = export_idents
            .iter()
            .map(|ident| {
                quote::quote! {
                    #ident,
                }
            })
            .collect::<proc_macro2::TokenStream>();

        // Return empty prelude if there are no exports
        if exports.is_empty() {
            return proc_macro2::TokenStream::new();
        }

        // Finalize the prelude with its content
        let mut names = NameAllocator::default();
        let mut reserve_items = |items: &[(&Ident, SymbolKind)]| {
            for (name, kind) in items {
                if let Some(ident) = rust_ident(name, *kind) {
                    names.reserve_ident(&ident);
                }
            }
        };
        if cfg.traverse_submodules {
            let items = self
                .submodules
                .iter()
                .map(|item| (item.name.name(), SymbolKind::Module))
                .collect::<Vec<_>>();
            reserve_items(&items);
        }
        if cfg.generate_classes {
            let items = self
                .classes
                .iter()
                .filter(|item| item.nested_rust_segments.is_none())
                .map(|item| (item.name.name(), SymbolKind::Class))
                .collect::<Vec<_>>();
            reserve_items(&items);
        }
        if cfg.generate_enums {
            let items = self
                .enums
                .iter()
                .map(|item| (item.name.name(), SymbolKind::Enum))
                .collect::<Vec<_>>();
            reserve_items(&items);
        }
        if cfg.generate_type_vars {
            let items = self
                .type_vars
                .iter()
                .map(|item| (item.name.name(), SymbolKind::TypeVar))
                .collect::<Vec<_>>();
            reserve_items(&items);
        }
        if cfg.generate_functions {
            for function in &self.functions {
                if let Some(ident) = name_plan.resolved(function.name.name()) {
                    names.reserve_ident(&ident);
                }
            }
        }
        if cfg.generate_properties {
            for property in &self.properties {
                if let Some(ident) = name_plan.resolved(property.name.name()) {
                    names.reserve_ident(&ident);
                }
            }
        }
        for emitted_import in emitted_imports {
            names.reserve_ident(&emitted_import.alias);
        }
        let prelude_ident = names.allocate("prelude");
        let prelude_path =
            rust_module_path.join(&Path::from(Ident::from_rs(&prelude_ident.to_string())));
        decisions.extend(export_idents.iter().map(|ident| {
            let ident = Path::from(Ident::from_rs(&ident.to_string()));
            crate::syntax::common::function_definition::ExportDecision {
                origin: rust_module_path.join(&ident),
                target: prelude_path.join(&ident),
                kind: crate::syntax::common::function_definition::ExportKind::Prelude,
            }
        }));
        quote::quote! {
            pub mod #prelude_ident {
                pub use super::{#exports};
            }
        }
    }

    fn prelude_rust_ident(
        &self,
        name: &Ident,
        cfg: &Config,
        name_plan: &NameAllocator,
        emitted_imports: &[EmittedImport<'_>],
    ) -> Option<syn::Ident> {
        if cfg.traverse_submodules
            && self
                .submodules
                .iter()
                .any(|module| module.name.name() == name)
        {
            return rust_ident(name, SymbolKind::Module);
        }
        if cfg.generate_enums && self.enums.iter().any(|py_enum| py_enum.name.name() == name) {
            return rust_ident(name, SymbolKind::Enum);
        }
        if cfg.generate_classes && self.classes.iter().any(|class| class.name.name() == name) {
            return rust_ident(name, SymbolKind::Class);
        }
        if cfg.generate_functions
            && self
                .functions
                .iter()
                .any(|function| function.name.name() == name)
        {
            return name_plan
                .resolved(name)
                .or_else(|| rust_ident(name, SymbolKind::Function));
        }
        if cfg.generate_type_vars
            && self
                .type_vars
                .iter()
                .any(|type_var| type_var.name.name() == name)
        {
            return rust_ident(name, SymbolKind::TypeVar);
        }
        if cfg.generate_properties
            && self
                .properties
                .iter()
                .any(|property| property.name.name() == name)
        {
            return name_plan
                .resolved(name)
                .or_else(|| rust_ident(name, SymbolKind::Function));
        }
        // `__all__` can list a name that this module only re-exports via a plain
        // Python import (e.g. `from .sub import Foo` in an `__init__.py`), which
        // `AttributeVariant::determine` classifies as `Import` rather than as a
        // local class/enum/function/etc. Resolve those against the same emitted
        // imports that back the module's own `pub use` re-export, so the prelude
        // stays consistent with what is actually reachable at this module's path
        // instead of silently dropping the export.
        if let Some(emitted_import) = emitted_imports
            .iter()
            .find(|emitted_import| emitted_import.import.target.name() == name)
        {
            return Some(emitted_import.alias.clone());
        }
        None
    }
}
