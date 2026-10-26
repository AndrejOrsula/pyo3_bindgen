//! Module emission (`Module::generate`): items in their fixed order (imports, type
//! variables, enums, classes, functions, properties, prelude, submodules), nested
//! companion modules, and async task support paths.

use super::{EmittedImport, GenerationState, Module, class_rust_ident, enum_rust_ident};
use crate::annotation::AnnotationFacts;
use crate::planning::PathQualification;
use crate::report::GeneratedCounts;
use crate::syntax::naming::{self, NameAllocator, SymbolKind};
use crate::syntax::{Class, FunctionImplementation, Ident, ImportMode, ImportModeView, Path};
use crate::{Config, Result};
use rustc_hash::{FxHashMap as HashMap, FxHashSet as HashSet};

#[must_use]
fn embedded_source_code_fn(
    source_code: Option<&str>,
    module_name: &str,
) -> proc_macro2::TokenStream {
    let Some(source_code) = source_code else {
        return proc_macro2::TokenStream::new();
    };
    let file_name = format!("{module_name}/__init__.py");
    let source_hash = crate::report::stable_hash(source_code.as_bytes());
    quote::quote! {
        /// Embed the Python source code of the module into the Python interpreter
        /// in order to enable the use of the generated Rust bindings.
        ///
        /// The source runs in a fresh module registered in `sys.modules`. An existing
        /// entry is reused only when it is a module whose `__pyo3_bindgen_embedded__`
        /// attribute holds this source's hash; any other entry fails with `ImportError`
        /// and is left untouched. If the source raises, the
        /// inserted module is removed again.
        pub fn pyo3_embed_python_source_code(py: ::pyo3::marker::Python<'_>) -> ::pyo3::PyResult<()> {
            let __pyo3_bindgen_modules = ::pyo3::types::PyAnyMethods::getattr(
                py.import(::pyo3::intern!(py, "sys"))?.as_any(),
                ::pyo3::intern!(py, "modules"),
            )?.cast_into::<::pyo3::types::PyDict>()?;
            let __pyo3_bindgen_name = #module_name;
            if let ::std::option::Option::Some(__pyo3_bindgen_existing) = ::pyo3::types::PyDictMethods::get_item(&__pyo3_bindgen_modules, __pyo3_bindgen_name)? {
                let __pyo3_bindgen_marker = ::pyo3::types::PyAnyMethods::getattr(
                    &__pyo3_bindgen_existing, ::pyo3::intern!(py, "__pyo3_bindgen_embedded__"),
                ).and_then(|__pyo3_bindgen_value| ::pyo3::types::PyAnyMethods::extract::<::std::string::String>(&__pyo3_bindgen_value));
                if __pyo3_bindgen_existing.cast::<::pyo3::types::PyModule>().is_ok()
                    && __pyo3_bindgen_marker.is_ok_and(|__pyo3_bindgen_value| __pyo3_bindgen_value == #source_hash)
                {
                    return ::std::result::Result::Ok(());
                }
                return ::std::result::Result::Err(::pyo3::exceptions::PyImportError::new_err(::std::format!(
                    "sys.modules already holds '{}', and it was not executed from this embedded source",
                    __pyo3_bindgen_name,
                )));
            }
            let __pyo3_bindgen_module = ::pyo3::types::PyModule::new(py, #module_name)?;
            ::pyo3::types::PyAnyMethods::setattr(__pyo3_bindgen_module.as_any(), ::pyo3::intern!(py, "__file__"), #file_name)?;
            ::pyo3::types::PyDictMethods::set_item(&__pyo3_bindgen_modules, __pyo3_bindgen_name, &__pyo3_bindgen_module)?;
            let __pyo3_bindgen_setup = (|| -> ::pyo3::PyResult<()> {
                let __pyo3_bindgen_builtins = py.import(::pyo3::intern!(py, "builtins"))?;
                let __pyo3_bindgen_code = ::pyo3::types::PyAnyMethods::call1(
                    &::pyo3::types::PyAnyMethods::getattr(
                        __pyo3_bindgen_builtins.as_any(),
                        ::pyo3::intern!(py, "compile"),
                    )?,
                    (#source_code, #file_name, "exec"),
                )?;
                ::pyo3::types::PyAnyMethods::call1(
                    &::pyo3::types::PyAnyMethods::getattr(
                        __pyo3_bindgen_builtins.as_any(),
                        ::pyo3::intern!(py, "exec"),
                    )?,
                    (__pyo3_bindgen_code, ::pyo3::types::PyModuleMethods::dict(&__pyo3_bindgen_module)),
                )?;
                ::pyo3::types::PyAnyMethods::setattr(
                    __pyo3_bindgen_module.as_any(),
                    ::pyo3::intern!(py, "__pyo3_bindgen_embedded__"),
                    #source_hash,
                )?;
                ::std::result::Result::Ok(())
            })();
            if let ::std::result::Result::Err(__pyo3_bindgen_error) = __pyo3_bindgen_setup {
                if ::pyo3::types::PyDictMethods::get_item(&__pyo3_bindgen_modules, __pyo3_bindgen_name)
                    .ok().flatten()
                    .is_some_and(|__pyo3_bindgen_current| ::pyo3::types::PyAnyMethods::is(&__pyo3_bindgen_current, &__pyo3_bindgen_module)) {
                    let _ = ::pyo3::types::PyDictMethods::del_item(&__pyo3_bindgen_modules, __pyo3_bindgen_name);
                }
                return ::std::result::Result::Err(__pyo3_bindgen_error);
            }
            ::std::result::Result::Ok(())
        }
    }
}

#[derive(Default)]
struct NestedRustModule {
    items: Vec<proc_macro2::TokenStream>,
    children: std::collections::BTreeMap<String, Self>,
}

impl NestedRustModule {
    fn insert(&mut self, path: &[String], item: proc_macro2::TokenStream) {
        if let Some((segment, rest)) = path.split_first() {
            self.children
                .entry(segment.clone())
                .or_default()
                .insert(rest, item);
        } else {
            self.items.push(item);
        }
    }

    #[must_use]
    fn tokens(self, name: &str) -> proc_macro2::TokenStream {
        let ident = syn::parse_str::<syn::Ident>(name)
            .expect("nested companion namespace segments are allocated Rust identifiers");
        let body = self.tokens_body();
        quote::quote! {
            pub mod #ident {
                #body
            }
        }
    }

    #[must_use]
    fn tokens_body(self) -> proc_macro2::TokenStream {
        let mut body = self.items.into_iter().collect::<proc_macro2::TokenStream>();
        for (child_name, child) in self.children {
            let child_ident = syn::parse_str::<syn::Ident>(&child_name)
                .expect("nested owner segments are allocated Rust identifiers");
            let child_items = child.tokens_body();
            body.extend(quote::quote! {
                pub mod #child_ident {
                    #child_items
                }
            });
        }
        body
    }
}

#[must_use]
fn async_task_type_path(
    support_ident: &syn::Ident,
    nested_module_depth: usize,
) -> proc_macro2::TokenStream {
    let mut path: syn::Path = syn::parse_quote!(#support_ident::Task);
    for _ in 0..nested_module_depth {
        path.segments.insert(0, syn::parse_quote!(super));
    }
    quote::quote! { #path }
}

impl Module {
    #[expect(clippy::too_many_arguments)]
    pub(crate) fn generate(
        &self,
        cfg: &Config,
        top_level_modules: &[Self],
        all_types: &[crate::planning::TypeBinding],
        all_classes: &HashMap<Path, &Class>,
        enum_types: &HashSet<Path>,
        emit_collection_wrapper: bool,
        import_mode: &ImportMode,
        state: &mut GenerationState<'_>,
    ) -> Result<proc_macro2::TokenStream> {
        let import_mode_view = ImportModeView::from(import_mode);
        let rust_module_path =
            naming::rust_path(&self.name, SymbolKind::Module).ok_or_else(|| {
                crate::PyBindgenError::CodegenError(format!(
                    "module '{}' cannot be represented as a Rust path",
                    self.name
                ))
            })?;
        let prepared = state
            .selected
            .and_then(|selected| selected.module(&self.name));
        if let Some(selected) = state.selected {
            selected.charge(1)?;
            if let Some(prepared) = &prepared {
                selected.charge(prepared.imports.len())?;
            }
        }
        let mut import_diagnostics = Vec::new();
        let emitted_imports = if let Some(prepared) = &prepared {
            import_diagnostics.clone_from(&prepared.import_diagnostics);
            prepared
                .imports
                .iter()
                .map(|import| EmittedImport {
                    import: &import.import,
                    resolved_python_origin: import.resolved_python_origin.clone(),
                    emitted_origin: import.emitted_origin.clone(),
                    alias: import.alias.clone(),
                    kind: import.kind,
                })
                .collect()
        } else if cfg.generate_imports {
            self.emitted_imports(cfg, top_level_modules, import_mode, &mut import_diagnostics)?
        } else {
            Vec::new()
        };
        state.diagnostics.extend(import_diagnostics.iter().cloned());
        let type_symbols =
            self.validate_type_namespace(cfg, &rust_module_path, &emitted_imports)?;
        let type_names =
            std::rc::Rc::new(std::cell::RefCell::new(type_symbols.into_name_allocator()));
        let mut builder_types = state.call_builders.then(|| std::rc::Rc::clone(&type_names));
        let literal_union_helpers = state.literal_unions.then(|| {
            std::rc::Rc::new(crate::typing::literal_union::HelperRegistry::new(
                std::rc::Rc::clone(&type_names),
            ))
        });
        let mut counts = GeneratedCounts::default();
        let mut output = proc_macro2::TokenStream::new();
        let mut signatures = Vec::new();
        let mut builder_decisions = Vec::new();
        let mut exports = Vec::new();
        let mut type_aliases = Vec::new();

        // Extra configuration for top-level modules
        let is_top_level = top_level_modules.contains(self);
        if is_top_level {
            output.extend(crate::syntax::lint_allowance());
        }

        // Documentation
        if cfg.generate_docs {
            if let Some(mut docstring) = self.docstring.clone() {
                crate::utils::text::format_docstring(&mut docstring);
                output.extend(quote::quote! {
                    #[doc = #docstring]
                });
            }
        }

        // Get the names of all functions to avoid name clashes
        let mut scoped_function_names = if cfg.generate_functions {
            NameAllocator::from_python_names(
                self.functions.iter().map(|function| function.name.name()),
                SymbolKind::Function,
            )
        } else {
            NameAllocator::default()
        };
        scoped_function_names
            .reserve_generated_module_values(cfg.generate_provenance, self.source_code.is_some());

        let local_types = if let Some(prepared) = &prepared {
            prepared.local_types.clone()
        } else {
            self.local_types(
                cfg,
                top_level_modules,
                all_types,
                enum_types,
                emit_collection_wrapper,
                &rust_module_path,
                &emitted_imports,
                state.selected,
                state.enum_alias_identity,
            )?
        }
        .with_typed_numpy(state.typed_numpy)
        .with_enum_alias_identity(state.enum_alias_identity)
        .with_literal_union_helpers(literal_union_helpers);
        if let Some(selected) = state.selected {
            if prepared.is_none() {
                selected.charge(emitted_imports.len().saturating_add(1))?;
                selected.remember_module(
                    self.name.clone(),
                    crate::emission::selected::PreparedModule {
                        imports: emitted_imports
                            .iter()
                            .map(|import| crate::emission::selected::PreparedImport {
                                import: import.import.clone(),
                                resolved_python_origin: import.resolved_python_origin.clone(),
                                emitted_origin: import.emitted_origin.clone(),
                                alias: import.alias.clone(),
                                kind: import.kind,
                            })
                            .collect(),
                        import_diagnostics,
                        local_types: local_types.clone(),
                    },
                );
            }
        }

        // Generate the module content
        let mut module_content = proc_macro2::TokenStream::new();
        // Imports
        for emitted_import in &emitted_imports {
            if state
                .selected
                .is_some_and(|selected| !selected.members.retains(&emitted_import.import.target))
            {
                continue;
            }
            let generated = emitted_import.import.generate(
                &rust_module_path,
                &emitted_import.emitted_origin,
                &emitted_import.alias,
            )?;
            if !generated.is_empty() {
                counts.imports += 1;
                module_content.extend(generated);
                exports.push(crate::syntax::common::function_definition::ExportDecision {
                    origin: emitted_import.emitted_origin.clone(),
                    target: rust_module_path.join(&Path::from(Ident::from_rs(
                        &emitted_import.alias.to_string(),
                    ))),
                    kind: crate::syntax::common::function_definition::ExportKind::Import,
                });
            }
        }
        // Type variables
        if cfg.generate_type_vars {
            for type_var in &self.type_vars {
                if state
                    .selected
                    .is_some_and(|selected| !selected.members.retains(&type_var.name))
                {
                    continue;
                }
                let generated = type_var.generate(cfg, state.diagnostics, &mut type_aliases);
                if !generated.is_empty() {
                    counts.type_vars += 1;
                    module_content.extend(generated);
                }
            }
        }
        // Enums
        if cfg.generate_enums {
            for py_enum in &self.enums {
                if state
                    .selected
                    .is_some_and(|selected| !selected.members.retains(&py_enum.name))
                {
                    continue;
                }
                let requested_entry = state
                    .enum_values
                    .and_then(|entries| entries.get(&py_enum.name.to_py()))
                    .filter(|entry| match &entry.family {
                        crate::enum_metadata::EnumFamily::FlagBits { .. } => state.flag_enum_values,
                        crate::enum_metadata::EnumFamily::OpenInteger
                        | crate::enum_metadata::EnumFamily::OpenString => state.open_enum_values,
                    });
                let value_entry = requested_entry.filter(|entry| {
                    entry.support == crate::enum_metadata::MetadataSupport::Supported
                });
                let generated = if let Some(entry) = value_entry {
                    py_enum.generate_with_values(cfg, entry)?
                } else {
                    py_enum.generate(cfg, import_mode, state.diagnostics)?
                };
                if !generated.is_empty() {
                    counts.enums += 1;
                    state.stats.emitted_enums.insert(py_enum.name.clone());
                    if let Some(entry) = requested_entry {
                        let (family, outcome, reason) = match (&entry.family, value_entry.is_some())
                        {
                            (crate::enum_metadata::EnumFamily::FlagBits { .. }, true) => {
                                ("flag_bits", "mapped", "mapped")
                            }
                            (crate::enum_metadata::EnumFamily::FlagBits { .. }, false) => {
                                ("flag_bits", "fallback", "unsupported_policy")
                            }
                            (crate::enum_metadata::EnumFamily::OpenInteger, true) => {
                                ("open_integer", "mapped", "mapped")
                            }
                            (crate::enum_metadata::EnumFamily::OpenInteger, false) => {
                                ("open_integer", "fallback", "unsupported_policy")
                            }
                            (crate::enum_metadata::EnumFamily::OpenString, true) => {
                                ("open_string", "mapped", "mapped")
                            }
                            (crate::enum_metadata::EnumFamily::OpenString, false) => {
                                ("open_string", "fallback", "unsupported_policy")
                            }
                        };
                        let mut rust_locations = Vec::new();
                        if let Some(type_ident) = enum_rust_ident(py_enum) {
                            rust_locations.push(crate::emission::OverloadAnalysisLocation {
                                bound_symbol: py_enum.name.to_py(),
                                rust_module: rust_module_path.to_py(),
                                scope: crate::analysis::RustScope::Module,
                                member: type_ident.to_string(),
                            });
                        }
                        for alias in py_enum.alias_rust_idents() {
                            rust_locations.push(crate::emission::OverloadAnalysisLocation {
                                bound_symbol: py_enum.name.to_py(),
                                rust_module: rust_module_path.to_py(),
                                scope: crate::analysis::RustScope::Module,
                                member: alias.to_string(),
                            });
                        }
                        rust_locations.sort();
                        rust_locations.dedup();
                        state
                            .stats
                            .enum_mappings
                            .push(crate::emission::EnumMappingDecision {
                                symbol: py_enum.name.to_py(),
                                family,
                                outcome,
                                reason,
                                rust_locations,
                            });
                    }
                    module_content.extend(generated);
                }
            }
        }
        let mut nested_namespace = NestedRustModule::default();

        // Classes
        if cfg.generate_classes {
            let empty_inherited_members = crate::syntax::class::InheritedMemberPlan::default();
            for class in &self.classes {
                let inherited_members = if class.uses_dedup_model(&import_mode_view) {
                    state.inherited_members.get(&class.name).ok_or_else(|| {
                        crate::PyBindgenError::CodegenError(format!(
                            "inherited-member planning invariant violated: no plan for deduplicated class '{}'",
                            class.name
                        ))
                    })?
                } else {
                    &empty_inherited_members
                };
                let generated = class.generate(
                    cfg,
                    &local_types,
                    enum_types,
                    state.diagnostics,
                    &import_mode_view,
                    all_classes,
                    inherited_members,
                    &mut signatures,
                    builder_types.as_deref(),
                    state.builder_names.as_ref(),
                    state.selected.map(|selected| &selected.members),
                    state.selected.map(|_| &mut builder_decisions),
                    state.explicit_none,
                    state.annotations,
                    state.async_adapters,
                )?;
                if !generated.is_empty() {
                    counts.classes += 1;
                    if let Some(result) = state
                        .enum_value_observations
                        .and_then(|observations| observations.get(&class.name.to_py()))
                    {
                        let (family, reason) = match result {
                            crate::live_enum_values::LiveEnumValuesResult::Recognized {
                                entry,
                                ..
                            } => match &entry.family {
                                crate::enum_metadata::EnumFamily::FlagBits { .. } => {
                                    ("flag_bits", "unsupported_value")
                                }
                                crate::enum_metadata::EnumFamily::OpenInteger => {
                                    ("open_integer", "unsupported_value")
                                }
                                crate::enum_metadata::EnumFamily::OpenString => {
                                    ("open_string", "unsupported_value")
                                }
                            },
                            crate::live_enum_values::LiveEnumValuesResult::Unsupported {
                                shape,
                                reason,
                            } => {
                                let family = if matches!(
                                    shape,
                                    crate::live_enum_values::EnumClassShape::Flag(_)
                                ) {
                                    "flag_bits"
                                } else {
                                    "open_integer"
                                };
                                let reason = match reason {
                                    crate::live_enum_values::UnsupportedReason::InvalidFlagBoundary
                                    | crate::live_enum_values::UnsupportedReason::FamilyClassMismatch => "unsupported_policy",
                                    _ => "unsupported_value",
                                };
                                (family, reason)
                            }
                            crate::live_enum_values::LiveEnumValuesResult::Unreadable
                            | crate::live_enum_values::LiveEnumValuesResult::OverLimit { .. } => {
                                ("open_integer", "metadata_unavailable")
                            }
                        };
                        let rust_locations = class_rust_ident(class)
                            .map(|ident| crate::emission::OverloadAnalysisLocation {
                                bound_symbol: class.name.to_py(),
                                rust_module: rust_module_path.to_py(),
                                scope: crate::analysis::RustScope::Module,
                                member: ident.to_string(),
                            })
                            .into_iter()
                            .collect();
                        state
                            .stats
                            .enum_mappings
                            .push(crate::emission::EnumMappingDecision {
                                symbol: class.name.to_py(),
                                family,
                                outcome: "fallback",
                                reason,
                                rust_locations,
                            });
                    }
                    if let Some(segments) = &class.nested_rust_segments {
                        if segments.len() >= 2 {
                            nested_namespace.insert(&segments[1..segments.len() - 1], generated);
                            let wrapper = segments.last().expect("non-empty nested path");
                            debug_assert_eq!(
                                class_rust_ident(class).as_ref().map(ToString::to_string),
                                Some(wrapper.clone())
                            );
                        }
                    } else {
                        module_content.extend(generated);
                    }
                }
            }
            if !state.async_adapters
                && (!nested_namespace.children.is_empty() || !nested_namespace.items.is_empty())
            {
                let companion = self
                    .classes
                    .iter()
                    .filter_map(|class| class.nested_rust_segments.as_ref())
                    .find_map(|segments| segments.first())
                    .expect("nested class has a companion namespace");
                module_content.extend(nested_namespace.tokens(companion));
                nested_namespace = NestedRustModule::default();
            }
        }
        // Functions
        if cfg.generate_functions {
            for function in &self.functions {
                let generated = if let Some(selected) = state.selected {
                    let async_return_handle = state.async_callable_handle(
                        &function.name.to_py(),
                        crate::annotation::AsyncRole::Callable,
                    );
                    selected
                        .members
                        .function(super::super::selected::SelectedFunctionContext {
                            function,
                            bound_owner: None,
                            cfg,
                            name_allocator: &mut scoped_function_names,
                            local_types: &local_types,
                            diagnostics: state.diagnostics,
                            import_mode: &import_mode_view,
                            policy: super::super::selected::SelectedFunctionPolicy {
                                call_builders: state.call_builders,
                                explicit_none: state.explicit_none,
                                annotations: state.annotations,
                                async_return_handle,
                            },
                        })?
                } else {
                    let observations = state.annotations.and_then(|facts| {
                        facts.get_selected_callable(
                            &function.name.to_py(),
                            function.annotation_kind(),
                        )
                    });
                    function.generate(
                        cfg,
                        &mut scoped_function_names,
                        &local_types,
                        state.diagnostics,
                        &import_mode_view,
                        crate::syntax::function::FunctionGenerationPolicy {
                            call_builders: state.call_builders,
                            explicit_none: state.explicit_none,
                            observations,
                            signature_ordinal: None,
                            rust_name_override: None,
                            async_return_handle: state.async_callable_handle(
                                &function.name.to_py(),
                                crate::annotation::AsyncRole::Callable,
                            ),
                        },
                    )?
                };
                let (generated, observed) = generated
                    .into_function()
                    .expect("Methods in modules are not possible");
                if !generated.is_empty() {
                    counts.functions += 1;
                    module_content.extend(generated);
                    signatures.extend(
                        observed.into_iter().map(
                            crate::syntax::common::function_definition::EmittedSignature::module,
                        ),
                    );
                }
            }
            if let Some(facts) = state.annotations {
                let module_overload_groups = facts.overload_emission_groups().iter().filter(|group| {
                    matches!(
                        &group.owner,
                        crate::overload::CallableOwner::Module(owner) if owner == &self.name.to_py()
                    )
                });
                for group in module_overload_groups {
                    if state.selected.is_some_and(|selected| {
                        !selected.members.retains(&Path::from_py(&group.path))
                    }) {
                        continue;
                    }
                    for overload in &group.signatures {
                        let rust_name = crate::overload::allocate_overload_name(
                            &overload.function,
                            overload.ordinal,
                            &mut scoped_function_names,
                        );
                        let generated = overload.function.generate(
                            cfg,
                            &mut scoped_function_names,
                            &local_types,
                            state.diagnostics,
                            &import_mode_view,
                            crate::syntax::function::FunctionGenerationPolicy {
                                call_builders: state.call_builders,
                                explicit_none: state.explicit_none,
                                observations: Some(&overload.observations),
                                signature_ordinal: Some(overload.ordinal),
                                rust_name_override: Some(rust_name),
                                async_return_handle: false,
                            },
                        )?;
                        let FunctionImplementation::Function(generated, observed) = generated
                        else {
                            return Err(crate::PyBindgenError::CodegenError(format!(
                                "module overload '{}' has a method-shaped signature",
                                group.path
                            )));
                        };
                        if !generated.is_empty() {
                            counts.functions += 1;
                            module_content.extend(generated);
                            signatures.extend(
                                observed.into_iter().map(
                                    crate::syntax::common::function_definition::EmittedSignature::module,
                                ),
                            );
                        }
                    }
                }
            }
        }
        // Properties
        if cfg.generate_properties {
            for property in &self.properties {
                let generated = if let Some(selected) = state.selected {
                    selected.members.property(
                        property,
                        &self.name,
                        cfg,
                        &mut scoped_function_names,
                        &local_types,
                        crate::syntax::selected::SelectedPropertyPolicy {
                            import_mode: &import_mode_view,
                            explicit_none: state.explicit_none,
                            annotations: state.annotations,
                            async_adapters: state.async_adapters,
                        },
                    )?
                } else {
                    let property_annotations =
                        crate::syntax::property::PropertyAnnotationPolicy::from_facts(
                            state.annotations,
                            &property.name.to_py(),
                            state.explicit_none,
                        )
                        .with_async_getter_handle(
                            state.async_callable_handle(
                                &property.name.to_py(),
                                crate::annotation::AsyncRole::Getter,
                            ),
                        );
                    property.generate(
                        cfg,
                        &mut scoped_function_names,
                        &local_types,
                        &import_mode_view,
                        property_annotations,
                    )?
                };
                let (generated, observed) = generated
                    .into_function()
                    .expect("Methods in modules are not possible");
                if !generated.is_empty() {
                    counts.properties += 1;
                    module_content.extend(generated);
                    signatures.extend(
                        observed.into_iter().map(
                            crate::syntax::common::function_definition::EmittedSignature::module,
                        ),
                    );
                }
            }
        }
        scoped_function_names.validate_resolutions()?;
        if let Some(builder_types) = builder_types.as_mut() {
            for import in &emitted_imports {
                if import.kind.is_value() {
                    scoped_function_names.reserve_ident(&import.alias);
                }
            }
            let mut selected_builder_names = std::collections::BTreeMap::new();
            if state.selected.is_some() && cfg.generate_functions {
                for function in &self.functions {
                    let Some(ident) = scoped_function_names.resolved(function.name.name()) else {
                        continue;
                    };
                    let stem = crate::syntax::call_builder::name_stem(&ident);
                    let entry = scoped_function_names.allocate(&format!("{stem}_builder"));
                    let builder = builder_types.borrow_mut().allocate(&format!("{stem}Call"));
                    selected_builder_names.insert(function.name.clone(), (entry, builder));
                }
            }
            for observed in &signatures {
                if !observed.locations.iter().any(|location| {
                    matches!(
                        location,
                        crate::syntax::common::function_definition::MemberLocation::Module
                    )
                }) {
                    continue;
                }
                let signature = &observed.signature;
                let Some(shape) = &signature.call_builder else {
                    continue;
                };
                if let Some(selected) = state.selected {
                    // Charge the selected candidate before retaining any builder facts.
                    selected
                        .members
                        .charge(shape.builder_observation_nodes(1))?;
                }
                let (entry, builder) = if state.selected.is_some() {
                    selected_builder_names
                        .get(&signature.member)
                        .cloned()
                        .ok_or_else(|| {
                            crate::PyBindgenError::CodegenError(format!(
                                "selected module builder has no full name reservation for '{}'",
                                signature.member
                            ))
                        })?
                } else {
                    let stem = crate::syntax::call_builder::name_stem(&signature.ident);
                    (
                        scoped_function_names.allocate(&format!("{stem}_builder")),
                        builder_types.borrow_mut().allocate(&format!("{stem}Call")),
                    )
                };
                let crate::syntax::call_builder::BuilderParts {
                    definition,
                    declaration,
                    body,
                    setters,
                    ..
                } = shape.emit(
                    signature,
                    &builder,
                    &entry,
                    None,
                    if state.selected.is_some() {
                        crate::syntax::call_builder::BuilderObservation::RecordManifestObservations
                    } else {
                        crate::syntax::call_builder::BuilderObservation::CodeOnly
                    },
                )?;
                if state.selected.is_some() {
                    builder_decisions.push(
                        crate::syntax::common::function_definition::BuilderDecision {
                            bound_member: observed.bound_member.clone(),
                            signature: signature.clone(),
                            type_ident: builder.clone(),
                            entry_ident: entry.clone(),
                            rust_module_segments: Vec::new(),
                            class: None,
                            locations: vec![
                                crate::syntax::common::function_definition::MemberLocation::Module,
                            ],
                            setters,
                            parameters: shape.builder_parameters(),
                            dispatcher: shape.dispatcher.clone(),
                        },
                    );
                }
                module_content.extend(quote::quote! { #definition pub #declaration { #body } });
            }
        }
        // Prelude. Generated after functions/properties so aliases allocated by the
        // naming plan are re-exported instead of their original colliding names.
        if cfg.generate_preludes {
            module_content.extend(self.generate_prelude(
                cfg,
                &scoped_function_names,
                &emitted_imports,
                &rust_module_path,
                &mut exports,
                state.selected.map(|selected| &selected.members),
            ));
        }
        // Literal-union helpers belong to this exact Rust module namespace. The registry
        // is shared by module functions, classes, properties, and forwarders, so each
        // canonical mapping emits once and cannot collide with ordinary type names or
        // call-builder helpers.
        // Keep the registry intact across adaptive candidate renders. The same
        // parsed module may be rendered more than once before selection.
        if !state.async_adapters {
            for (ident, plan) in local_types.literal_union_helpers() {
                if let Some(selected) = state.selected {
                    selected.charge(1 + plan.variant_count())?;
                }
                module_content.extend(plan.emit(&ident));
            }
        }

        // Submodules
        if cfg.traverse_submodules {
            for module in &self.submodules {
                let generated = module.generate(
                    cfg,
                    top_level_modules,
                    all_types,
                    all_classes,
                    enum_types,
                    emit_collection_wrapper,
                    import_mode,
                    state,
                )?;
                if !generated.is_empty() {
                    counts.submodules += 1;
                    module_content.extend(generated);
                }
            }
        }

        if state
            .selected
            .is_some_and(|selected| !selected.members.retains(&self.name))
        {
            return Ok(proc_macro2::TokenStream::new());
        }

        // Embed the source code if the module was parsed directly from source code
        let embed_source_code_fn =
            embedded_source_code_fn(self.source_code.as_deref(), &self.name.to_py());
        let provenance = if cfg.generate_provenance {
            let generator_version = env!("CARGO_PKG_VERSION");
            let module_name = self.name.to_py();
            let input_hash = match state.stats.input_hashes.get(&self.name) {
                Some(input_hash) => input_hash.clone(),
                None => self.input_hash()?,
            };
            // Memoize the (potentially whole-subtree-serializing) input hash so
            // `collect_report_entries` reuses it instead of recomputing. First writer
            // wins so a hypothetical name collision cannot diverge from the value
            // emitted into the provenance tokens below.
            state
                .stats
                .input_hashes
                .entry(self.name.clone())
                .or_insert_with(|| input_hash.clone());
            // A module that puts its own `str` type at module scope (e.g. `builtins`'s
            // newtype) shadows the primitive, so `&str` would bind to that item (E0308).
            // Two things land at module scope: the module's own generated items
            // (`declares_item_named`) *and* generated re-export aliases (`use ... as str;`),
            // the latter in the type namespace for every non-value kind. Qualify the
            // provenance consts iff either names `str`, so every other module's bytes are
            // unchanged (no corpus module aliases or declares a type named `str`).
            let str_shadowed = self.declares_item_named("str")
                || emitted_imports.iter().any(|emitted_import| {
                    !emitted_import.kind.is_value() && emitted_import.alias == "str"
                });
            let str_ty: syn::Type = if str_shadowed {
                syn::parse_quote!(&::core::primitive::str)
            } else {
                syn::parse_quote!(&str)
            };
            quote::quote! {
                #[doc(hidden)]
                pub const PYO3_BINDGEN_GENERATOR_VERSION: #str_ty = #generator_version;
                #[doc(hidden)]
                pub const PYO3_BINDGEN_MODULE_NAME: #str_ty = #module_name;
                #[doc(hidden)]
                pub const PYO3_BINDGEN_INPUT_HASH: #str_ty = #input_hash;
            }
        } else {
            proc_macro2::TokenStream::new()
        };

        // Finalize the module with its content
        let name = self.name.name();
        let module_ident: syn::Ident = if let Some(ident) =
            naming::rust_ident(name, SymbolKind::Module)
        {
            if TryInto::<syn::Ident>::try_into(name).is_err() {
                crate::report::warn(
                    state.diagnostics,
                    "module_invalid_ident_renamed",
                    self.name.to_py(),
                    format!(
                        "Module '{}' is an invalid Rust ident for a module name. Renamed to '{ident}'.",
                        self.name,
                    ),
                );
            }
            ident
        } else {
            crate::report::warn(
                state.diagnostics,
                "module_invalid_ident_skipped",
                self.name.to_py(),
                format!(
                    "Module '{}' is an invalid Rust ident for a module name. Renaming failed. Bindings will not be generated.",
                    self.name
                ),
            );
            return Ok(proc_macro2::TokenStream::new());
        };
        if state.async_adapters {
            let async_facts = state
                .annotations
                .expect("async option retains annotation facts");
            let mut helper_tokens = proc_macro2::TokenStream::new();
            let mut support_ident = None;
            let mut class_name_allocators = HashMap::<Path, NameAllocator>::default();
            let mut emitted_async_helpers = std::collections::BTreeSet::new();
            let mut helper_classes = all_classes.values().copied().collect::<Vec<_>>();
            helper_classes.sort_by(|left, right| left.name.cmp(&right.name));
            for emitted in &signatures {
                if emitted.signature.signature_ordinal.is_some() || emitted.locations.is_empty() {
                    continue;
                }
                if matches!(
                    &emitted.signature.result,
                    crate::syntax::common::function_definition::SignatureResult::Constructor
                ) {
                    continue;
                }
                let target_class = match emitted.locations.first().expect("checked location") {
                    crate::syntax::common::function_definition::MemberLocation::Module => None,
                    crate::syntax::common::function_definition::MemberLocation::Inherent { .. }
                    | crate::syntax::common::function_definition::MemberLocation::Trait(_)
                    | crate::syntax::common::function_definition::MemberLocation::TraitImplementation {
                        ..
                    } => Some(emitted.bound_member.parent().unwrap_or_default()),
                };
                let role = match emitted.signature.kind {
                    crate::syntax::common::function_definition::MemberKind::Callable(_) => {
                        crate::annotation::AsyncRole::Callable
                    }
                    crate::syntax::common::function_definition::MemberKind::Getter => {
                        crate::annotation::AsyncRole::Getter
                    }
                    crate::syntax::common::function_definition::MemberKind::Setter => continue,
                };
                let source = emitted.signature.member.to_py();
                let bound_source = emitted.bound_member.to_py();
                let fact = target_class
                    .as_ref()
                    .and_then(|class_path| all_classes.get(class_path))
                    .and_then(|_| {
                        Class::async_callable_for_member(&bound_source, role, async_facts)
                    })
                    .or_else(|| async_facts.get_async_callable(&source, role));
                let Some(fact) = fact else {
                    continue;
                };
                let helper_identity = (
                    source.clone(),
                    emitted.bound_member.to_py(),
                    target_class.clone(),
                    emitted.signature.ident.to_string(),
                    role,
                );
                if !emitted_async_helpers.insert(helper_identity) {
                    continue;
                }
                let raw_ident = &emitted.signature.ident;
                let raw_base = raw_ident.to_string();
                let raw_base = raw_base.strip_prefix("r#").unwrap_or(&raw_base);
                let (helper_ident, helper_location, owner_ident) =
                    if let Some(class_path) = &target_class {
                        let class = self.classes.iter().find(|class| &class.name == class_path);
                        let Some(class) = class else { continue };
                        let allocator = class_name_allocators
                            .entry(class_path.clone())
                            .or_insert_with(|| class.member_name_allocator(cfg, &import_mode_view));
                        let helper_ident = allocator.allocate(&format!("{raw_base}_task"));
                        let owner_ident = class_rust_ident(class).ok_or_else(|| {
                            crate::PyBindgenError::CodegenError(format!(
                                "async helper owner '{}' cannot be represented as a Rust type",
                                class.name
                            ))
                        })?;
                        (
                            helper_ident,
                            crate::syntax::common::function_definition::MemberLocation::Inherent {
                                class: owner_ident.clone(),
                                delegate: None,
                            },
                            Some(owner_ident),
                        )
                    } else {
                        (
                            scoped_function_names.allocate(&format!("{raw_base}_task")),
                            crate::syntax::common::function_definition::MemberLocation::Module,
                            None,
                        )
                    };
                let helper_class = target_class
                    .as_ref()
                    .and_then(|path| self.classes.iter().find(|class| &class.name == path));
                let nested_module_depth = helper_class
                    .and_then(|class| class.nested_rust_segments.as_ref())
                    .map_or(0, |segments| segments.len().saturating_sub(1));
                let helper_local_types = helper_class
                    .and_then(|class| {
                        class.nested_rust_segments.as_ref().map(|segments| {
                            local_types
                                .in_nested_module(segments.len().saturating_sub(1), &class.name)
                        })
                    })
                    .unwrap_or_else(|| local_types.clone())
                    .scoped_to(Path::from_py(&fact.source_module));
                let task_support_ident = support_ident
                    .get_or_insert_with(|| {
                        let mut type_names = type_names.borrow_mut();
                        type_names.reserve_allocator(&scoped_function_names);
                        type_names.allocate("__pyo3_bindgen_async")
                    })
                    .clone();
                let helper_parameters = emitted
                    .signature
                    .parameters
                    .iter()
                    .map(|(ident, ty)| {
                        quote::quote! { #ident: #ty, }
                    })
                    .collect::<proc_macro2::TokenStream>();
                let args = emitted
                    .signature
                    .parameters
                    .iter()
                    .map(|(ident, _)| ident)
                    .collect::<Vec<_>>();
                let coroutine_creation = if emitted.signature.receiver {
                    quote::quote! { self.#raw_ident(py, #(#args),*) }
                } else if owner_ident.is_some() {
                    quote::quote! { Self::#raw_ident(py, #(#args),*) }
                } else {
                    quote::quote! { #raw_ident(py, #(#args),*) }
                };
                let return_none_value =
                    AnnotationFacts::is_none_value_declaration(&fact.observation);
                let explicit_none = state.explicit_none
                    && (return_none_value
                        || (matches!(fact.awaited_type, crate::planning::Type::PyNone)
                            && AnnotationFacts::is_parsed_declaration(&fact.observation)));
                let typed_numpy_spelling = AnnotationFacts::typed_numpy_spelling(&fact.observation);
                let literal_union_spelling =
                    AnnotationFacts::literal_union_spelling(&fact.observation);
                let literal_union_fallback =
                    AnnotationFacts::literal_union_fallback(&fact.observation);
                let return_annotation = if return_none_value {
                    crate::planning::Type::PyNone
                } else if helper_local_types.typed_numpy() {
                    typed_numpy_spelling.map_or_else(
                        || fact.awaited_type.clone(),
                        |spelling| {
                            crate::planning::Type::from_typed_numpy_spelling(spelling)
                                .unwrap_or_else(|| {
                                    crate::planning::Type::Other(spelling.to_owned())
                                })
                        },
                    )
                } else {
                    fact.awaited_type.clone()
                };
                let literal_union_result = literal_union_spelling
                    .filter(|spelling| {
                        helper_local_types.literal_unions_enabled()
                            && !crate::syntax::function::literal_spelling_has_local_shadow(
                                spelling,
                                &helper_local_types,
                            )
                    })
                    .map(crate::typing::literal_union::parse_static);
                let lowered = match literal_union_result {
                    Some(Ok(plan)) if plan.uses_helper() => {
                        let ident = helper_local_types
                            .literal_union_helper(plan.clone())
                            .expect("enabled literal unions allocate a module helper");
                        return_annotation.into_rs_literal_union_observed(
                            &helper_local_types,
                            &ident,
                            &plan,
                            false,
                        )
                    }
                    literal_union_result => {
                        let lowered = if explicit_none {
                            return_annotation.into_rs_owned_observed_with_explicit_none(
                                &helper_local_types,
                                true,
                            )
                        } else {
                            return_annotation.into_rs_owned_observed(&helper_local_types)
                        };
                        if helper_local_types.literal_unions_enabled() {
                            if let Some(reason) = literal_union_fallback
                                .or_else(|| literal_union_result.and_then(std::result::Result::err))
                            {
                                crate::planning::Type::mark_literal_union_fallback(lowered, reason)
                            } else {
                                lowered
                            }
                        } else {
                            lowered
                        }
                    }
                };
                let result_type = lowered.tokens.clone();
                let result_conversion = if explicit_none
                    && (return_none_value
                        || matches!(fact.awaited_type, crate::planning::Type::PyNone))
                {
                    quote::quote! {
                        if ::pyo3::types::PyAnyMethods::is_none(&value) {
                            ::std::result::Result::Ok(())
                        } else {
                            ::std::result::Result::Err(::pyo3::exceptions::PyTypeError::new_err(
                                "expected Python None for an explicitly declared None awaited return",
                            ))
                        }
                    }
                } else {
                    quote::quote! {
                        ::pyo3::types::PyAnyMethods::extract(&value)
                            .map_err(::pyo3::PyErr::from)
                    }
                };
                let task_path = async_task_type_path(&task_support_ident, nested_module_depth);
                let emitted_helper = crate::typing::async_task::emit_task_helper(
                    &helper_ident,
                    &Ident::from_py("event_loop").try_into()?,
                    emitted.signature.receiver,
                    &helper_parameters,
                    &coroutine_creation,
                    &task_path,
                    &result_type,
                    &result_conversion,
                );
                if let Some(owner_ident) = owner_ident {
                    let implementation = quote::quote! { impl #owner_ident { #emitted_helper } };
                    if let Some(class) = helper_class {
                        if let Some(segments) = &class.nested_rust_segments {
                            let path = segments[1..segments.len().saturating_sub(1)].to_vec();
                            nested_namespace.insert(&path, implementation);
                        } else {
                            helper_tokens.extend(implementation);
                        }
                    } else {
                        helper_tokens.extend(implementation);
                    }
                } else {
                    helper_tokens.extend(emitted_helper);
                }
                let symbol_kind = match emitted.signature.kind {
                    crate::syntax::common::function_definition::MemberKind::Callable(kind) => {
                        match kind {
                            crate::annotation::CallableKind::Function => {
                                crate::analysis::SymbolKind::Function
                            }
                            crate::annotation::CallableKind::Method => {
                                crate::analysis::SymbolKind::Method
                            }
                            crate::annotation::CallableKind::Closure => {
                                crate::analysis::SymbolKind::Closure
                            }
                        }
                    }
                    crate::syntax::common::function_definition::MemberKind::Getter => {
                        crate::analysis::SymbolKind::Property
                    }
                    crate::syntax::common::function_definition::MemberKind::Setter => continue,
                };
                let parameter_facts = match emitted.signature.kind {
                    crate::syntax::common::function_definition::MemberKind::Callable(kind) => {
                        async_facts.get_callable(&fact.source_path, kind)
                    }
                    crate::syntax::common::function_definition::MemberKind::Getter
                    | crate::syntax::common::function_definition::MemberKind::Setter => None,
                };
                let parameters = emitted
                    .signature
                    .parameters
                    .iter()
                    .enumerate()
                    .map(
                        |(index, (ident, ty))| crate::emission::AsyncTaskAnalysisParameter {
                            source_ordinal: parameter_facts
                                .and_then(|observations| observations.bindings.get(index))
                                .and_then(|binding| binding.original),
                            parameter_ordinal: index,
                            helper_ident: ident.to_string(),
                            lowered_type: ty.clone(),
                        },
                    )
                    .collect();
                let module_path = emitted
                    .rust_module
                    .clone()
                    .unwrap_or_else(|| rust_module_path.to_rs());
                state
                    .stats
                    .async_tasks
                    .push(crate::emission::AsyncTaskAnalysisDecision {
                        source: fact.source_path.clone(),
                        symbol_kind,
                        bound_symbol: emitted.bound_member.to_py(),
                        declaring_member: emitted.declaring_class.as_ref().map(Path::to_py),
                        rust_module: module_path.clone(),
                        awaited_type: fact.awaited_type.clone(),
                        annotation: fact.observation.clone(),
                        lowered_type: lowered.clone(),
                        helper_locations: vec![crate::emission::AsyncTaskAnalysisLocation {
                            bound_symbol: emitted.bound_member.to_py(),
                            rust_module: module_path.clone(),
                            helper_member: helper_ident.to_string(),
                            location: helper_location,
                            parameters,
                        }],
                    });

                // Deduplicated descendants inherit the declaring trait method through
                // their supertrait chain. Add a matching inherent adapter on each
                // emitted descendant so the adapter follows the ordinary forwarding
                // surface and does not require callers to import a parent trait.
                // Static and class methods are emitted as inherent items, not trait
                // members, and cannot use this receiver-based forwarding path.
                if !emitted.signature.receiver {
                    continue;
                }
                let Some(source_class) = emitted.signature.member.parent() else {
                    continue;
                };
                let member_name = emitted.signature.member.name().as_py();
                let Some(base_trait_path) = crate::syntax::class::methods_trait_path(
                    &source_class,
                    &helper_local_types,
                    enum_types,
                ) else {
                    continue;
                };
                for derived in &helper_classes {
                    if derived.name == source_class
                        || !derived.uses_dedup_model(&import_mode_view)
                        || !derived.base_classes.contains(&source_class)
                        || state
                            .inherited_members
                            .get(&derived.name)
                            .and_then(|plan| plan.winner(member_name))
                            .is_some_and(|winner| winner != &source_class)
                        || derived
                            .methods
                            .iter()
                            .any(|method| method.name.name().as_py() == member_name)
                        || derived
                            .properties
                            .iter()
                            .any(|property| property.name.name().as_py() == member_name)
                        || state
                            .selected
                            .is_some_and(|selected| !selected.members.retains(&derived.name))
                    {
                        continue;
                    }
                    let allocator = class_name_allocators
                        .entry(derived.name.clone())
                        .or_insert_with(|| derived.member_name_allocator(cfg, &import_mode_view));
                    let inherited_helper_ident = allocator.allocate(&format!("{raw_base}_task"));
                    let Some((_, derived_emitted_rust_path, _)) = Self::resolve_emitted_rust_path(
                        top_level_modules,
                        &derived.name,
                        cfg,
                        import_mode,
                        &mut Vec::new(),
                        &mut Vec::new(),
                    )?
                    else {
                        return Err(crate::PyBindgenError::CodegenError(format!(
                            "async helper owner '{}' has no emitted Rust path",
                            derived.name
                        )));
                    };
                    let inherited_owner_ident: syn::Ident =
                        derived_emitted_rust_path.name().try_into().map_err(|_| {
                            crate::PyBindgenError::CodegenError(format!(
                                "async helper owner '{}' cannot be represented as a Rust type",
                                derived.name
                            ))
                        })?;
                    let inherited_rust_module = derived_emitted_rust_path
                        .parent()
                        .unwrap_or_default()
                        .to_rs();
                    let derived_rust_path = rust_module_path
                        .relative_to(&derived_emitted_rust_path, PathQualification::Minimal);
                    let inherited_impl_type: syn::Path = (&derived_rust_path).try_into()?;
                    let inherited_creation = quote::quote! {
                        #base_trait_path::#raw_ident(self, py, #(#args),*)
                    };
                    let inherited_helper = crate::typing::async_task::emit_task_helper(
                        &inherited_helper_ident,
                        &Ident::from_py("event_loop").try_into()?,
                        true,
                        &helper_parameters,
                        &inherited_creation,
                        &task_path,
                        &result_type,
                        &result_conversion,
                    );
                    let inherited_implementation = quote::quote! {
                        impl #inherited_impl_type { #inherited_helper }
                    };
                    helper_tokens.extend(inherited_implementation);
                    let inherited_bound_member = derived
                        .name
                        .join(&Path::from(emitted.signature.member.name().clone()));
                    let inherited_parameters = emitted
                        .signature
                        .parameters
                        .iter()
                        .enumerate()
                        .map(
                            |(index, (ident, ty))| crate::emission::AsyncTaskAnalysisParameter {
                                source_ordinal: parameter_facts
                                    .and_then(|observations| observations.bindings.get(index))
                                    .and_then(|binding| binding.original),
                                parameter_ordinal: index,
                                helper_ident: ident.to_string(),
                                lowered_type: ty.clone(),
                            },
                        )
                        .collect();
                    state
                        .stats
                        .async_tasks
                        .push(crate::emission::AsyncTaskAnalysisDecision {
                            source: fact.source_path.clone(),
                            symbol_kind,
                            bound_symbol: inherited_bound_member.to_py(),
                            declaring_member: Some(source_class.to_py()),
                            rust_module: inherited_rust_module.clone(),
                            awaited_type: fact.awaited_type.clone(),
                            annotation: fact.observation.clone(),
                            lowered_type: lowered.clone(),
                            helper_locations: vec![crate::emission::AsyncTaskAnalysisLocation {
                                bound_symbol: inherited_bound_member.to_py(),
                                rust_module: inherited_rust_module,
                                helper_member: inherited_helper_ident.to_string(),
                                location:
                                    crate::syntax::common::function_definition::MemberLocation::Inherent {
                                        class: inherited_owner_ident,
                                        delegate: None,
                                    },
                                parameters: inherited_parameters,
                            }],
                        });
                }
            }
            if let Some(support_ident) = support_ident {
                module_content.extend(crate::typing::async_task::emit_task_support(&support_ident));
                if !helper_tokens.is_empty() {
                    module_content.extend(helper_tokens);
                }
            }
        }
        if state.async_adapters {
            for (ident, plan) in local_types.literal_union_helpers() {
                if let Some(selected) = state.selected {
                    selected.charge(1 + plan.variant_count())?;
                }
                module_content.extend(plan.emit(&ident));
            }
            if !nested_namespace.children.is_empty() || !nested_namespace.items.is_empty() {
                let companion = self
                    .classes
                    .iter()
                    .filter_map(|class| class.nested_rust_segments.as_ref())
                    .find_map(|segments| segments.first())
                    .expect("nested class has a companion namespace");
                module_content.extend(nested_namespace.tokens(companion));
            }
        }
        output.extend(quote::quote! {
            pub mod #module_ident {
                #provenance
                #embed_source_code_fn
                #module_content
            }
        });

        state.stats.emitted_modules.insert(self.name.clone());
        state.stats.counts.insert(self.name.clone(), counts);
        state.stats.signatures.push(
            crate::syntax::common::function_definition::ModuleSignatures {
                module: rust_module_path,
                signatures,
                builders: builder_decisions,
                exports,
                type_aliases,
            },
        );

        Ok(output)
    }
}

#[cfg(test)]
mod tests {
    use super::embedded_source_code_fn;

    #[test]
    fn embedded_source_uses_fully_qualified_pyo3_paths() {
        let generated = embedded_source_code_fn(Some("pass"), "test_module").to_string();
        let pyo3_paths = generated.matches("pyo3 ::").count();
        let absolute_pyo3_paths = generated.matches(":: pyo3 ::").count();
        assert_eq!(pyo3_paths, absolute_pyo3_paths, "{generated}");
        assert_eq!(
            generated.matches("std ::").count(),
            generated.matches(":: std ::").count(),
            "{generated}"
        );
        // User modules may define `Some`, `Ok`, or `Err`; the helper must never name them bare.
        for constructor in ["Some (", "Ok (", "Err ("] {
            assert_eq!(
                generated.matches(constructor).count(),
                generated.matches(&format!(":: {constructor}")).count(),
                "{constructor:?} must be fully qualified: {generated}"
            );
        }
        syn::parse2::<syn::File>(embedded_source_code_fn(Some("pass"), "test_module"))
            .expect("the emitted helper must be valid Rust syntax");
        for contract in [
            "__pyo3_bindgen_embedded__",
            "sys.modules already holds",
            "is_ok_and",
            "__pyo3_bindgen_existing . cast :: < :: pyo3 :: types :: PyModule > () . is_ok () && __pyo3_bindgen_marker",
            "del_item",
        ] {
            assert!(
                generated.contains(contract),
                "missing {contract:?}: {generated}"
            );
        }
    }
}
