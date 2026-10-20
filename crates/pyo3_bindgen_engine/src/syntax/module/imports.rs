//! Emitted imports and re-exports: import filtering and resolution of emitted Rust
//! paths for Python objects.

use super::{EmittedImport, Module};
use crate::{
    Config, Result,
    report::DomainDiagnostic,
    syntax::{
        Ident, Import, ImportMode, Path,
        naming::{SymbolKind, rust_ident},
    },
};
use itertools::Itertools;

impl Module {
    pub(super) fn emitted_imports<'a>(
        &'a self,
        cfg: &Config,
        top_level_modules: &[Self],
        import_mode: &ImportMode,
        diagnostics: &mut Vec<DomainDiagnostic>,
    ) -> Result<Vec<EmittedImport<'a>>> {
        let mut value_names = self.module_value_name_plan(cfg);
        let mut emitted = Vec::new();
        for import in self
            .imports
            .iter()
            // Live introspection distinguishes actual external imports from
            // generated-tree package reexports. External IR cannot make that decision
            // from path prefixes alone: two generated roots (`other.Widget` reexported
            // as `pkg.Widget`) are valid peers. Attempt every explicit nonidentity IR
            // import and let the global emitted-symbol lookup below decide.
            .filter(|import| {
                if import_mode.is_static() {
                    import.is_nonidentity()
                } else {
                    import.is_generated_reexport()
                }
            })
        {
            let Some((resolved_python_origin, emitted_origin, kind)) =
                Self::resolve_emitted_rust_path(
                    top_level_modules,
                    &import.origin,
                    cfg,
                    import_mode,
                    &mut Vec::new(),
                    &mut Vec::new(),
                )?
            else {
                crate::report::warn(
                    diagnostics,
                    "import_origin_unresolved",
                    import.target.to_py(),
                    format!(
                        "re-exported import '{}' -> '{}' was dropped: its origin is not an \
                         emitted symbol in any top-level module.",
                        import.target, import.origin
                    ),
                );
                continue;
            };
            let mut alias = rust_ident(import.target.name(), kind).ok_or_else(|| {
                crate::PyBindgenError::CodegenError(format!(
                    "import target '{}' cannot be represented as an emitted Rust symbol",
                    import.target
                ))
            })?;
            if kind.is_value() && value_names.is_generated(import.target.name()) {
                let preferred = alias.to_string();
                let preferred = preferred.strip_prefix("r#").unwrap_or(&preferred);
                alias = value_names.allocate(&format!("py_{preferred}"));
            }
            emitted.push(EmittedImport {
                import,
                resolved_python_origin,
                emitted_origin,
                alias,
                kind,
            });
        }
        Ok(emitted)
    }

    pub(crate) fn import_is_emitted(import: &Import, import_mode: &ImportMode) -> bool {
        if import_mode.is_static() {
            import.is_nonidentity()
        } else {
            import.is_generated_reexport()
        }
    }

    fn collect_emitted_imports_matching<'a>(
        &'a self,
        path: &Path,
        cfg: &Config,
        import_mode: &ImportMode,
        imports: &mut Vec<&'a Import>,
    ) {
        imports.extend(self.imports.iter().filter(|import| {
            path.starts_with(&import.target) && Self::import_is_emitted(import, import_mode)
        }));
        if cfg.traverse_submodules {
            for submodule in &self.submodules {
                submodule.collect_emitted_imports_matching(path, cfg, import_mode, imports);
            }
        }
    }

    /// Resolve a generated Python path through zero or more emitted re-export aliases.
    ///
    /// The canonical Python origin is returned with the Rust path so local-type aliases
    /// can be populated from `all_types` even when the immediate import origin is itself
    /// an alias.
    pub(crate) fn resolve_emitted_rust_path(
        top_level_modules: &[Self],
        path: &Path,
        cfg: &Config,
        import_mode: &ImportMode,
        resolving: &mut Vec<Path>,
        applied_targets: &mut Vec<Path>,
    ) -> Result<Option<(Path, Path, SymbolKind)>> {
        Self::resolve_emitted_rust_path_observed(
            top_level_modules,
            path,
            cfg,
            import_mode,
            resolving,
            applied_targets,
            &mut |_, _, _| {},
        )
    }

    /// Observe actual import rewrites without adding another alias resolver.
    pub(crate) fn resolve_emitted_rust_path_observed(
        top_level_modules: &[Self],
        path: &Path,
        cfg: &Config,
        import_mode: &ImportMode,
        resolving: &mut Vec<Path>,
        applied_targets: &mut Vec<Path>,
        observe: &mut impl FnMut(&Path, &Path, &Path),
    ) -> Result<Option<(Path, Path, SymbolKind)>> {
        const MAX_IMPORT_CHAIN: usize = 256;
        if let Some((rust_path, kind)) = top_level_modules
            .iter()
            .find_map(|module| module.emitted_rust_path(path, cfg))
        {
            return Ok(Some((path.clone(), rust_path, kind)));
        }
        if let Some(cycle_start) = resolving.iter().position(|candidate| candidate == path) {
            let cycle = resolving[cycle_start..]
                .iter()
                .chain(std::iter::once(path))
                .map(Path::to_py)
                .join(" -> ");
            return Err(crate::PyBindgenError::CodegenError(format!(
                "import cycle while resolving '{path}': {cycle}"
            )));
        }
        if resolving.len() >= MAX_IMPORT_CHAIN {
            return Err(crate::PyBindgenError::CodegenError(format!(
                "import chain while resolving '{path}' exceeds the supported depth \
                 ({MAX_IMPORT_CHAIN})"
            )));
        }

        let mut imports = Vec::new();
        for module in top_level_modules {
            module.collect_emitted_imports_matching(path, cfg, import_mode, &mut imports);
        }
        let longest_target = imports.iter().map(|import| import.target.len()).max();
        let imports = longest_target.map_or_else(Vec::new, |longest_target| {
            imports
                .into_iter()
                .filter(|import| import.target.len() == longest_target)
                .collect::<Vec<_>>()
        });
        match imports.as_slice() {
            [] => Ok(None),
            [import] => {
                let suffix = Path::from(&path[import.target.len()..]);
                let rewritten = import.origin.concat(&suffix);
                if let Some(cycle_start) = applied_targets
                    .iter()
                    .position(|target| target == &import.target)
                    .filter(|_| rewritten.len() >= path.len())
                {
                    let cycle = resolving[cycle_start..]
                        .iter()
                        .chain(std::iter::once(path))
                        .map(Path::to_py)
                        .join(" -> ");
                    return Err(crate::PyBindgenError::CodegenError(format!(
                        "import cycle while resolving '{path}': {cycle}"
                    )));
                }
                observe(path, &import.target, &rewritten);
                resolving.push(path.clone());
                applied_targets.push(import.target.clone());
                let resolved = Self::resolve_emitted_rust_path_observed(
                    top_level_modules,
                    &rewritten,
                    cfg,
                    import_mode,
                    resolving,
                    applied_targets,
                    observe,
                );
                applied_targets.pop();
                resolving.pop();
                resolved
            }
            _ => Err(crate::PyBindgenError::CodegenError(format!(
                "import target '{path}' is ambiguous: it aliases multiple origins ({})",
                imports
                    .iter()
                    .map(|import| import.origin.to_py())
                    .join(", ")
            ))),
        }
    }

    pub(crate) fn emitted_rust_path(
        &self,
        path: &Path,
        cfg: &Config,
    ) -> Option<(Path, SymbolKind)> {
        if self.name == *path {
            return crate::syntax::naming::rust_path(&self.name, SymbolKind::Module)
                .map(|path| (path, SymbolKind::Module));
        }
        if cfg.generate_classes {
            if let Some(class) = self.classes.iter().find(|class| class.name == *path) {
                if let Some(segments) = &class.nested_rust_segments {
                    let module_path =
                        crate::syntax::naming::rust_path(&self.name, SymbolKind::Module)?;
                    let nested = segments
                        .iter()
                        .map(|segment| Ident::from_rs(segment))
                        .collect::<Vec<_>>();
                    return Some((
                        module_path.concat(&Path::from(nested.as_slice())),
                        SymbolKind::Class,
                    ));
                }
                return crate::syntax::naming::rust_path(&class.name, SymbolKind::Class)
                    .map(|path| (path, SymbolKind::Class));
            }
        }
        if cfg.generate_enums {
            if let Some(py_enum) = self.enums.iter().find(|py_enum| py_enum.name == *path) {
                return crate::syntax::naming::rust_path(&py_enum.name, SymbolKind::Enum)
                    .map(|path| (path, SymbolKind::Enum));
            }
        }
        if cfg.generate_functions && self.functions.iter().any(|function| function.name == *path) {
            if let Some(ident) = self.module_value_name_plan(cfg).resolved(path.name()) {
                return self
                    .emitted_value_path(&ident)
                    .map(|path| (path, SymbolKind::Function));
            }
        }
        if cfg.generate_properties
            && self
                .properties
                .iter()
                .any(|property| property.name == *path)
        {
            if let Some(ident) = self.module_value_name_plan(cfg).resolved(path.name()) {
                return self
                    .emitted_value_path(&ident)
                    .map(|path| (path, SymbolKind::Function));
            }
        }
        if cfg.generate_type_vars {
            if let Some(type_var) = self
                .type_vars
                .iter()
                .find(|type_var| type_var.name == *path)
            {
                return crate::syntax::naming::rust_path(&type_var.name, SymbolKind::TypeVar)
                    .map(|path| (path, SymbolKind::TypeVar));
            }
        }
        if cfg.traverse_submodules {
            return self
                .submodules
                .iter()
                .find_map(|module| module.emitted_rust_path(path, cfg));
        }
        None
    }

    fn emitted_value_path(&self, ident: &syn::Ident) -> Option<Path> {
        crate::syntax::naming::rust_path(&self.name, SymbolKind::Module)
            .map(|module_path| module_path.join(&Path::from(Ident::from_rs(&ident.to_string()))))
    }
}
