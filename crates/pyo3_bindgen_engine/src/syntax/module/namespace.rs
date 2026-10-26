//! Module namespaces: the `LocalTypes` scope shared by member lowering and selection,
//! the module value-name plan, and type-namespace validation.

use super::{EmittedImport, LocalType, LocalTypes, Module, class_rust_ident, enum_rust_ident};
use crate::planning::PathQualification;
use crate::syntax::naming::{NameAllocator, SymbolKind, SymbolTable, rust_ident};
use crate::syntax::{Ident, Path};
use crate::{Config, Result};
use rustc_hash::{FxHashMap as HashMap, FxHashSet as HashSet};

impl Module {
    /// Build the exact namespace shared by member lowering and source selection.
    /// Imported aliases and generated support retain their separate lookup rules.
    #[expect(clippy::too_many_arguments)]
    pub(super) fn local_types(
        &self,
        cfg: &Config,
        top_level_modules: &[Self],
        all_types: &[crate::planning::TypeBinding],
        enum_types: &HashSet<Path>,
        emit_collection_wrapper: bool,
        rust_module_path: &Path,
        emitted_imports: &[EmittedImport<'_>],
        selected: Option<&crate::emission::selected::SelectedEmission>,
        enum_alias_identity: bool,
    ) -> Result<LocalTypes> {
        // Get all local types mapped to their emitted Rust paths. The *validity* of the
        // emitted Rust path (e.g. that a sanitized raw name like `Self` -> `s_Self`
        // parses) is still decided here, at the same point and in the same iteration
        // order as before, so a sanitizer bug still surfaces as the identical error at
        // the identical moment. Only the comparatively expensive `syn` tokenization is
        // deferred: for the overwhelmingly common shape a cheap allocation-free segment
        // scan (`Path::is_syn_parseable`) proves the parse would succeed and leaves it to
        // the first (rare) read of `LocalType::rust_path`; only the rest is parsed
        // eagerly here. This closure runs `all_types.len()` times per module -- M x T,
        // ~56k for numpy -- so skipping the tokenizer on the common path is the win.
        let resolve_local_type =
            |python_path: Path,
             relative_path: Path,
             is_enum: bool,
             definition: Option<std::rc::Rc<Path>>| {
                let mut local_type = LocalType::try_from_path(relative_path.clone(), is_enum).map_err(
                |error| {
                    crate::PyBindgenError::CodegenError(format!(
                        "failed to resolve Python type '{python_path}' to emitted Rust path '{}': {error}",
                        relative_path.to_rs()
                    ))
                },
            )?;
                if let Some(definition) = definition {
                    local_type = local_type.with_definition(definition);
                }
                Result::Ok((python_path, local_type))
            };
        let mut imported_local_types = Vec::new();
        let mut imported_global_enum_aliases = Vec::new();
        for emitted_import in emitted_imports {
            let import = emitted_import.import;
            let export = std::rc::Rc::new(import.target.clone());
            let origin_is_class = top_level_modules.iter().any(|module| {
                module
                    .classes
                    .iter()
                    .any(|class| class.name == emitted_import.resolved_python_origin)
            });
            let imported_type_bindings = all_types.iter().filter(|binding| {
                binding.python_path.starts_with(&emitted_import.resolved_python_origin)
                    // `all_types` also contains global qualified aliases. Expand only
                    // canonical definitions here, or a module alias rooted under its
                    // own origin could recursively manufacture `alias.alias.*` keys.
                    && top_level_modules
                        .iter()
                        .any(|module| module.emitted_rust_path(&binding.python_path, cfg).is_some())
            });
            for binding in imported_type_bindings {
                let python_path = &binding.python_path;
                let emitted_rust_path = &binding.rust_path;
                let suffix_len = python_path.len() - emitted_import.resolved_python_origin.len();
                let python_suffix =
                    Path::from(&python_path[emitted_import.resolved_python_origin.len()..]);
                let short_python_path =
                    Path::from(import.target.name().to_owned()).concat(&python_suffix);
                let qualified_python_path = import.target.concat(&python_suffix);

                let imported_rust_root = crate::syntax::naming::rust_path(
                    &import.target.parent().unwrap_or_default(),
                    SymbolKind::Module,
                )
                .map(|path| {
                    path.join(&Path::from(Ident::from_rs(
                        &emitted_import.alias.to_string(),
                    )))
                })
                .ok_or_else(|| {
                    crate::PyBindgenError::CodegenError(format!(
                        "import target '{}' cannot be represented as an emitted Rust path",
                        import.target
                    ))
                })?;
                let emitted_suffix =
                    Path::from(&emitted_rust_path[emitted_rust_path.len() - suffix_len..]);
                let imported_rust_path = if origin_is_class && !python_suffix.is_empty() {
                    // A nested class is a separate canonical wrapper in the companion
                    // namespace. The imported class alias is a Python object, not a Rust
                    // module that can contain the nested wrapper.
                    emitted_rust_path.clone()
                } else {
                    imported_rust_root.concat(&emitted_suffix)
                };
                let relative_path =
                    rust_module_path.relative_to(&imported_rust_path, PathQualification::Minimal);
                // Both aliases re-export the same origin type, so they share its kind.
                let origin_is_enum = enum_types.contains(python_path)
                    || (enum_alias_identity && enum_types.contains(binding.definition.as_ref()));
                let (lookup, local_type) = resolve_local_type(
                    short_python_path,
                    relative_path.clone(),
                    origin_is_enum,
                    Some(binding.definition.clone()),
                )?;
                imported_local_types.push((lookup, local_type.with_export(export.clone())));
                let (lookup, local_type) = resolve_local_type(
                    qualified_python_path,
                    relative_path,
                    origin_is_enum,
                    Some(binding.definition.clone()),
                )?;
                let local_type = local_type.with_export(export.clone());
                if enum_alias_identity && origin_is_enum {
                    imported_global_enum_aliases.push((lookup.clone(), local_type.clone()));
                }
                imported_local_types.push((lookup, local_type));
            }
        }
        // Local identity lookup must retain authored import addresses even when Rust import
        // emission is disabled. This is needed before selection and container hashability are
        // decided: the alias resolves to its canonical definition, while its Python lookup
        // address remains the target spelling from the source module.
        let enum_alias_imports = self.imports.iter().filter(|_| enum_alias_identity);
        for import in enum_alias_imports {
            if emitted_imports
                .iter()
                .any(|emitted| emitted.import.target == import.target)
            {
                continue;
            }
            let export = std::rc::Rc::new(import.target.clone());
            let aliased_enum_bindings = all_types.iter().filter(|binding| {
                enum_types.contains(binding.definition.as_ref())
                    && binding.python_path.starts_with(&import.origin)
                    && top_level_modules.iter().any(|module| {
                        module
                            .emitted_rust_path(&binding.python_path, cfg)
                            .is_some()
                    })
            });
            for binding in aliased_enum_bindings {
                let suffix = Path::from(&binding.python_path[import.origin.len()..]);
                let short_python_path = Path::from(import.target.name().clone()).concat(&suffix);
                let qualified_python_path = import.target.concat(&suffix);
                let relative_path =
                    rust_module_path.relative_to(&binding.rust_path, PathQualification::Minimal);
                let is_enum = enum_types.contains(binding.definition.as_ref());
                let (lookup, local_type) = resolve_local_type(
                    short_python_path,
                    relative_path.clone(),
                    is_enum,
                    Some(binding.definition.clone()),
                )?;
                imported_local_types.push((lookup, local_type.with_export(export.clone())));
                let (lookup, local_type) = resolve_local_type(
                    qualified_python_path,
                    relative_path,
                    is_enum,
                    Some(binding.definition.clone()),
                )?;
                let local_type = local_type.with_export(export.clone());
                imported_global_enum_aliases.push((lookup.clone(), local_type.clone()));
                imported_local_types.push((lookup, local_type));
            }
        }
        // Preserve the fully-qualified global namespace separately from the merged
        // module-local namespace. Inherited member signatures use the former through an
        // owner-scoped view, preventing a descendant's short alias from rebinding an
        // annotation authored in the ancestor module.
        let global_by_python_path = all_types
            .iter()
            .map(|binding| {
                let relative_path =
                    rust_module_path.relative_to(&binding.rust_path, PathQualification::Minimal);
                let is_enum = enum_types.contains(&binding.python_path);
                resolve_local_type(
                    binding.python_path.clone(),
                    relative_path,
                    is_enum,
                    Some(binding.definition.clone()),
                )
            })
            .chain(imported_global_enum_aliases.into_iter().map(Result::Ok))
            .collect::<Result<HashMap<_, _>>>()?;
        let mut local_entries = all_types
            .iter()
            // Deferred/quoted annotations commonly spell a class as `User` rather
            // than `package.module.User`. Register unqualified aliases only for
            // definitions directly owned by this module; sibling submodule types stay
            // qualified, avoiding ambiguous short-name capture.
            .filter(|binding| binding.python_path.parent().as_ref() == Some(&self.name))
            .map(|binding| {
                let short_python_path = Path::from(binding.python_path.name().clone());
                let relative_path =
                    rust_module_path.relative_to(&binding.rust_path, PathQualification::Minimal);
                let is_enum = enum_types.contains(&binding.python_path);
                resolve_local_type(
                    short_python_path,
                    relative_path,
                    is_enum,
                    Some(binding.definition.clone()),
                )
            })
            .collect::<Result<Vec<_>>>()?;
        let module_prefix = format!("{}.", self.name);
        let owned_nested_classes = self
            .classes
            .iter()
            .filter(|class| class.nested_rust_segments.is_some())
            .map(|class| class.name.clone())
            .collect::<HashSet<_>>();
        let nested_types = all_types
            .iter()
            .filter_map(|binding| {
                // Only canonical class definitions with validated nested owner paths may
                // introduce a short alias. Descendant type bindings also include ordinary
                // submodules and imported-module aliases; leaf uniqueness alone cannot
                // establish that either is available in this module's Rust namespace.
                if binding.python_path != *binding.definition
                    || !owned_nested_classes.contains(&binding.python_path)
                {
                    return None;
                }
                let suffix = binding
                    .python_path
                    .to_py()
                    .strip_prefix(&module_prefix)?
                    .to_owned();
                suffix.contains('.').then_some((binding, suffix))
            })
            .collect::<Vec<_>>();
        let mut leaf_counts = HashMap::<String, usize>::default();
        for (binding, _) in &nested_types {
            *leaf_counts
                .entry(binding.python_path.name().as_py().to_owned())
                .or_default() += 1;
        }
        let direct_type_names = all_types
            .iter()
            .filter(|binding| binding.python_path.parent().as_ref() == Some(&self.name))
            .map(|binding| binding.python_path.name().as_py())
            .collect::<HashSet<_>>();
        for (binding, suffix) in nested_types {
            let relative_path =
                rust_module_path.relative_to(&binding.rust_path, PathQualification::Minimal);
            let is_enum = enum_types.contains(&binding.python_path);
            local_entries.push(resolve_local_type(
                Path::from_live_module(&suffix)?,
                relative_path.clone(),
                is_enum,
                Some(binding.definition.clone()),
            )?);
            let leaf = binding.python_path.name().as_py();
            if leaf_counts.get(leaf) == Some(&1) && !direct_type_names.contains(leaf) {
                local_entries.push(resolve_local_type(
                    Path::from(binding.python_path.name().clone()),
                    relative_path,
                    is_enum,
                    Some(binding.definition.clone()),
                )?);
            }
        }
        let local_by_python_path = local_entries
            .into_iter()
            .chain(imported_local_types)
            .collect::<HashMap<_, _>>();
        // Keep generated support out of the Python-name map. A legitimate local class
        // named `PyCollection` must remain resolvable even when the generic collection
        // wrapper is also emitted at the generated root.
        let collection_wrapper = emit_collection_wrapper
            .then(|| {
                let wrapper_name = Path::from_rs(crate::syntax::class::COLLECTION_WRAPPER_NAME);
                let relative_path =
                    rust_module_path.relative_to(&wrapper_name, PathQualification::Minimal);
                resolve_local_type(wrapper_name, relative_path, false, None)
                    .map(|(_, local_type)| std::rc::Rc::new(local_type))
            })
            .transpose()?;
        let local_by_python_path = std::rc::Rc::new(local_by_python_path);
        let global_by_python_path = std::rc::Rc::new(global_by_python_path);
        let types = LocalTypes::from_maps(
            local_by_python_path.clone(),
            global_by_python_path.clone(),
            collection_wrapper,
        )
        .in_module(self.name.clone())
        .with_enum_alias_identity(enum_alias_identity);
        Ok(if let Some(selected) = selected {
            selected.complete_namespace(
                &self.name,
                &local_by_python_path,
                &global_by_python_path,
                types,
            )?
        } else {
            types
        })
    }

    #[must_use]
    pub(super) fn module_value_name_plan(&self, cfg: &Config) -> NameAllocator {
        let mut names = if cfg.generate_functions {
            NameAllocator::from_python_names(
                self.functions.iter().map(|function| function.name.name()),
                SymbolKind::Function,
            )
        } else {
            NameAllocator::default()
        };
        names.reserve_generated_module_values(cfg.generate_provenance, self.source_code.is_some());
        if cfg.generate_functions {
            for function in &self.functions {
                let name = function.name.name();
                if let Some(ident) = rust_ident(name, SymbolKind::Function) {
                    let ident = if names.is_generated(name) {
                        names.allocate(&format!("py_{}", name.as_py()))
                    } else {
                        ident
                    };
                    names.record_resolution(name, &ident);
                }
            }
        }
        if cfg.generate_properties {
            for property in &self.properties {
                property.plan_module_names(&mut names);
            }
        }
        names
    }

    pub(super) fn validate_type_namespace(
        &self,
        cfg: &Config,
        rust_module_path: &Path,
        emitted_imports: &[EmittedImport<'_>],
    ) -> Result<SymbolTable> {
        let mut symbols = SymbolTable::new("type");

        if cfg.generate_classes {
            for class in &self.classes {
                if class.nested_rust_segments.is_some() {
                    continue;
                }
                if let Some(ident) = class_rust_ident(class) {
                    symbols.register(&ident.to_string(), class.name.to_py())?;
                    symbols.register(
                        &format!("{ident}Methods"),
                        format!("{} methods trait", class.name.to_py()),
                    )?;
                }
            }
        }
        if cfg.generate_enums {
            for py_enum in &self.enums {
                if let Some(ident) = enum_rust_ident(py_enum) {
                    symbols.register(&ident.to_string(), py_enum.name.to_py())?;
                }
            }
        }
        if cfg.generate_type_vars {
            for type_var in &self.type_vars {
                if let Some(ident) = rust_ident(type_var.name.name(), SymbolKind::TypeVar) {
                    symbols.register(&ident.to_string(), type_var.name.to_py())?;
                }
            }
        }
        let mut value_imports = Vec::new();
        for emitted_import in emitted_imports {
            let import = emitted_import.import;
            if !import
                .generate(
                    rust_module_path,
                    &emitted_import.emitted_origin,
                    &emitted_import.alias,
                )?
                .is_empty()
            {
                let origin = format!("import {} as {}", import.origin, import.target);
                if emitted_import.kind.is_value() {
                    value_imports.push((emitted_import.alias.clone(), origin));
                } else {
                    symbols.register(&emitted_import.alias.to_string(), origin)?;
                }
            }
        }
        self.module_value_name_plan(cfg)
            .validate_resolutions_with(&value_imports)?;
        if cfg.traverse_submodules {
            for submodule in &self.submodules {
                if let Some(ident) = rust_ident(submodule.name.name(), SymbolKind::Module) {
                    symbols.register(&ident.to_string(), submodule.name.to_py())?;
                }
            }
        }

        Ok(symbols)
    }

    /// Whether this module emits a top-level item (class newtype, mirror enum, or type
    /// variable) under the given Rust identifier. Mirrors the emission name set built by
    /// `class_rust_ident`/`enum_rust_ident`/`rust_ident`. Used to detect when a generated
    /// item shadows a primitive at module scope (e.g. `builtins`'s `str`), so the
    /// module-level provenance consts can be qualified out of that shadow. This covers a
    /// module's *own* generated items only; generated re-export aliases (`use ... as str;`)
    /// also land at module scope and are checked separately at the provenance call site.
    #[must_use]
    pub(super) fn declares_item_named(&self, name: &str) -> bool {
        self.classes
            .iter()
            .filter_map(class_rust_ident)
            .chain(self.enums.iter().filter_map(enum_rust_ident))
            .chain(
                self.type_vars
                    .iter()
                    .filter_map(|type_var| rust_ident(type_var.name.name(), SymbolKind::TypeVar)),
            )
            .any(|ident| ident == name)
    }
}
