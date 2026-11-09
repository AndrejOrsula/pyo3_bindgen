//! Direct-member acquisition and projection, interleaved in discovery order.

use super::{DirectMemberParseContext, DirectMemberProducts};
use crate::Result;
use crate::selection::acquisition::DescendantScope;
use crate::syntax::{
    AttributeVariant, Class, Function, FunctionType, Ident, Import, Module, Path, Property,
    PropertyOwner, PyEnum, PyEnumParse, TypeVar,
};
use pyo3::prelude::*;

pub(super) fn acquire_direct_member<'py>(
    context: &DirectMemberParseContext<'_, 'py>,
    attr_name: Ident,
    pre_filter_blocked: &mut Vec<(
        Path,
        crate::selection::acquisition::BlockedKind,
        DescendantScope,
    )>,
    selection_enabled: bool,
) -> Option<(Ident, Bound<'py, PyAny>)> {
    let cfg = context.cfg;
    let module = context.module;
    let name = context.name;
    let prelude = &context.prelude;
    let diagnostics = context.diagnostics;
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
        return None;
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
        return None;
    } else if let Ok(attr) = Module::lookup_module_attr(module, attr_name.as_py()) {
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
        return None;
    };
    Some((attr_name, attr))
}

pub(super) fn is_canonical_typing_self(
    py: Python<'_>,
    attr: &Bound<'_, PyAny>,
    attr_module: &Path,
) -> Result<bool> {
    // Current `typing_extensions.Self` re-exports the canonical `typing.Self`,
    // whose defining module is therefore `typing`. Admit only that exact
    // singleton before applying the ordinary defining-module filter.
    Ok(attr_module.len() == 1
        && attr_module[0].as_py() == "typing"
        && crate::runtime_sentinels::optional_attr(
            py,
            crate::runtime_sentinels::StdlibModule::Typing,
            "Self",
        )?
        .is_some_and(|typing_self| attr.is(&typing_self)))
}

fn acquire_protocol_flags(class_type: &Bound<'_, pyo3::types::PyType>) -> (bool, bool) {
    let py = class_type.py();
    let is_protocol = class_type
        .getattr(pyo3::intern!(py, "_is_protocol"))
        .and_then(|value| value.is_truthy())
        .unwrap_or(false);
    let is_runtime_protocol = class_type
        .getattr(pyo3::intern!(py, "_is_runtime_protocol"))
        .and_then(|value| value.is_truthy())
        .unwrap_or(false);
    (is_protocol, is_runtime_protocol)
}

struct LiveEnumHeader {
    enum_parse: PyEnumParse,
    requested_values: Option<crate::live_enum_values::RequestedFamily>,
    force_raw_enum_fallback: bool,
}

impl DirectMemberParseContext<'_, '_> {
    pub(super) fn project_pre_filter_blocks(
        &mut self,
        pre_filter_blocked: Vec<(
            Path,
            crate::selection::acquisition::BlockedKind,
            DescendantScope,
        )>,
    ) {
        if let Some(selection) = self.facts.selection_mut() {
            for (path, kind, scope) in pre_filter_blocked {
                selection.record_blocked(path, kind, scope);
            }
        }
    }

    pub(super) fn project_excluded_module(&mut self, attr_module: Path, attr_name_full: Path) {
        let facts = &mut *self.facts;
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
    }

    fn project_import(
        &mut self,
        origin: Path,
        attr_name: Ident,
        attr_name_full: Path,
        products: &mut DirectMemberProducts<'_>,
    ) {
        let cfg = self.cfg;
        let facts = &mut *self.facts;
        let DirectMemberProducts {
            submodules_to_process,
            imports,
            conflicting_imports,
            ..
        } = products;
        // Skip if the origin is the same as the target
        if origin == attr_name_full {
            return;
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
            return;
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

    fn project_nested_class_name(
        &mut self,
        qualname: &str,
        attr_module: &Path,
        attr_name: &Ident,
        attr_name_full: Path,
        products: &mut DirectMemberProducts<'_>,
    ) -> Result<bool> {
        let name = self.name;
        let facts = &mut *self.facts;
        let imports = &mut products.imports;
        if qualname.contains("<locals>") {
            if let Some(selection) = facts.selection_mut() {
                selection.record_blocked(
                    attr_name_full,
                    crate::selection::acquisition::BlockedKind::Unsupported,
                    DescendantScope::Subtree,
                );
            }
            return Ok(true);
        }
        if *attr_module == *name && qualname != attr_name.as_py() && !qualname.is_empty() {
            let origin = attr_module.join(&Path::from_live_metadata(qualname)?);
            if origin != attr_name_full {
                imports.push(Import::new(origin, attr_name_full));
            }
            return Ok(true);
        }
        Ok(false)
    }

    fn parse_nested_class(
        &mut self,
        class_type: &Bound<'_, pyo3::types::PyType>,
        attr_module: &Path,
        attr_name: &Ident,
        attr_name_full: &Path,
        products: &mut DirectMemberProducts<'_>,
    ) -> Result<bool> {
        if self.facts.nested_classes_enabled() {
            let py = class_type.py();
            let qualname = class_type
                .getattr(pyo3::intern!(py, "__qualname__"))?
                .to_string();
            return self.project_nested_class_name(
                &qualname,
                attr_module,
                attr_name,
                attr_name_full.clone(),
                products,
            );
        }
        Ok(false)
    }

    fn project_protocol(
        &mut self,
        is_protocol: bool,
        is_runtime_protocol: bool,
        attr_name: &Ident,
        attr_name_full: &Path,
        products: &mut DirectMemberProducts<'_>,
    ) -> bool {
        let facts = &mut *self.facts;
        let diagnostics = self.diagnostics;
        let name = self.name;
        let type_vars = &mut products.type_vars;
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
            type_vars.push(TypeVar::new(attr_name_full.clone()));
            return true;
        }
        false
    }

    fn project_enum_header(&mut self, enum_parse: PyEnumParse, attr_name_full: &Path) {
        let cfg = self.cfg;
        let facts = &mut *self.facts;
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
    }

    fn project_enum_result(
        &mut self,
        result: Result<(
            PyEnum,
            Option<crate::live_enum_values::LiveEnumValuesResult>,
        )>,
        attr_name: &Ident,
        attr_name_full: &Path,
        products: &mut DirectMemberProducts<'_>,
    ) -> bool {
        let name = self.name;
        let diagnostics = self.diagnostics;
        let enum_observations = &mut *self.enum_observations;
        let enums = &mut products.enums;
        match result {
            Ok((py_enum, Some(result))) => {
                let recognized = matches!(
                    result,
                    crate::live_enum_values::LiveEnumValuesResult::Recognized { .. }
                );
                enum_observations.push((attr_name_full.to_py(), result));
                if recognized {
                    enums.push(py_enum);
                    return true;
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
                return true;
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
        false
    }

    fn parse_enum(
        &mut self,
        class_type: &Bound<'_, pyo3::types::PyType>,
        attr_name: &Ident,
        attr_name_full: &Path,
        header: LiveEnumHeader,
        products: &mut DirectMemberProducts<'_>,
    ) -> bool {
        let LiveEnumHeader {
            enum_parse,
            requested_values,
            force_raw_enum_fallback,
        } = header;
        let cfg = self.cfg;
        let name = self.name;
        let diagnostics = self.diagnostics;
        if cfg.generate_enums && !force_raw_enum_fallback {
            match enum_parse {
                PyEnumParse::Supported => {
                    let result = PyEnum::parse_with_values(
                        cfg,
                        class_type,
                        attr_name_full.clone(),
                        requested_values,
                        self.remaining_members,
                    );
                    return self.project_enum_result(result, attr_name, attr_name_full, products);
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
        } else if force_raw_enum_fallback && matches!(enum_parse, PyEnumParse::Supported) {
            crate::report::warn(
                &mut diagnostics.borrow_mut(),
                "enum_configured_raw_fallback",
                attr_name_full.to_py(),
                format!(
                    "Python enum '{name}.{attr_name}' is configured for raw fallback. Generating a Python object wrapper.",
                ),
            );
        }
        false
    }

    fn parse_enum_header(
        &mut self,
        class_type: &Bound<'_, pyo3::types::PyType>,
        attr_name_full: &Path,
    ) -> Result<LiveEnumHeader> {
        let cfg = self.cfg;
        let options = self.options;
        let force_raw_enum_fallback = cfg
            .enum_raw_fallback_paths
            .iter()
            .any(|path| path == &attr_name_full.to_py());
        let requested_values = PyEnum::requested_live_values_family(class_type, options)?;
        let enum_parse = PyEnum::classify_with_flag_values(class_type, options.flag_enum_values())?;
        self.project_enum_header(enum_parse, attr_name_full);
        Ok(LiveEnumHeader {
            enum_parse,
            requested_values,
            force_raw_enum_fallback,
        })
    }

    fn parse_class(
        &mut self,
        attr: &Bound<'_, PyAny>,
        attr_module: Path,
        attr_name: Ident,
        attr_name_full: Path,
        products: &mut DirectMemberProducts<'_>,
    ) -> Result<()> {
        let cfg = self.cfg;
        let diagnostics = self.diagnostics;
        crate::live_operation::observe_capture_definition(
            attr,
            &attr_name_full,
            crate::annotation::DefinitionOwner::ClassDefinition,
            self.facts,
        );
        self.facts.declare_type(
            attr_name_full.to_py(),
            crate::annotation::TypeDeclarationKind::Nominal,
        );
        let class_type = attr
            .cast::<pyo3::types::PyType>()
            .expect("The attribute is known to be a class at this point");
        if self.parse_nested_class(
            class_type,
            &attr_module,
            &attr_name,
            &attr_name_full,
            products,
        )? {
            return Ok(());
        }
        let (is_protocol, is_runtime_protocol) = acquire_protocol_flags(class_type);
        if self.project_protocol(
            is_protocol,
            is_runtime_protocol,
            &attr_name,
            &attr_name_full,
            products,
        ) {
            return Ok(());
        }
        let header = self.parse_enum_header(class_type, &attr_name_full)?;
        // `generate_enums` owns every enum-derived output. Classify while the
        // gate is disabled so an enum cannot fall through to the owning class
        // fallback; ordinary classes continue through `Class::parse` below.
        if !cfg.generate_enums && !matches!(header.enum_parse, PyEnumParse::NotEnum) {
            return Ok(());
        }
        if self.parse_enum(class_type, &attr_name, &attr_name_full, header, products) {
            return Ok(());
        }
        let mut nested_classes = Vec::new();
        let class = Class::parse(
            cfg,
            class_type,
            attr_name_full,
            &mut diagnostics.borrow_mut(),
            self.facts,
            &mut nested_classes,
        )?;
        products.classes.push(class);
        products.classes.extend(nested_classes);
        Ok(())
    }

    pub(super) fn parse_member_variant(
        &mut self,
        attr: &Bound<'_, PyAny>,
        attr_module: Path,
        attr_name: Ident,
        attr_name_full: Path,
        variant: AttributeVariant,
        products: &mut DirectMemberProducts<'_>,
    ) -> Result<()> {
        let py = attr.py();
        let cfg = self.cfg;
        let diagnostics = self.diagnostics;
        match variant {
            AttributeVariant::Import => {
                let origin = attr_module.join(&Path::from_live_metadata(
                    &attr
                        .getattr(pyo3::intern!(py, "__name__"))
                        .map_or_else(|_| attr_name.as_py().to_owned(), |a| a.to_string()),
                )?);

                self.project_import(origin, attr_name, attr_name_full, products);
            }
            AttributeVariant::Module => {
                // Note: This should technically not be necessary as `Self::extract_submodules` is supposed to extract all submodules
                products.submodules_to_process.insert(attr_name);
            }
            AttributeVariant::Class => {
                self.parse_class(attr, attr_module, attr_name, attr_name_full, products)?;
            }
            AttributeVariant::TypeVar => {
                self.facts.declare_type(
                    attr_name_full.to_py(),
                    crate::annotation::TypeDeclarationKind::TypeVariable,
                );
                let type_var = TypeVar::new(attr_name_full);
                products.type_vars.push(type_var);
            }
            AttributeVariant::Function | AttributeVariant::Method => {
                let function = Function::parse(
                    cfg,
                    attr,
                    attr_name_full,
                    FunctionType::Function,
                    &mut diagnostics.borrow_mut(),
                    self.facts,
                )?;
                products.functions.push(function);
            }
            AttributeVariant::Closure => {
                let function = Function::parse(
                    cfg,
                    attr,
                    attr_name_full,
                    FunctionType::Closure,
                    &mut diagnostics.borrow_mut(),
                    self.facts,
                )?;
                products.functions.push(function);
            }
            AttributeVariant::Property => {
                let property = Property::parse(
                    cfg,
                    attr,
                    attr_name_full,
                    PropertyOwner::Module,
                    &mut diagnostics.borrow_mut(),
                    self.facts,
                )?;
                products.properties.push(property);
            }
        }
        Ok(())
    }
}
