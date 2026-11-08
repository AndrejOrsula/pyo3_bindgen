use super::{
    AnnotationFacts, AnnotationForm, AnnotationObservation, AnnotationOutcome, AnnotationSlot,
    AsyncAnnotationResult, AsyncRecordFact, CallableKind, Config, DiagnosticCode, DiscoveryOutcome,
    DomainDiagnostic, DomainSeverity, Function, FunctionKindIr, IrAnnotationTypes,
    IrSchemaAnnotations, KnownDiagnosticCode, LossReason, MethodKindIr, Module, ParseCause,
    Position, Projector, Result, SchemaIr, Type, async_position, overload_annotation_nodes,
};
use std::collections::{BTreeMap, BTreeSet};

#[cfg(test)]
#[path = "metadata_tests.rs"]
mod tests;

impl Projector<'_> {
    pub(super) fn repair_graph(&mut self, schema: &mut SchemaIr, cfg: &Config) -> Result<()> {
        // Resolve against the complete candidate first so valid chains and
        // synthetic parents do not depend on module or import iteration order.
        let mut missing_imports: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        {
            let budget = self.budget;
            let mut resolver =
                crate::schema_validation::SchemaPathResolver::new(&schema.modules, cfg, budget)?;
            let mut pending = schema.modules.iter().collect::<Vec<_>>();
            while let Some(module) = pending.pop() {
                self.tick()?;
                // Missing edges may be omitted; malformed paths and duplicate prelude
                // entries must not disappear before the final validator sees them.
                crate::schema_validation::validate_capture_edges(module)?;
                for import in &module.imports {
                    self.tick()?;
                    if !resolver.resolves(&import.origin)? {
                        self.loss(
                            &import.target,
                            Position::Import(import.origin.clone()),
                            LossReason::MissingImport,
                        )?;
                        self.reserve(1)?;
                        missing_imports
                            .entry(import.origin.clone())
                            .or_default()
                            .insert(import.target.clone());
                    }
                }
                pending.extend(&module.submodules);
            }
        }
        let mut pending = schema.modules.iter_mut().collect::<Vec<_>>();
        while let Some(module) = pending.pop() {
            self.tick()?;
            module.imports.retain(|import| {
                !missing_imports
                    .get(&import.origin)
                    .is_some_and(|targets| targets.contains(&import.target))
            });
            pending.extend(&mut module.submodules);
        }

        let mut missing_preludes: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        {
            let budget = self.budget;
            let mut resolver =
                crate::schema_validation::SchemaPathResolver::new(&schema.modules, cfg, budget)?;
            let mut pending = schema.modules.iter().collect::<Vec<_>>();
            while let Some(module) = pending.pop() {
                self.tick()?;
                for name in &module.prelude {
                    self.tick()?;
                    let path = format!("{}.{name}", module.name);
                    if !resolver.resolves(&path)? {
                        self.loss(&path, Position::Prelude, LossReason::MissingPrelude)?;
                        self.reserve(1)?;
                        missing_preludes
                            .entry(module.name.clone())
                            .or_default()
                            .insert(name.clone());
                    }
                }
                pending.extend(&module.submodules);
            }
        }
        let mut pending = schema.modules.iter_mut().collect::<Vec<_>>();
        while let Some(module) = pending.pop() {
            self.tick()?;
            if let Some(missing) = missing_preludes.get(&module.name) {
                module.prelude.retain(|name| !missing.contains(name));
            }
            pending.extend(&mut module.submodules);
        }
        Ok(())
    }

    pub(super) fn observe_acquisition(
        &mut self,
        code: &str,
        path: Option<String>,
        owner: Option<String>,
    ) -> Result<()> {
        let key = (code.to_owned(), path, owner);
        self.tick()?;
        if !self.acquisition_observations.contains_key(&key) {
            self.reserve(1)?;
        }
        *self.acquisition_observations.entry(key).or_default() += 1;
        Ok(())
    }

    pub(super) fn acquisition_diagnostic(
        &mut self,
        diagnostic: &DomainDiagnostic,
        fallback_path: &str,
    ) -> Result<()> {
        // Only engine-owned codes and Python paths enter portable observations.
        // Never retain the message or an arbitrary unknown diagnostic code.
        let code = if matches!(diagnostic.code, DiagnosticCode::Unknown(_)) {
            "unknown_acquisition_diagnostic"
        } else {
            diagnostic.code.as_str()
        };
        self.observe_acquisition(code, diagnostic.path.clone(), None)?;
        match diagnostic.code {
            DiagnosticCode::Discovery {
                outcome:
                    DiscoveryOutcome::Skipped | DiscoveryOutcome::Failed | DiscoveryOutcome::Truncated,
                ..
            }
            | DiagnosticCode::Known(
                KnownDiagnosticCode::AttributeAccessFailed
                | KnownDiagnosticCode::ClassAttributeInaccessible
                | KnownDiagnosticCode::ClassAnnotationsUnreadable
                | KnownDiagnosticCode::ClassAnnotationUnreadable
                | KnownDiagnosticCode::ClassAnnotationNameInvalid
                | KnownDiagnosticCode::SubmoduleShadowedByImport,
            )
            | DiagnosticCode::Unknown(_) => self.discovery_complete = false,
            DiagnosticCode::Known(_) if diagnostic.severity == DomainSeverity::Warning => {
                self.loss(
                    diagnostic.path.as_deref().unwrap_or(fallback_path),
                    Position::Diagnostic(code.to_owned()),
                    LossReason::AcquisitionDiagnostic,
                )?;
            }
            _ => {}
        }
        Ok(())
    }

    fn async_annotation(
        &mut self,
        fact: &crate::annotation::AsyncCallableFact,
    ) -> Result<AsyncAnnotationResult> {
        let safe = |annotation: String| {
            (annotation.len() <= crate::async_metadata::MAX_ANNOTATION_BYTES).then_some(annotation)
        };
        let (outcome, parse_facts) = match &fact.observation {
            AnnotationObservation::Absent => {
                return Ok(AsyncAnnotationResult::Available(None));
            }
            AnnotationObservation::Declared {
                form: AnnotationForm::NoneValue,
                ..
            } => {
                return Ok(AsyncAnnotationResult::Available(Some("None".to_owned())));
            }
            AnnotationObservation::Declared {
                outcome,
                parse_facts,
                ..
            } => (outcome, parse_facts),
            AnnotationObservation::Inferred
            | AnnotationObservation::Unreadable
            | AnnotationObservation::Uninspected(_) => {
                return Ok(AsyncAnnotationResult::Unavailable(
                    LossReason::AnnotationUnavailable,
                ));
            }
        };

        if self.facts.literal_union_normalization() {
            if let Some(spelling) = AnnotationFacts::literal_union_spelling(&fact.observation) {
                return Ok(match safe(spelling.to_owned()) {
                    Some(spelling) => AsyncAnnotationResult::Available(Some(spelling)),
                    None => {
                        AsyncAnnotationResult::Unavailable(LossReason::AnnotationNotRepresentable)
                    }
                });
            }
            if AnnotationFacts::literal_union_fallback(&fact.observation).is_some() {
                return Ok(AsyncAnnotationResult::Unavailable(
                    LossReason::AnnotationNotRepresentable,
                ));
            }
        }
        if self.facts.typed_numpy_normalization()
            && AnnotationFacts::is_parsed_declaration(&fact.observation)
        {
            if let Some(spelling) = AnnotationFacts::typed_numpy_spelling(&fact.observation) {
                return Ok(match safe(spelling.to_owned()) {
                    Some(spelling) => AsyncAnnotationResult::Available(Some(spelling)),
                    None => {
                        AsyncAnnotationResult::Unavailable(LossReason::AnnotationNotRepresentable)
                    }
                });
            }
        }

        if *outcome != AnnotationOutcome::Parsed {
            return Ok(AsyncAnnotationResult::Unavailable(
                LossReason::AnnotationUnavailable,
            ));
        }
        if [
            ParseCause::Mapping,
            ParseCause::Sequence,
            ParseCause::Iterable,
            ParseCause::Iterator,
            ParseCause::Callable,
            ParseCause::ForbiddenName,
        ]
        .into_iter()
        .any(|cause| parse_facts.contains(cause))
        {
            return Ok(AsyncAnnotationResult::Unavailable(
                LossReason::AnnotationNotRepresentable,
            ));
        }
        // Async facts retain the declaration's annotation module. Nested lookup
        // needs that scope so local names match ordinary annotation resolution.
        let module = fact.source_module.clone();
        let Some(spelling) = self
            .annotation_text(&fact.awaited_type, &module, &fact.source_path)?
            .and_then(safe)
        else {
            return Ok(AsyncAnnotationResult::Unavailable(
                LossReason::AnnotationNotRepresentable,
            ));
        };
        Ok(AsyncAnnotationResult::Available(Some(spelling)))
    }

    fn check_annotation_context(
        &mut self,
        annotation: &str,
        scope: &IrAnnotationTypes,
        symbol: &str,
        position: Position,
    ) -> Result<bool> {
        self.tick()?;
        let canonical = annotation.parse::<Type>()?;
        let replay = Function::parse_ir_annotation(annotation, scope)?;
        if canonical != replay {
            self.loss(symbol, position, LossReason::AnnotationContextChanged)?;
            return Ok(true);
        }
        Ok(false)
    }

    pub(super) fn project_async_callables(
        &mut self,
    ) -> Result<Vec<crate::async_metadata::AsyncCallable>> {
        use crate::async_metadata::{AsyncCallable, AsyncRole as MetadataRole};

        if !self.facts.async_normalization() {
            return Ok(Vec::new());
        }

        let mut records = BTreeMap::<String, BTreeMap<MetadataRole, AsyncRecordFact>>::new();
        for ((source_path, source_role), fact) in self.facts.async_callables() {
            let awaited_return = match self.async_annotation(fact)? {
                AsyncAnnotationResult::Available(awaited_return) => awaited_return,
                AsyncAnnotationResult::Unavailable(reason) => {
                    self.loss(&fact.source_path, async_position(*source_role), reason)?;
                    continue;
                }
            };
            let metadata_role = match source_role {
                crate::annotation::AsyncRole::Callable => MetadataRole::Callable,
                crate::annotation::AsyncRole::Getter => MetadataRole::Getter,
            };
            let metadata_position = async_position(*source_role);
            let metadata_site = (fact.source_path.clone(), metadata_role);
            if !self
                .async_metadata_sites
                .iter()
                .any(|site| site == &metadata_site)
            {
                self.reserve_metadata(1)?;
                self.async_metadata_sites.insert(metadata_site);
            }

            // The capture walk records only bound IR sites that will actually be
            // serialized. Inherent aliases have their own records; omitted trait
            // aliases fall back to the proven declaring owner.
            let bound_paths = self
                .emitted_async_sites
                .remove(&(source_path.clone(), *source_role))
                .unwrap_or_else(|| {
                    BTreeSet::from([self
                        .facts
                        .member_owner(source_path)
                        .unwrap_or(source_path)
                        .to_owned()])
                });
            for path in bound_paths {
                self.tick()?;
                if path.len() > crate::async_metadata::MAX_PATH_BYTES {
                    self.loss(
                        &fact.source_path,
                        metadata_position.clone(),
                        LossReason::AnnotationNotRepresentable,
                    )?;
                    continue;
                }
                if let Some(existing) = records
                    .get(&path)
                    .and_then(|records_for_path| records_for_path.get(&metadata_role))
                {
                    match existing {
                        AsyncRecordFact::Unique(existing_return)
                            if existing_return == &awaited_return =>
                        {
                            continue;
                        }
                        AsyncRecordFact::Unique(_) => {
                            records
                                .get_mut(&path)
                                .expect("existing async path record")
                                .insert(metadata_role, AsyncRecordFact::Conflicting);
                            self.loss(
                                &path,
                                metadata_position.clone(),
                                LossReason::AnnotationNotRepresentable,
                            )?;
                            self.loss(
                                &fact.source_path,
                                metadata_position.clone(),
                                LossReason::AnnotationNotRepresentable,
                            )?;
                            continue;
                        }
                        AsyncRecordFact::Conflicting => {
                            self.loss(
                                &fact.source_path,
                                metadata_position.clone(),
                                LossReason::AnnotationNotRepresentable,
                            )?;
                            continue;
                        }
                    }
                }
                self.reserve_metadata(1usize.saturating_add(overload_annotation_nodes(
                    awaited_return.as_deref().unwrap_or_default(),
                )))?;
                records.entry(path).or_default().insert(
                    metadata_role,
                    AsyncRecordFact::Unique(awaited_return.clone()),
                );
            }
        }
        Ok(records
            .into_iter()
            .flat_map(|(path, roles)| {
                roles
                    .into_iter()
                    .filter_map(move |(role, record)| match record {
                        AsyncRecordFact::Unique(awaited_return) => Some(AsyncCallable {
                            path: path.clone(),
                            role,
                            awaited_return,
                        }),
                        AsyncRecordFact::Conflicting => None,
                    })
            })
            .collect())
    }

    pub(super) fn record_emitted_async_site(
        &mut self,
        path: String,
        role: crate::annotation::AsyncRole,
    ) -> Result<()> {
        if !self.facts.async_normalization() {
            return Ok(());
        }
        let source_path = if self.facts.get_async_callable(&path, role).is_some() {
            path.clone()
        } else if let Some(owner) = self.facts.member_owner(&path) {
            if self.facts.get_async_callable(owner, role).is_some() {
                owner.to_owned()
            } else {
                return Ok(());
            }
        } else {
            return Ok(());
        };
        let metadata_role = match role {
            crate::annotation::AsyncRole::Callable => crate::async_metadata::AsyncRole::Callable,
            crate::annotation::AsyncRole::Getter => crate::async_metadata::AsyncRole::Getter,
        };
        let metadata_site = (path.clone(), metadata_role);
        if !self
            .async_metadata_sites
            .iter()
            .any(|site| site == &metadata_site)
        {
            self.reserve_metadata(1)?;
            self.async_metadata_sites.insert(metadata_site);
        }
        let key = (source_path, role);
        if !self
            .emitted_async_sites
            .get(&key)
            .is_some_and(|paths| paths.contains(&path))
        {
            self.reserve_metadata(1)?;
            self.emitted_async_sites
                .entry(key)
                .or_default()
                .insert(path);
        }
        Ok(())
    }

    pub(super) fn capture_enum_value_losses(&mut self) -> Result<()> {
        for (path, observation) in self.enum_value_observations {
            self.tick()?;
            let reason = match observation {
                crate::live_enum_values::LiveEnumValuesResult::Recognized { .. } => continue,
                crate::live_enum_values::LiveEnumValuesResult::Unsupported {
                    shape: crate::live_enum_values::EnumClassShape::Flag(_),
                    ..
                } => LossReason::FlagEnum,
                crate::live_enum_values::LiveEnumValuesResult::Unsupported { .. }
                | crate::live_enum_values::LiveEnumValuesResult::Unreadable
                | crate::live_enum_values::LiveEnumValuesResult::OverLimit { .. } => {
                    LossReason::MissingObservation
                }
            };
            self.loss(path, Position::Definition, reason)?;
        }
        Ok(())
    }

    pub(super) fn capture_observation_losses(&mut self, schema: &SchemaIr) -> Result<()> {
        use crate::annotation::{CaptureMember, OverloadObservation, QualifiedOwnership};
        let Some(facts) = self.facts.capture() else {
            return Ok(());
        };
        // An import can fully represent a nested class alias, but only when the
        // imported canonical class and its owner both survived in this same
        // real module. Keep descendant paths and aliases of unretained classes
        // as explicit ownership losses.
        let mut represented_nested_aliases = BTreeSet::new();
        let mut pending = schema.modules.iter().collect::<Vec<_>>();
        while let Some(module) = pending.pop() {
            self.tick()?;
            let classes = module
                .classes
                .iter()
                .map(|class| class.name.as_str())
                .collect::<BTreeSet<_>>();
            self.reserve(classes.len())?;
            for import in &module.imports {
                self.tick()?;
                let Some(owner) = self
                    .nested_owners
                    .and_then(|owners| owners.get(&import.origin))
                else {
                    continue;
                };
                let direct_module_target = import
                    .target
                    .strip_prefix(module.name.as_str())
                    .and_then(|target| target.strip_prefix('.'))
                    .is_some_and(|target| !target.is_empty() && !target.contains('.'));
                if direct_module_target
                    && classes.contains(import.origin.as_str())
                    && classes.contains(owner.as_str())
                    && represented_nested_aliases.insert(import.target.as_str())
                {
                    self.reserve(1)?;
                }
            }
            pending.extend(&module.submodules);
        }
        for (key, observation) in &facts.observations {
            self.tick()?;
            let position = match key.member {
                CaptureMember::Definition | CaptureMember::Callable => Position::Definition,
                CaptureMember::Getter => Position::Getter,
                CaptureMember::Setter => Position::Setter,
            };
            let represented_nested_definition = key.member == CaptureMember::Definition
                && (self
                    .nested_owners
                    .is_some_and(|owners| owners.contains_key(&key.path))
                    || represented_nested_aliases.contains(key.path.as_str()));
            let ownership = match observation.ownership {
                QualifiedOwnership::FitsBinding => None,
                QualifiedOwnership::Nested if represented_nested_definition => None,
                QualifiedOwnership::Nested => Some(LossReason::NestedOwnership),
                QualifiedOwnership::Unavailable => Some(LossReason::OwnershipUnavailable),
            };
            if let Some(reason) = ownership {
                self.loss(&key.path, position.clone(), reason)?;
            }
            let overloads = match observation.overloads {
                None | Some(OverloadObservation::Empty) => None,
                Some(OverloadObservation::Present)
                    if self.represented_overloads.contains(&key.path) =>
                {
                    None
                }
                Some(OverloadObservation::Present) => Some(LossReason::Overloads),
                Some(OverloadObservation::Unavailable) => Some(LossReason::OverloadsUnavailable),
                Some(OverloadObservation::Unreadable) => Some(LossReason::OverloadsUnreadable),
            };
            if let Some(reason) = overloads {
                self.loss(&key.path, position, reason)?;
            }
        }
        Ok(())
    }

    pub(super) fn check_annotation_contexts(&mut self, schema: &mut SchemaIr) -> Result<()> {
        // Keep one local reader table at a time. Global qualified mappings appear
        // in every table, so retaining all tables would make the working set grow
        // with both module count and the number of captured type names.
        let shared = IrSchemaAnnotations::new(&schema.modules);
        let mut repairs: BTreeMap<String, BTreeSet<AnnotationSlot>> = BTreeMap::new();
        let mut pending = schema.modules.iter().collect::<Vec<_>>();
        while let Some(module) = pending.pop() {
            self.tick()?;
            let scope = IrAnnotationTypes::new(Module::ir_annotation_types(module, &shared));
            let facts = self.facts;
            let mut check = |annotation: &str,
                             symbol: &str,
                             position: Position,
                             slot: AnnotationSlot|
             -> Result<()> {
                if self.check_annotation_context(annotation, &scope, symbol, position)? {
                    self.reserve(1)?;
                    repairs.entry(symbol.to_owned()).or_default().insert(slot);
                }
                Ok(())
            };
            let functions = module
                .functions
                .iter()
                .chain(module.classes.iter().flat_map(|class| &class.methods));
            for function in functions {
                let (kind, receiver) = match function.kind {
                    FunctionKindIr::Function => (CallableKind::Function, false),
                    FunctionKindIr::Closure => (CallableKind::Closure, false),
                    FunctionKindIr::Method { method_type } => (
                        CallableKind::Method,
                        matches!(
                            method_type,
                            MethodKindIr::Instance
                                | MethodKindIr::Constructor
                                | MethodKindIr::Callable
                        ),
                    ),
                };
                for (index, parameter) in function.params.iter().enumerate() {
                    let original = index
                        .checked_sub(usize::from(receiver))
                        .and_then(|index| {
                            facts
                                .get_callable(&function.name, kind)?
                                .bindings
                                .get(index)?
                                .original
                        })
                        .unwrap_or(index);
                    check(
                        &parameter.annotation,
                        &function.name,
                        Position::Parameter(original),
                        AnnotationSlot::Parameter(index),
                    )?;
                }
                check(
                    &function.return_type,
                    &function.name,
                    Position::Return,
                    AnnotationSlot::Return,
                )?;
            }
            let properties = module
                .properties
                .iter()
                .chain(module.classes.iter().flat_map(|class| &class.properties));
            for property in properties {
                check(
                    &property.py_type,
                    &property.name,
                    Position::Getter,
                    AnnotationSlot::Getter,
                )?;
                if let Some(setter) = &property.setter_type {
                    check(
                        setter,
                        &property.name,
                        Position::Setter,
                        AnnotationSlot::Setter,
                    )?;
                }
            }
            pending.extend(&module.submodules);
        }
        // Clearing an annotation cannot change any declaration or import used by
        // the checked tables. Empty text cannot be shadowed; IR maps it to PyNone,
        // which has the same dynamic owned/borrowed/preprocessing behavior as Any.
        let mut pending = schema.modules.iter_mut().collect::<Vec<_>>();
        while let Some(module) = pending.pop() {
            self.tick()?;
            let functions = module.functions.iter_mut().chain(
                module
                    .classes
                    .iter_mut()
                    .flat_map(|class| &mut class.methods),
            );
            for function in functions {
                if let Some(slots) = repairs.get(&function.name) {
                    for (index, parameter) in function.params.iter_mut().enumerate() {
                        if slots.contains(&AnnotationSlot::Parameter(index)) {
                            parameter.annotation.clear();
                        }
                    }
                    if slots.contains(&AnnotationSlot::Return) {
                        function.return_type.clear();
                    }
                }
            }
            let properties = module.properties.iter_mut().chain(
                module
                    .classes
                    .iter_mut()
                    .flat_map(|class| &mut class.properties),
            );
            for property in properties {
                if let Some(slots) = repairs.get(&property.name) {
                    if slots.contains(&AnnotationSlot::Getter) {
                        property.py_type.clear();
                    }
                    if slots.contains(&AnnotationSlot::Setter) {
                        if let Some(setter) = &mut property.setter_type {
                            setter.clear();
                        }
                    }
                }
            }
            pending.extend(&mut module.submodules);
        }
        Ok(())
    }
}
