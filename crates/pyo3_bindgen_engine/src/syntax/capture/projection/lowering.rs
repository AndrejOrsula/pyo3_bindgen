use super::{
    AnnotationObservation, CallableKind, Class, ClassIr, EnumAliasIr, EnumIr, EnumKindIr,
    EnumVariantIr, Function, FunctionIr, FunctionKindIr, FunctionType, ImportIr, LossReason,
    MemberKind, MethodKindIr, MethodType, Module, ModuleIr, ParameterIr, ParameterKind,
    ParameterKindIr, Position, Projector, Property, PropertyIr, PropertyTypeOrigin, PyEnum,
    PyEnumKind, Result, UninspectedReason, property_annotation_modules, source_module,
};
use std::collections::BTreeSet;

impl Projector<'_> {
    pub(super) fn enumeration(&mut self, py_enum: &PyEnum) -> Result<Option<EnumIr>> {
        self.reserve(1 + py_enum.variants.len() + py_enum.aliases.len())?;
        let name = py_enum.name.to_py();
        let entry = self.enum_value_entries.get(&name).filter(|entry| {
            entry.path == name
                && entry.support == crate::enum_metadata::MetadataSupport::Supported
                && match &entry.family {
                    crate::enum_metadata::EnumFamily::FlagBits { boundary, .. } => {
                        matches!(py_enum.kind, PyEnumKind::Flag | PyEnumKind::IntFlag)
                            && !matches!(
                                boundary,
                                crate::enum_metadata::FlagBoundary::Conform
                                    | crate::enum_metadata::FlagBoundary::Eject
                            )
                    }
                    crate::enum_metadata::EnumFamily::OpenInteger => {
                        !matches!(py_enum.kind, PyEnumKind::Flag | PyEnumKind::IntFlag)
                    }
                    // Live class-backed string enums keep their established class transport.
                    crate::enum_metadata::EnumFamily::OpenString => false,
                }
        });
        let kind = match entry.map(|entry| &entry.family) {
            Some(crate::enum_metadata::EnumFamily::FlagBits { class_kind, .. }) => match class_kind
            {
                crate::enum_metadata::FlagClassKind::Flag => EnumKindIr::Enum,
                crate::enum_metadata::FlagClassKind::IntFlag => EnumKindIr::IntEnum,
            },
            _ => match py_enum.kind {
                PyEnumKind::Enum => EnumKindIr::Enum,
                PyEnumKind::IntEnum => EnumKindIr::IntEnum,
                PyEnumKind::StrEnum => EnumKindIr::StrEnum,
                // Recognized flag metadata selects the flag family above, so a flag class
                // reaches this arm only without usable metadata.
                PyEnumKind::Flag | PyEnumKind::IntFlag => {
                    self.loss(&name, Position::Definition, LossReason::FlagEnum)?;
                    return Ok(None);
                }
            },
        };
        let (is_flag, is_open) = match entry.map(|entry| &entry.family) {
            Some(crate::enum_metadata::EnumFamily::FlagBits { .. }) => (true, false),
            Some(
                crate::enum_metadata::EnumFamily::OpenInteger
                | crate::enum_metadata::EnumFamily::OpenString,
            ) => (false, true),
            None => (false, false),
        };
        if entry.is_none() && self.enum_value_observations.contains_key(&name) {
            let reason = if matches!(py_enum.kind, PyEnumKind::Flag | PyEnumKind::IntFlag) {
                LossReason::FlagEnum
            } else {
                LossReason::MissingObservation
            };
            self.loss(&name, Position::Definition, reason)?;
        }
        Ok(Some(EnumIr {
            name,
            kind,
            variants: py_enum
                .variants
                .iter()
                .map(|item| EnumVariantIr {
                    py_name: item.py_name.clone(),
                    value_repr: item.value_repr.clone(),
                })
                .collect(),
            aliases: py_enum
                .aliases
                .iter()
                .map(|item| EnumAliasIr {
                    py_name: item.py_name.clone(),
                    target_py_name: item.target_py_name.clone(),
                    value_repr: item.value_repr.clone(),
                })
                .collect(),
            docstring: self.docstring(py_enum.docstring.as_deref()),
            is_flag,
            is_open,
            string_backed: false,
            plain_mirror: false,
        }))
    }

    pub(super) fn class(&mut self, class: &Class, module: &str) -> Result<ClassIr> {
        self.reserve(1 + class.direct_base_classes.len())?;
        let name = class.name.to_py();
        let mut base_classes = Vec::new();
        for base in &class.direct_base_classes {
            self.tick()?;
            if self.facts.ambiguous_live_paths().contains(base) {
                continue;
            }
            let base = base.to_py();
            // IR root classes already express Python's implicit object base.
            if base == "object" {
                continue;
            }
            if self.classes.contains_key(&base) {
                base_classes.push(base);
            } else {
                self.loss(&name, Position::Base(base), LossReason::MissingBase)?;
            }
        }
        let mut methods = Vec::new();
        for method in &class.methods {
            let bound = format!("{name}.{}", method.name.name().as_py());
            let kind = match method.typ {
                FunctionType::Method {
                    typ: MethodType::InstanceMethod | MethodType::Callable,
                    ..
                } => MemberKind::Method,
                _ => MemberKind::Inherent,
            };
            if !self.inherited(&bound, &name, kind)? {
                self.record_emitted_async_site(
                    bound.clone(),
                    crate::annotation::AsyncRole::Callable,
                )?;
                methods.push(self.function(method, module, bound)?);
            }
        }
        let mut properties = Vec::new();
        for property in &class.properties {
            let bound = format!("{name}.{}", property.name.name().as_py());
            if !self.inherited(&bound, &name, MemberKind::Property)? {
                if property.has_getter {
                    self.record_emitted_async_site(
                        bound.clone(),
                        crate::annotation::AsyncRole::Getter,
                    )?;
                }
                properties.extend(self.property(property, module, bound, true)?);
            }
        }
        Ok(ClassIr {
            name,
            base_classes,
            docstring: self.docstring(class.docstring.as_deref()),
            methods,
            properties,
        })
    }

    pub(super) fn function(
        &mut self,
        function: &Function,
        module: &str,
        name: String,
    ) -> Result<FunctionIr> {
        self.reserve(1)?;
        let (kind, observation_kind, receiver) = match &function.typ {
            FunctionType::Function => (FunctionKindIr::Function, CallableKind::Function, false),
            FunctionType::Closure => (FunctionKindIr::Closure, CallableKind::Closure, false),
            FunctionType::Method { typ, .. } => {
                let method_type = match typ {
                    MethodType::InstanceMethod => MethodKindIr::Instance,
                    MethodType::ClassMethod => MethodKindIr::Class,
                    MethodType::StaticMethod => MethodKindIr::Static,
                    MethodType::Constructor => MethodKindIr::Constructor,
                    MethodType::Callable => MethodKindIr::Callable,
                    MethodType::Unknown => MethodKindIr::Unknown,
                };
                let receiver = matches!(
                    typ,
                    MethodType::InstanceMethod | MethodType::Constructor | MethodType::Callable
                );
                (
                    FunctionKindIr::Method { method_type },
                    CallableKind::Method,
                    receiver,
                )
            }
        };
        let observations = self.facts.get_callable(&name, observation_kind);
        let module = observations
            .and_then(|item| {
                source_module(
                    &item.source_member,
                    observation_kind == CallableKind::Method,
                    &self.class_modules,
                    self.nested_owners.is_some(),
                )
            })
            .unwrap_or_else(|| module.to_owned());
        if let Some(observations) = observations {
            if !observations.signature_readable {
                self.loss(
                    &name,
                    Position::Definition,
                    LossReason::SignatureUnavailable,
                )?;
            }
        } else {
            self.loss(&name, Position::Definition, LossReason::MissingObservation)?;
        }
        let mut params = Vec::new();
        if receiver {
            self.reserve(1)?;
            params.push(ParameterIr {
                name: "self".to_owned(),
                kind: ParameterKindIr::PositionalOnly,
                annotation: String::new(),
                has_default: false,
            });
        }
        for (index, parameter) in function.parameters.iter().enumerate() {
            self.reserve(1)?;
            let original = observations
                .and_then(|item| item.bindings.get(index))
                .and_then(|binding| binding.original);
            let position = Position::Parameter(original.unwrap_or(index));
            let observation =
                original.and_then(|index| observations.and_then(|item| item.parameters.get(index)));
            if observation.is_none_or(|original| original.python_name != parameter.name.as_py()) {
                self.loss(&name, position.clone(), LossReason::ParameterRewritten)?;
            }
            let kind = match parameter.kind {
                ParameterKind::PositionalOnly => ParameterKindIr::PositionalOnly,
                ParameterKind::PositionalOrKeyword => ParameterKindIr::PositionalOrKeyword,
                ParameterKind::VarPositional => ParameterKindIr::VarPositional,
                ParameterKind::KeywordOnly => ParameterKindIr::KeywordOnly,
                ParameterKind::VarKeyword => ParameterKindIr::VarKeyword,
            };
            let annotation = if matches!(
                kind,
                ParameterKindIr::VarPositional | ParameterKindIr::VarKeyword
            ) {
                // Both adapters give variadics the same fixed synthetic types.
                String::new()
            } else {
                self.annotation(
                    &parameter.annotation,
                    observation.map(|item| &item.annotation),
                    &module,
                    &name,
                    position,
                )?
            };
            params.push(ParameterIr {
                name: parameter.name.as_py().to_owned(),
                kind,
                annotation,
                has_default: parameter.has_default,
            });
        }
        let return_type = self.annotation(
            &function.return_annotation,
            observations.map(|item| &item.return_annotation),
            &module,
            &name,
            Position::Return,
        )?;
        Ok(FunctionIr {
            name,
            kind,
            params,
            return_type,
            docstring: self.docstring(function.docstring.as_deref()),
        })
    }

    pub(super) fn property(
        &mut self,
        property: &Property,
        module: &str,
        name: String,
        class_member: bool,
    ) -> Result<Option<PropertyIr>> {
        self.reserve(1)?;
        if !property.has_getter {
            self.loss(&name, Position::Getter, LossReason::GetterUnavailable)?;
            return Ok(None);
        }
        let observations = self.facts.get_property(&name);
        let runtime_module = observations
            .and_then(|item| {
                source_module(
                    &item.source_member,
                    class_member,
                    &self.class_modules,
                    self.nested_owners.is_some(),
                )
            })
            .unwrap_or_else(|| module.to_owned());
        let declaration = self.facts.get_class_field(&name);
        let (getter_module, setter_module) = property_annotation_modules(
            self.facts,
            &name,
            &runtime_module,
            observations.map_or(PropertyTypeOrigin::Unknown, |item| item.getter_origin),
            observations.map_or(PropertyTypeOrigin::Unknown, |item| item.setter_origin),
        );
        let getter_observation = observations.and_then(|item| {
            if item.getter_origin == PropertyTypeOrigin::ClassDeclaration {
                declaration.map(|item| &item.annotation)
            } else {
                Some(&item.getter)
            }
        });
        if observations.is_some_and(|item| {
            matches!(
                item.setter,
                AnnotationObservation::Uninspected(UninspectedReason::AsyncSetter)
            )
        }) {
            self.loss(&name, Position::Setter, LossReason::AsyncSemantics)?;
        }
        let py_type = self.annotation(
            &property.annotation,
            getter_observation,
            &getter_module,
            &name,
            Position::Getter,
        )?;
        let setter_type = property
            .is_mutable
            .then(|| {
                self.annotation(
                    &property.setter_annotation,
                    observations.and_then(|item| match item.setter_origin {
                        PropertyTypeOrigin::ClassDeclaration => {
                            declaration.map(|item| &item.annotation)
                        }
                        PropertyTypeOrigin::Getter => getter_observation,
                        _ => Some(&item.setter),
                    }),
                    &setter_module,
                    &name,
                    Position::Setter,
                )
            })
            .transpose()?;
        Ok(Some(PropertyIr {
            name,
            py_type,
            setter_type,
            readonly: !property.is_mutable,
            docstring: self.docstring(property.docstring.as_deref()),
            setter_docstring: self.docstring(property.setter_docstring.as_deref()),
        }))
    }

    pub(super) fn inherited(
        &mut self,
        member: &str,
        class: &str,
        kind: MemberKind,
    ) -> Result<bool> {
        self.tick()?;
        let Some(owner) = self.facts.member_owner(member) else {
            self.loss(member, Position::Definition, LossReason::MissingObservation)?;
            return Ok(false);
        };
        let owner_class = owner
            .rsplit_once('.')
            .map(|(path, _)| path)
            .unwrap_or_default();
        // Constructors/static/class members must remain on every wrapper: Rust
        // does not inherit inherent impls. Trait members use their declaring class.
        if matches!(kind, MemberKind::Inherent) || owner_class == class {
            return Ok(false);
        }
        let Some(declaration) = self.classes.get(owner_class) else {
            return Ok(false);
        };
        // Ownership alone does not prove that the declaring wrapper supplies the
        // member. Custom discovery can hide it on the owner but expose it here.
        let supplied = match kind {
            MemberKind::Inherent => false,
            MemberKind::Method => declaration.methods.iter().any(|method| {
                method.name.to_py() == owner
                    && matches!(
                        method.typ,
                        FunctionType::Method {
                            typ: MethodType::InstanceMethod | MethodType::Callable,
                            ..
                        }
                    )
            }),
            MemberKind::Property => declaration
                .properties
                .iter()
                .any(|property| property.name.to_py() == owner && property.has_getter),
        };
        if !supplied {
            return Ok(false);
        }
        // A second name for the same Python class is not an inheritance edge. It
        // retains its own wrapper surface, just as ordinary live generation does.
        let mut pending = vec![class.to_owned()];
        let mut visited = BTreeSet::new();
        while let Some(path) = pending.pop() {
            self.tick()?;
            if !visited.insert(path.clone()) {
                continue;
            }
            if let Some(base) = self.classes.get(&path) {
                for ancestor in &base.direct_base_classes {
                    let ancestor = ancestor.to_py();
                    if ancestor == owner_class {
                        return Ok(true);
                    }
                    pending.push(ancestor);
                }
            }
        }
        Ok(false)
    }

    pub(super) fn module(&mut self, module: &Module) -> Result<ModuleIr> {
        self.reserve(1 + module.prelude.len() + module.imports.len() + module.type_vars.len())?;
        let name = module.name.to_py();
        let mut functions = Vec::with_capacity(module.functions.len());
        for function in &module.functions {
            let path = function.name.to_py();
            self.record_emitted_async_site(path.clone(), crate::annotation::AsyncRole::Callable)?;
            functions.push(self.function(function, &name, path)?);
        }
        let mut properties = Vec::new();
        for property in &module.properties {
            let path = property.name.to_py();
            if property.has_getter {
                self.record_emitted_async_site(path.clone(), crate::annotation::AsyncRole::Getter)?;
            }
            properties.extend(self.property(property, &name, path, false)?);
        }
        for item in &module.type_vars {
            // Bounds, variance and protocol details are not in the retained alias.
            self.loss(
                &item.name.to_py(),
                Position::Definition,
                LossReason::TypeVariableSemantics,
            )?;
        }
        Ok(ModuleIr {
            name: name.clone(),
            docstring: self.docstring(module.docstring.as_deref()),
            is_package: module.is_package,
            classes: module
                .classes
                .iter()
                .map(|item| self.class(item, &name))
                .collect::<Result<_>>()?,
            enums: module
                .enums
                .iter()
                .map(|item| self.enumeration(item))
                .collect::<Result<Vec<_>>>()?
                .into_iter()
                .flatten()
                .collect(),
            functions,
            properties,
            submodules: module
                .submodules
                .iter()
                .map(|item| self.module(item))
                .collect::<Result<_>>()?,
            prelude: module
                .prelude
                .iter()
                .map(|name| name.as_py().to_owned())
                .collect(),
            imports: module
                .imports
                .iter()
                .map(|item| ImportIr {
                    origin: item.origin.to_py(),
                    target: item.target.to_py(),
                })
                .collect(),
            type_vars: module
                .type_vars
                .iter()
                .map(|item| item.name.to_py())
                .collect(),
        })
    }
}
