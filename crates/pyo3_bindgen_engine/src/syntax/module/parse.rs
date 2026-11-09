//! Live module acquisition and projection into module/member IR.
//!
//! Acquisition helpers retain the existing Python read order. Projection consumes
//! each acquired result immediately where later reads depend on earlier outcomes.

mod members;
mod submodules;

use super::{Module, PreludeExtraction};
use crate::annotation::AnnotationFacts;
use crate::report::DomainDiagnostic;
use crate::syntax::{
    AttributeVariant, Class, Function, Ident, Import, ImportClassification, Path, Property, PyEnum,
    TypeVar,
};
use crate::{Config, Result};
use itertools::Itertools;
use members::{acquire_direct_member, is_canonical_typing_self};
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
    match acquire_defining_module(py, attr, attr_type)? {
        Some(module) => Path::from_live_metadata(&module),
        None => Ok(owner_name.clone()),
    }
}

/// `None` retains an unavailable callable origin; a missing ordinary origin is
/// the empty metadata string. Neither case invents or stringifies Python data.
fn acquire_defining_module(
    py: Python<'_>,
    attr: &Bound<'_, PyAny>,
    attr_type: &Bound<'_, pyo3::types::PyType>,
) -> Result<Option<String>> {
    let requires_module = requires_defining_module(attr, attr_type);
    let module = match attr.getattr(pyo3::intern!(py, "__module__")) {
        Ok(module) if module.is_none() => {
            return validate_unavailable_defining_module(py, attr, attr_type);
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
    Ok(Some(module))
}

fn validate_unavailable_defining_module(
    py: Python<'_>,
    attr: &Bound<'_, PyAny>,
    attr_type: &Bound<'_, pyo3::types::PyType>,
) -> Result<Option<String>> {
    if AttributeVariant::allows_unavailable_module_origin(py, attr, attr_type)? {
        return Ok(None);
    }
    Err(pyo3::exceptions::PyTypeError::new_err(
        "defining-module metadata '__module__' must be a string",
    )
    .into())
}

fn requires_defining_module(
    attr: &Bound<'_, PyAny>,
    attr_type: &Bound<'_, pyo3::types::PyType>,
) -> bool {
    attr_type
        .is_subclass_of::<pyo3::types::PyType>()
        .unwrap_or(false)
        || attr.is_instance_of::<pyo3::types::PyFunction>()
        || attr.is_instance_of::<pyo3::types::PyCFunction>()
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

        // Resolve one snapshot before prelude acquisition and member parsing.
        let attr_names = acquire_attribute_names(module, &name)?;
        let nested_reserved_names =
            acquire_nested_reserved_names(module, &attr_names, facts.nested_classes_enabled());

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
        let (submodules_to_process, discovery_facts) =
            discover_module_submodules(cfg, module, &name, facts, &diagnostics, is_package);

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

        // Docstring acquisition follows all member and submodule work.
        let docstring = acquire_module_docstring(module)?;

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
    fn parse_discovered_submodules(mut context: SubmoduleParseContext<'_, '_>) -> Vec<Self> {
        context.project_discovery_blocks();
        if context.cfg.traverse_submodules {
            context.parse_children()
        } else {
            context.project_disabled_submodules();
            Vec::default()
        }
    }
}

impl Module {
    fn parse_direct_members<'py>(
        mut context: DirectMemberParseContext<'_, 'py>,
    ) -> Result<DirectMemberProducts<'py>> {
        let py = context.module.py();
        let mut products = DirectMemberProducts {
            prelude: PreludeExtraction::default(),
            imports: Vec::new(),
            conflicting_imports: Vec::new(),
            enums: Vec::new(),
            classes: Vec::new(),
            type_vars: Vec::new(),
            functions: Vec::new(),
            properties: Vec::new(),
            submodules_to_process: std::mem::take(&mut context.submodules_to_process),
        };
        let mut pre_filter_blocked = Vec::new();
        let selection_enabled = context.facts.selection().is_some();
        for attr_name in std::mem::take(&mut context.attr_names) {
            let Some((attr_name, attr)) = acquire_direct_member(
                &context,
                attr_name,
                &mut pre_filter_blocked,
                selection_enabled,
            ) else {
                continue;
            };
            let attr_type = attr.get_type();
            let attr_module = live_attribute_module_path(py, &attr, &attr_type, context.name)?;
            let attr_name_full = context.name.join(&attr_name.clone().into());
            let is_canonical_typing_self = is_canonical_typing_self(py, &attr, &attr_module)?;
            if !context.cfg.is_module_allowed(&attr_module) && !is_canonical_typing_self {
                context.project_excluded_module(attr_module, attr_name_full);
                continue;
            }
            let variant = AttributeVariant::determine(
                py,
                &attr,
                &attr_type,
                &attr_module,
                context.name,
                ImportClassification::ConsiderImports,
            )?;
            // Keep both Python handles in this frame, retaining their drop order.
            context.parse_member_variant(
                &attr,
                attr_module,
                attr_name,
                attr_name_full,
                variant,
                &mut products,
            )?;
        }
        context.project_pre_filter_blocks(pre_filter_blocked);
        products.prelude = context.prelude;
        Ok(products)
    }
}

fn acquire_attribute_names(module: &Bound<'_, PyModule>, name: &Path) -> Result<Vec<Ident>> {
    Ok(module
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
        .collect_vec())
}

fn acquire_nested_reserved_names(
    module: &Bound<'_, PyModule>,
    attr_names: &[Ident],
    nested_classes_enabled: bool,
) -> Vec<Ident> {
    if nested_classes_enabled {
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
    }
}

fn discover_module_submodules(
    cfg: &Config,
    module: &Bound<'_, PyModule>,
    name: &Path,
    facts: &AnnotationFacts,
    diagnostics: &std::cell::RefCell<Vec<DomainDiagnostic>>,
    is_package: bool,
) -> (HashSet<Ident>, AnnotationFacts) {
    let mut discovery_facts = facts.new_scope();
    let should_discover_submodules = cfg.traverse_submodules || facts.selection().is_some();
    let submodules_to_process = if is_package && should_discover_submodules {
        let discovery = {
            let mut diagnostics = diagnostics.borrow_mut();
            Module::extract_submodules_observed(
                cfg,
                module,
                name,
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

    (submodules_to_process, discovery_facts)
}

fn acquire_module_docstring(module: &Bound<'_, PyModule>) -> Result<Option<String>> {
    let py = module.py();
    let docstring = {
        let docstring = module.getattr(pyo3::intern!(py, "__doc__"))?.to_string();
        if docstring.is_empty() || docstring == "None" {
            None
        } else {
            Some(docstring)
        }
    };
    Ok(docstring)
}
