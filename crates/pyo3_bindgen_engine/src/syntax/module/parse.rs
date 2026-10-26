//! Live module acquisition: module-dictionary lookups and `Module::parse*`.

use super::{Module, PreludeExtraction};
use crate::annotation::AnnotationFacts;
use crate::report::DomainDiagnostic;
use crate::selection::acquisition::DescendantScope;
use crate::syntax::{
    AttributeVariant, Class, Function, FunctionType, Ident, Import, ImportClassification, Path,
    Property, PropertyOwner, PyEnum, PyEnumParse, TypeVar,
};
use crate::{Config, Result};
use itertools::Itertools;
use pyo3::prelude::*;
use rustc_hash::FxHashSet as HashSet;

/// Read an object's defining module without stringifying malformed metadata or
/// turning a failing callable metadata lookup into an invented empty origin.
/// Ordinary values may lack `__module__`; preserve their existing empty-origin
/// behavior on `AttributeError`. Callable `None` means that the owner path is the
/// only available lookup address.
pub(crate) fn live_attribute_module_path(
    py: Python<'_>,
    attr: &Bound<'_, PyAny>,
    attr_type: &Bound<'_, pyo3::types::PyType>,
    owner_name: &Path,
) -> Result<Path> {
    let requires_module = attr_type
        .is_subclass_of::<pyo3::types::PyType>()
        .unwrap_or(false)
        || attr.is_instance_of::<pyo3::types::PyFunction>()
        || attr.is_instance_of::<pyo3::types::PyCFunction>();
    let module = match attr.getattr(pyo3::intern!(py, "__module__")) {
        Ok(module) if module.is_none() => {
            if AttributeVariant::allows_unavailable_module_origin(py, attr, attr_type)? {
                return Ok(owner_name.clone());
            }
            return Err(pyo3::exceptions::PyTypeError::new_err(
                "defining-module metadata '__module__' must be a string",
            )
            .into());
        }
        Ok(module) if module.is_instance_of::<pyo3::types::PyString>() => {
            module.extract::<String>()?
        }
        Ok(_) => {
            return Err(pyo3::exceptions::PyTypeError::new_err(
                "defining-module metadata '__module__' must be a string",
            )
            .into());
        }
        Err(error)
            if !requires_module
                && error.is_instance_of::<pyo3::exceptions::PyAttributeError>(py) =>
        {
            String::new()
        }
        Err(error) => return Err(error.into()),
    };
    Path::from_live_metadata(&module)
}

struct DirectMemberParseContext<'a, 'py> {
    cfg: &'a Config,
    module: &'a Bound<'py, PyModule>,
    name: &'a Path,
    facts: &'a mut AnnotationFacts,
    options: &'a crate::GenerationOptions,
    enum_observations: &'a mut Vec<(String, crate::live_enum_values::LiveEnumValuesResult)>,
    remaining_members: &'a mut usize,
    diagnostics: &'a std::cell::RefCell<Vec<DomainDiagnostic>>,
    attr_names: Vec<Ident>,
    prelude: PreludeExtraction<'py>,
    submodules_to_process: HashSet<Ident>,
}

struct DirectMemberProducts<'py> {
    prelude: PreludeExtraction<'py>,
    imports: Vec<Import>,
    conflicting_imports: Vec<Import>,
    enums: Vec<PyEnum>,
    classes: Vec<Class>,
    type_vars: Vec<TypeVar>,
    functions: Vec<Function>,
    properties: Vec<Property>,
    submodules_to_process: HashSet<Ident>,
}

struct SubmoduleParseContext<'a, 'py> {
    cfg: &'a Config,
    module: &'a Bound<'py, PyModule>,
    name: &'a Path,
    facts: &'a mut AnnotationFacts,
    options: &'a crate::GenerationOptions,
    enum_observations: &'a mut Vec<(String, crate::live_enum_values::LiveEnumValuesResult)>,
    remaining_members: &'a mut usize,
    diagnostics: &'a std::cell::RefCell<Vec<DomainDiagnostic>>,
    submodules_to_process: HashSet<Ident>,
    discovery_facts: AnnotationFacts,
    conflicting_imports: &'a [Import],
    imports: &'a mut Vec<Import>,
    classes: &'a mut Vec<Class>,
    enums: &'a mut Vec<PyEnum>,
    type_vars: &'a mut Vec<TypeVar>,
    functions: &'a mut Vec<Function>,
    properties: &'a mut Vec<Property>,
}

impl Module {
    pub(crate) fn empty(py: Python<'_>, name: Path) -> Result<Self> {
        let module = py.import(name.to_py().as_str())?;

        // Extract the docstring of the module
        let docstring = {
            let docstring = module.getattr(pyo3::intern!(py, "__doc__"))?.to_string();
            if docstring.is_empty() || docstring == "None" {
                None
            } else {
                Some(docstring)
            }
        };

        Ok(Self {
            name,
            prelude: Vec::default(),
            imports: Vec::default(),
            submodules: Vec::default(),
            enums: Vec::default(),
            classes: Vec::default(),
            nested_reserved_names: Vec::default(),
            type_vars: Vec::default(),
            functions: Vec::default(),
            properties: Vec::default(),
            docstring,
            is_package: true,
            source_code: None,
            diagnostics: Vec::default(),
            ir_input_hash: None,
            is_synthetic_external_ir_parent: false,
        })
    }

    /// Read an exact module-dictionary entry before invoking Python's dynamic attribute
    /// machinery. Module members must pass name-only policy before calling this helper;
    /// metadata such as `__all__` is acquired directly. An absent dictionary key retains
    /// normal `getattr` semantics without creating it.
    pub(super) fn lookup_module_attr<'py>(
        module: &Bound<'py, PyModule>,
        attr_name: &str,
    ) -> PyResult<Bound<'py, PyAny>> {
        if let Some(attr) = PyDictMethods::get_item(&module.dict(), attr_name)? {
            Ok(attr)
        } else {
            module.getattr(attr_name)
        }
    }

    #[cfg(test)]
    pub(crate) fn parse(
        cfg: &Config,
        module: &Bound<'_, PyModule>,
        facts: &mut AnnotationFacts,
    ) -> Result<Self> {
        let name = Path::from_live_module(&module.name()?.to_string())?;
        Self::parse_named(cfg, module, name, facts)
    }

    pub(crate) fn parse_with_enum_values(
        cfg: &Config,
        module: &Bound<'_, PyModule>,
        facts: &mut AnnotationFacts,
        options: &crate::GenerationOptions,
        observations: &mut Vec<(String, crate::live_enum_values::LiveEnumValuesResult)>,
        remaining_members: &mut usize,
    ) -> Result<Self> {
        let name = Path::from_live_module(&module.name()?.to_string())?;
        Self::parse_named_with_enum_values(
            cfg,
            module,
            name,
            facts,
            options,
            observations,
            remaining_members,
        )
    }

    #[cfg(test)]
    pub(crate) fn parse_named(
        cfg: &Config,
        module: &Bound<'_, PyModule>,
        name: Path,
        facts: &mut AnnotationFacts,
    ) -> Result<Self> {
        let mut remaining_members = crate::enum_metadata::MAX_MEMBERS;
        Self::parse_named_with_enum_values(
            cfg,
            module,
            name,
            facts,
            &crate::GenerationOptions::new(),
            &mut Vec::new(),
            &mut remaining_members,
        )
    }

    pub(crate) fn parse_named_with_enum_values(
        cfg: &Config,
        module: &Bound<'_, PyModule>,
        name: Path,
        facts: &mut AnnotationFacts,
        options: &crate::GenerationOptions,
        observations: &mut Vec<(String, crate::live_enum_values::LiveEnumValuesResult)>,
        remaining_members: &mut usize,
    ) -> Result<Self> {
        // Optional children can fail after parsing valid earlier members. Publish their
        // observations only when the whole child has succeeded, just like its model.
        let mut acquired = facts.new_scope();
        let mut acquired_enum_values = Vec::new();
        let mut acquired_remaining_members = *remaining_members;
        let module = Self::parse_named_observed(
            cfg,
            module,
            name,
            &mut acquired,
            options,
            &mut acquired_enum_values,
            &mut acquired_remaining_members,
        )?;
        facts.extend(acquired);
        observations.extend(acquired_enum_values);
        *remaining_members = acquired_remaining_members;
        Ok(module)
    }

    fn parse_named_observed(
        cfg: &Config,
        module: &Bound<'_, PyModule>,
        name: Path,
        facts: &mut AnnotationFacts,
        options: &crate::GenerationOptions,
        enum_observations: &mut Vec<(String, crate::live_enum_values::LiveEnumValuesResult)>,
        remaining_members: &mut usize,
    ) -> Result<Self> {
        let py = module.py();

        // Resolve `dir()` once. Custom modules may implement a stateful `__dir__`,
        // and prelude comparison must describe the same attribute snapshot that is
        // subsequently parsed.
        let attr_names = module
            .dir()?
            .iter()
            .map(|attr_name| {
                let attr_name = attr_name.to_string();
                Ident::try_from_py(&attr_name, || {
                    format!("module '{name}' __dir__ returned an empty attribute name")
                })
            })
            .collect::<Result<Vec<_>>>()?
            .into_iter()
            .unique()
            .collect_vec();

        let nested_reserved_names = if facts.nested_classes_enabled() {
            attr_names
                .iter()
                .filter_map(|attr_name| {
                    module
                        .dict()
                        .get_item(attr_name.as_py())
                        .ok()
                        .flatten()
                        .filter(|value| {
                            value
                                .get_type()
                                .is_subclass_of::<pyo3::types::PyType>()
                                .unwrap_or(false)
                        })
                        .map(|_| attr_name.clone())
                })
                .collect()
        } else {
            Vec::new()
        };

        let diagnostics = std::cell::RefCell::new(Vec::new());

        // Extract the index of the module as prelude (if enabled)
        let prelude = if cfg.generate_preludes {
            Self::extract_prelude(
                cfg,
                module,
                &name,
                &attr_names,
                &mut diagnostics.borrow_mut(),
            )?
        } else {
            PreludeExtraction::default()
        };

        // Determine if the module is a package that contains submodules
        let is_package = module.hasattr(pyo3::intern!(py, "__path__"))?;

        // Extract the list of all submodules for packages
        let mut discovery_facts = facts.new_scope();
        let should_discover_submodules = cfg.traverse_submodules || facts.selection().is_some();
        let submodules_to_process = if is_package && should_discover_submodules {
            let discovery = {
                let mut diagnostics = diagnostics.borrow_mut();
                Self::extract_submodules_observed(
                    cfg,
                    module,
                    &name,
                    &mut diagnostics,
                    Some(&mut discovery_facts),
                )
            };
            match discovery {
                Ok(submodules) => submodules,
                Err(error) => {
                    diagnostics.borrow_mut().push(DomainDiagnostic::warning(
                        "discovery_submodule_failed",
                        name.to_py(),
                        format!("Could not enumerate submodules for '{name}': {error}"),
                    ));
                    HashSet::default()
                }
            }
        } else {
            HashSet::default()
        };

        let DirectMemberProducts {
            prelude,
            mut imports,
            conflicting_imports,
            mut enums,
            mut classes,
            mut type_vars,
            mut functions,
            mut properties,
            submodules_to_process,
        } = Self::parse_direct_members(DirectMemberParseContext {
            cfg,
            module,
            name: &name,
            facts,
            options,
            enum_observations,
            remaining_members,
            diagnostics: &diagnostics,
            attr_names,
            prelude,
            submodules_to_process,
        })?;

        let submodules = Self::parse_discovered_submodules(SubmoduleParseContext {
            cfg,
            module,
            name: &name,
            facts,
            options,
            enum_observations,
            remaining_members,
            diagnostics: &diagnostics,
            submodules_to_process,
            discovery_facts,
            conflicting_imports: &conflicting_imports,
            imports: &mut imports,
            classes: &mut classes,
            enums: &mut enums,
            type_vars: &mut type_vars,
            functions: &mut functions,
            properties: &mut properties,
        });

        // Extract the docstring of the module
        let docstring = {
            let docstring = module.getattr(pyo3::intern!(py, "__doc__"))?.to_string();
            if docstring.is_empty() || docstring == "None" {
                None
            } else {
                Some(docstring)
            }
        };

        Ok(Self {
            name,
            prelude: prelude.names,
            imports,
            submodules,
            enums,
            classes,
            nested_reserved_names,
            type_vars,
            functions,
            properties,
            docstring,
            is_package,
            source_code: None,
            diagnostics: diagnostics.into_inner(),
            ir_input_hash: None,
            is_synthetic_external_ir_parent: false,
        })
    }
}

impl Module {
    fn parse_discovered_submodules(context: SubmoduleParseContext<'_, '_>) -> Vec<Self> {
        let SubmoduleParseContext {
            cfg,
            module,
            name,
            facts,
            options,
            enum_observations,
            remaining_members,
            diagnostics,
            submodules_to_process,
            discovery_facts,
            conflicting_imports,
            imports,
            classes,
            enums,
            type_vars,
            functions,
            properties,
        } = context;
        let py = module.py();
        let acquired_binding = |path: &Path| {
            classes.iter().any(|item| item.name == *path)
                || enums.iter().any(|item| item.name == *path)
                || type_vars.iter().any(|item| item.name == *path)
                || functions.iter().any(|item| item.name == *path)
                || properties.iter().any(|item| item.name == *path)
                || imports.iter().any(|item| item.target == *path)
        };
        if let (Some(discovery), Some(selection)) =
            (discovery_facts.selection(), facts.selection_mut())
        {
            for (path, blocked) in &discovery.blocked {
                if !acquired_binding(path) {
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

        // Process submodules
        if cfg.traverse_submodules {
            let mut submodules_to_process = submodules_to_process.into_iter().collect_vec();
            submodules_to_process.sort_unstable();
            let mut parsed_submodules = Vec::with_capacity(submodules_to_process.len());
            for submodule_name in submodules_to_process {
                let full_submodule_name = name.join(&submodule_name.clone().into());
                let full_submodule_name_py = full_submodule_name.to_py();
                diagnostics.borrow_mut().push(DomainDiagnostic::info(
                    "discovery_submodule_attempted",
                    full_submodule_name_py.clone(),
                    format!("Attempting to discover submodule '{full_submodule_name}'."),
                ));

                // Handle submodules that are overwritten by imports separately
                if let Some(conflicting_import) = conflicting_imports
                    .iter()
                    .find(|import| import.target == full_submodule_name)
                {
                    // A same-named attribute (e.g. `from .foo import Foo as foo`)
                    // shadows the `foo` submodule. Rust cannot bind both a module
                    // and another item under one name, so the attribute wins and
                    // the submodule is not emitted. Only the shadowing member is
                    // recovered below; any OTHER members of the submodule are
                    // unreachable through this name and are dropped. Surface that,
                    // rather than dropping the whole submodule silently.
                    crate::report::warn(
                        &mut diagnostics.borrow_mut(),
                        "submodule_shadowed_by_import",
                        full_submodule_name_py.clone(),
                        format!(
                            "Submodule '{full_submodule_name}' is shadowed by a same-named imported attribute; the attribute is generated instead. Members of the submodule other than that attribute will not be generated."
                        ),
                    );

                    let conflicting_origin = conflicting_import.origin.clone();
                    let conflicting_target = conflicting_import.target.clone();
                    // Recovery needs only the direct shadowing member. Disabling recursive
                    // traversal prevents recording descendant discovery facts for a module
                    // that is intentionally not emitted as a module at all.
                    let mut recovery_cfg = cfg.clone();
                    recovery_cfg.traverse_submodules = false;
                    // Only the recovered member becomes part of this module. Retaining
                    // other child facts could overwrite an earlier explicit registration.
                    let mut recovery_facts = facts.new_scope();
                    let recovery = py
                        .import(full_submodule_name_py.as_str())
                        .map_err(|error| {
                            format!(
                                "could not import shadowed submodule '{full_submodule_name}': {error}"
                            )
                        })
                        .and_then(|module| {
                            Self::parse_with_enum_values(
                                &recovery_cfg,
                                &module,
                                &mut recovery_facts,
                                options,
                                enum_observations,
                                remaining_members,
                            ).map_err(|error| {
                                format!(
                                    "could not parse shadowed submodule '{full_submodule_name}': {error}"
                                )
                            })
                        });

                    match recovery {
                        Ok(submodule) => {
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
                                imports
                                    .push(Import::new(import.origin, conflicting_target.clone()));
                                recovered_items += 1;
                            }
                            if let Some(mut class) = submodule
                                .classes
                                .into_iter()
                                .find(|class| class.name == conflicting_origin)
                            {
                                facts.recover_class(
                                    &mut recovery_facts,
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
                                    &mut recovery_facts,
                                    &py_enum.name.to_py(),
                                    &conflicting_target.to_py(),
                                );
                                py_enum.name = conflicting_target.clone();
                                enums.push(py_enum);
                                recovered_items += 1;
                            }
                            if !recovered_enum_model
                                && recovery_facts.selection().is_some_and(|selection| {
                                    selection.enum_headers.contains(&conflicting_origin)
                                })
                            {
                                // Disabled enums are intentionally absent from the legacy
                                // model, but their already-classified header still belongs to
                                // the recovered alias. Rebind that sidecar fact without
                                // inventing a model item or changing recovery diagnostics.
                                facts.recover_type_declaration(
                                    &mut recovery_facts,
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
                                    &mut recovery_facts,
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
                                    &mut recovery_facts,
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
                                    &mut recovery_facts,
                                    &property.name.to_py(),
                                    &conflicting_target.to_py(),
                                );
                                property.name = conflicting_target;
                                properties.push(property);
                                recovered_items += 1;
                            }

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
                        Err(error) => {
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
                    }
                    continue;
                }

                // Try to import both as a package and as an attribute of the current module.
                // Keep both failures so best-effort omission remains path-qualified and
                // actionable instead of ending in the previous `.ok()`-based silence.
                let submodule = match py.import(full_submodule_name_py.as_str()) {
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
                };
                let submodule = match submodule {
                    Ok(submodule) => submodule,
                    Err(error) => {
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
                        continue;
                    }
                };

                match Self::parse_with_enum_values(
                    cfg,
                    &submodule,
                    facts,
                    options,
                    enum_observations,
                    remaining_members,
                ) {
                    Ok(submodule) => {
                        parsed_submodules.push(submodule);
                        diagnostics.borrow_mut().push(DomainDiagnostic::info(
                            "discovery_submodule_emitted",
                            full_submodule_name_py,
                            format!("Discovered submodule '{full_submodule_name}' was emitted."),
                        ));
                    }
                    Err(error) => {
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
                            format!(
                                "Could not parse discovered submodule '{full_submodule_name}': {error}"
                            ),
                        ));
                    }
                }
            }
            parsed_submodules
        } else {
            if let Some(selection) = facts.selection_mut() {
                for submodule_name in &submodules_to_process {
                    let path = name.join(&submodule_name.clone().into());
                    // A filesystem discovery address is not necessarily the package's
                    // current attribute binding. Preserve an already acquired direct
                    // binding (or import route) when its spelling also names a child file.
                    if acquired_binding(&path) {
                        continue;
                    }
                    selection.record_blocked(
                        path,
                        crate::selection::acquisition::BlockedKind::Disabled,
                        DescendantScope::Subtree,
                    );
                }
            }
            Vec::default()
        }
    }
}

impl Module {
    fn parse_direct_members<'py>(
        context: DirectMemberParseContext<'_, 'py>,
    ) -> Result<DirectMemberProducts<'py>> {
        let DirectMemberParseContext {
            cfg,
            module,
            name,
            facts,
            options,
            enum_observations,
            remaining_members,
            diagnostics,
            attr_names,
            prelude,
            mut submodules_to_process,
        } = context;
        let py = module.py();
        // Initialize lists for all other members of the module
        let mut imports = Vec::new();
        let mut conflicting_imports = Vec::new();
        let mut enums = Vec::new();
        let mut classes: Vec<Class> = Vec::new();
        let mut type_vars = Vec::new();
        let mut functions = Vec::new();
        let mut properties = Vec::new();
        let mut pre_filter_blocked = Vec::new();
        let selection_enabled = facts.selection().is_some();
        // Extract the list of all attribute names in the module
        for attr_name in attr_names {
            // Reject on the name alone before dynamic access. An excluded attribute can be
            // supplied by a hostile module-level __getattr__/descriptor, so even attempting
            // to fetch it would violate the live-introspection policy.
            if !cfg.is_name_allowed(&attr_name) {
                if selection_enabled {
                    pre_filter_blocked.push((
                        name.join(&attr_name.into()),
                        crate::selection::acquisition::BlockedKind::Disabled,
                        DescendantScope::Exact,
                    ));
                }
                continue;
            }
            let attr = if let Some(attr) = prelude.resolved_attrs.get(&attr_name) {
                attr.clone()
            } else if prelude.failed_names.contains(&attr_name) {
                // Prelude resolution already emitted the one access diagnostic. Never
                // execute or report the same failed name again during the `__dir__` walk.
                if selection_enabled {
                    pre_filter_blocked.push((
                        name.join(&attr_name.clone().into()),
                        crate::selection::acquisition::BlockedKind::Unacquired,
                        DescendantScope::Exact,
                    ));
                }
                continue;
            } else if let Ok(attr) = Self::lookup_module_attr(module, attr_name.as_py()) {
                attr
            } else {
                if selection_enabled {
                    pre_filter_blocked.push((
                        name.join(&attr_name.clone().into()),
                        crate::selection::acquisition::BlockedKind::Unacquired,
                        DescendantScope::Exact,
                    ));
                }
                crate::report::warn(
                    &mut diagnostics.borrow_mut(),
                    "attribute_access_failed",
                    name.to_py(),
                    format!(
                        "Cannot get attribute '{attr_name}' of '{name}' even though it is listed in its `__dir__`. Bindings will not be generated.",
                    ),
                );
                continue;
            };
            let attr_type = attr.get_type();
            let attr_module = live_attribute_module_path(py, &attr, &attr_type, name)?;
            let attr_name_full = name.join(&attr_name.clone().into());
            // Current `typing_extensions.Self` re-exports the canonical `typing.Self`,
            // whose defining module is therefore `typing`. Admit only that exact
            // singleton before applying the ordinary defining-module filter.
            let is_canonical_typing_self = attr_module.len() == 1
                && attr_module[0].as_py() == "typing"
                && crate::runtime_sentinels::optional_attr(
                    py,
                    crate::runtime_sentinels::StdlibModule::Typing,
                    "Self",
                )?
                .is_some_and(|typing_self| attr.is(&typing_self));
            if !cfg.is_module_allowed(&attr_module) && !is_canonical_typing_self {
                if let Some(selection) = facts.selection_mut() {
                    selection.record_blocked(
                        attr_name_full,
                        crate::selection::acquisition::BlockedKind::Disabled,
                        DescendantScope::Exact,
                    );
                    if !attr_module.is_empty() {
                        selection.record_blocked(
                            attr_module,
                            crate::selection::acquisition::BlockedKind::Disabled,
                            DescendantScope::Subtree,
                        );
                    }
                }
                continue;
            }
            match AttributeVariant::determine(
                py,
                &attr,
                &attr_type,
                &attr_module,
                name,
                ImportClassification::ConsiderImports,
            )? {
                AttributeVariant::Import => {
                    let origin = attr_module.join(&Path::from_live_metadata(
                        &attr
                            .getattr(pyo3::intern!(py, "__name__"))
                            .map_or_else(|_| attr_name.as_py().to_owned(), |a| a.to_string()),
                    )?);

                    // Skip if the origin is the same as the target
                    if origin == attr_name_full {
                        continue;
                    }

                    // Make sure the origin attribute is allowed (each segment of the path)
                    let is_origin_attr_allowed = (0..origin.len()).all(|i| {
                        let attr_name = &origin[i];
                        let attr_module = origin[..i].into();
                        cfg.is_attr_allowed(attr_name, &attr_module)
                    });
                    if !is_origin_attr_allowed {
                        if let Some(selection) = facts.selection_mut() {
                            selection.record_blocked(
                                attr_name_full,
                                crate::selection::acquisition::BlockedKind::Disabled,
                                DescendantScope::Exact,
                            );
                            selection.record_blocked(
                                origin,
                                crate::selection::acquisition::BlockedKind::Disabled,
                                DescendantScope::Subtree,
                            );
                        }
                        continue;
                    }

                    // Determine if the import overwrites a submodule. Only divert the
                    // import when the submodule will actually be emitted: with
                    // traversal disabled no `mod` is generated for it, so a same-named
                    // re-export whose origin is resolvable (e.g. an in-module alias) is
                    // valid and must not be silently dropped by the traversal-gated
                    // conflict handling below.
                    let import_overwrites_submodule =
                        cfg.traverse_submodules && submodules_to_process.contains(&attr_name);

                    // Generate the import
                    let import = Import::new(origin, attr_name_full);

                    // Add the import to the appropriate list
                    if import_overwrites_submodule {
                        conflicting_imports.push(import);
                    } else {
                        imports.push(import);
                    }
                }
                AttributeVariant::Module => {
                    // Note: This should technically not be necessary as `Self::extract_submodules` is supposed to extract all submodules
                    submodules_to_process.insert(attr_name);
                }
                AttributeVariant::Class => {
                    crate::live_operation::observe_capture_definition(
                        &attr,
                        &attr_name_full,
                        crate::live_operation::DefinitionOwner::ClassDefinition,
                        facts,
                    );
                    facts.declare_type(
                        attr_name_full.to_py(),
                        crate::annotation::TypeDeclarationKind::Nominal,
                    );
                    let class_type = attr
                        .cast::<pyo3::types::PyType>()
                        .expect("The attribute is known to be a class at this point");
                    if facts.nested_classes_enabled() {
                        let qualname = class_type
                            .getattr(pyo3::intern!(py, "__qualname__"))?
                            .to_string();
                        if qualname.contains("<locals>") {
                            if let Some(selection) = facts.selection_mut() {
                                selection.record_blocked(
                                    attr_name_full,
                                    crate::selection::acquisition::BlockedKind::Unsupported,
                                    DescendantScope::Subtree,
                                );
                            }
                            continue;
                        }
                        if attr_module == *name
                            && qualname != attr_name.as_py()
                            && !qualname.is_empty()
                        {
                            let origin = attr_module.join(&Path::from_live_metadata(&qualname)?);
                            if origin != attr_name_full {
                                imports.push(Import::new(origin, attr_name_full));
                            }
                            continue;
                        }
                    }
                    let is_protocol = class_type
                        .getattr(pyo3::intern!(py, "_is_protocol"))
                        .and_then(|value| value.is_truthy())
                        .unwrap_or(false);
                    let is_runtime_protocol = class_type
                        .getattr(pyo3::intern!(py, "_is_runtime_protocol"))
                        .and_then(|value| value.is_truthy())
                        .unwrap_or(false);
                    if is_protocol && !is_runtime_protocol {
                        facts.declare_type(
                            attr_name_full.to_py(),
                            crate::annotation::TypeDeclarationKind::NonRuntimeProtocol,
                        );
                        crate::report::warn(
                            &mut diagnostics.borrow_mut(),
                            "protocol_non_runtime_checkable_fallback",
                            attr_name_full.to_py(),
                            format!(
                                "Protocol '{name}.{attr_name}' is not runtime-checkable. Emitting an untyped alias instead of a nominal wrapper whose isinstance check would raise TypeError.",
                            ),
                        );
                        type_vars.push(TypeVar::new(attr_name_full));
                        continue;
                    }
                    let force_raw_enum_fallback = cfg
                        .enum_raw_fallback_paths
                        .iter()
                        .any(|path| path == &attr_name_full.to_py());
                    let requested_values =
                        PyEnum::requested_live_values_family(class_type, options)?;
                    let enum_parse =
                        PyEnum::classify_with_flag_values(class_type, options.flag_enum_values())?;
                    if !matches!(enum_parse, PyEnumParse::NotEnum) {
                        if let Some(selection) = facts.selection_mut() {
                            selection.record_enum_header(attr_name_full.clone());
                            if !cfg.generate_enums {
                                selection.record_blocked(
                                    attr_name_full.clone(),
                                    crate::selection::acquisition::BlockedKind::Disabled,
                                    DescendantScope::Exact,
                                );
                            }
                        }
                    }
                    // `generate_enums` owns every enum-derived output. Classify while the
                    // gate is disabled so an enum cannot fall through to the owning class
                    // fallback; ordinary classes continue through `Class::parse` below.
                    if !cfg.generate_enums && !matches!(enum_parse, PyEnumParse::NotEnum) {
                        continue;
                    }
                    if cfg.generate_enums && !force_raw_enum_fallback {
                        match enum_parse {
                            PyEnumParse::Supported => {
                                match PyEnum::parse_with_values(
                                    cfg,
                                    class_type,
                                    attr_name_full.clone(),
                                    requested_values,
                                    remaining_members,
                                ) {
                                    Ok((py_enum, Some(result))) => {
                                        let recognized = matches!(
                                                result,
                                                crate::live_enum_values::LiveEnumValuesResult::Recognized { .. }
                                            );
                                        enum_observations.push((attr_name_full.to_py(), result));
                                        if recognized {
                                            enums.push(py_enum);
                                            continue;
                                        }
                                        crate::report::warn(
                                            &mut diagnostics.borrow_mut(),
                                            "enum_values_fallback",
                                            attr_name_full.to_py(),
                                            format!(
                                                "Python enum '{name}.{attr_name}' has opted-in value semantics that cannot be represented safely; falling back to a Python object wrapper."
                                            ),
                                        );
                                    }
                                    Ok((py_enum, None)) => {
                                        enums.push(py_enum);
                                        continue;
                                    }
                                    Err(err) => {
                                        crate::report::warn(
                                            &mut diagnostics.borrow_mut(),
                                            "enum_mirror_fallback",
                                            attr_name_full.to_py(),
                                            format!(
                                                "Python enum '{name}.{attr_name}' could not be generated as a Rust enum ({err}). Falling back to a Python object wrapper.",
                                            ),
                                        );
                                    }
                                }
                            }
                            PyEnumParse::Unsupported => {
                                crate::report::warn(
                                    &mut diagnostics.borrow_mut(),
                                    "enum_flag_fallback",
                                    attr_name_full.to_py(),
                                    format!(
                                        "Flag-style enum '{name}.{attr_name}' cannot be mirrored as a Rust flag newtype because its member values are not all plain non-negative integers fitting u64, or its members could not be introspected. Falling back to a Python object wrapper.",
                                    ),
                                );
                            }
                            PyEnumParse::NotEnum => {}
                        }
                    } else if force_raw_enum_fallback
                        && matches!(enum_parse, PyEnumParse::Supported)
                    {
                        crate::report::warn(
                            &mut diagnostics.borrow_mut(),
                            "enum_configured_raw_fallback",
                            attr_name_full.to_py(),
                            format!(
                                "Python enum '{name}.{attr_name}' is configured for raw fallback. Generating a Python object wrapper.",
                            ),
                        );
                    }
                    let mut nested_classes = Vec::new();
                    let class = Class::parse(
                        cfg,
                        class_type,
                        attr_name_full,
                        &mut diagnostics.borrow_mut(),
                        facts,
                        &mut nested_classes,
                    )?;
                    classes.push(class);
                    classes.extend(nested_classes);
                }
                AttributeVariant::TypeVar => {
                    facts.declare_type(
                        attr_name_full.to_py(),
                        crate::annotation::TypeDeclarationKind::TypeVariable,
                    );
                    let type_var = TypeVar::new(attr_name_full);
                    type_vars.push(type_var);
                }
                AttributeVariant::Function | AttributeVariant::Method => {
                    let function = Function::parse(
                        cfg,
                        &attr,
                        attr_name_full,
                        FunctionType::Function,
                        &mut diagnostics.borrow_mut(),
                        facts,
                    )?;
                    functions.push(function);
                }
                AttributeVariant::Closure => {
                    let function = Function::parse(
                        cfg,
                        &attr,
                        attr_name_full,
                        FunctionType::Closure,
                        &mut diagnostics.borrow_mut(),
                        facts,
                    )?;
                    functions.push(function);
                }
                AttributeVariant::Property => {
                    let property = Property::parse(
                        cfg,
                        &attr,
                        attr_name_full,
                        PropertyOwner::Module,
                        &mut diagnostics.borrow_mut(),
                        facts,
                    )?;
                    properties.push(property);
                }
            }
        }

        if let Some(selection) = facts.selection_mut() {
            for (path, kind, scope) in pre_filter_blocked {
                selection.record_blocked(path, kind, scope);
            }
        }

        Ok(DirectMemberProducts {
            prelude,
            imports,
            conflicting_imports,
            enums,
            classes,
            type_vars,
            functions,
            properties,
            submodules_to_process,
        })
    }
}
