//! Python-free capture projection, separate from ordinary Rust emission.
//! Discovery completeness stays separate from representation losses.

use std::collections::{BTreeMap, BTreeSet};

use super::{Class, Function, FunctionType, MethodType, Module, Property, PyEnum};
use crate::{
    Config, Result,
    annotation::{
        AnnotationFacts, AnnotationForm, AnnotationObservation, AnnotationOutcome, CallableKind,
        ParseCause, PropertyTypeOrigin, UninspectedReason,
    },
    planning::Type,
    report::{
        DiagnosticCode, DiscoveryOutcome, DomainDiagnostic, DomainSeverity, KnownDiagnosticCode,
    },
    resource::{BudgetTracker, ResourceKind, ResourcePhase},
    schema::{
        ClassIr, EnumAliasIr, EnumIr, EnumKindIr, EnumVariantIr, FunctionIr, FunctionKindIr,
        ImportIr, MethodKindIr, ModuleIr, ParameterIr, ParameterKindIr, PropertyIr, SchemaIr,
    },
};

pub(crate) use crate::capture::{
    CaptureDiscovery as DiscoveryStatus, CaptureLoss as Loss, CaptureLossReason as LossReason,
    CaptureObservation as AcquisitionObservation, CapturePosition as Position,
};

#[derive(Debug)]
pub(crate) struct Projection {
    pub(crate) schema: SchemaIr,
    pub(crate) losses: Vec<Loss>,
    pub(crate) discovery: DiscoveryStatus,
}

type AcquisitionKey = (String, Option<String>, Option<String>);

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum AnnotationSlot {
    Parameter(usize),
    Return,
    Getter,
    Setter,
}

#[derive(Clone, Copy)]
enum MemberKind {
    Inherent,
    Method,
    Property,
}

struct Projector<'a> {
    facts: &'a AnnotationFacts,
    include_docs: bool,
    classes: BTreeMap<String, &'a Class>,
    nominal_paths: BTreeSet<String>,
    losses: BTreeSet<Loss>,
    discovery_complete: bool,
    acquisition_observations: BTreeMap<AcquisitionKey, u64>,
    budget: &'a BudgetTracker,
    nodes: usize,
    visits: usize,
}

pub(crate) fn checkpoint(budget: &BudgetTracker) -> Result<()> {
    budget.checkpoint_wall(ResourcePhase::Normalization)?;
    budget.checkpoint_peak_rss_delta(ResourcePhase::Normalization)
}

/// Reject excessive depth before any recursive projection or schema indexing.
pub(crate) fn check_input(
    modules: &[Module],
    facts: &AnnotationFacts,
    diagnostics: &[DomainDiagnostic],
    budget: &BudgetTracker,
) -> Result<()> {
    checkpoint(budget)?;
    let mut observations = facts
        .capture_resource_nodes()
        .saturating_add(diagnostics.len());
    let mut pending = modules
        .iter()
        .map(|module| (module, 0usize))
        .collect::<Vec<_>>();
    let mut visits = 0usize;
    while let Some((module, depth)) = pending.pop() {
        if depth > crate::schema_validation::MAX_SUBMODULE_DEPTH {
            return Err(crate::PyBindgenError::CodegenError(format!(
                "capture submodule nesting exceeds the supported depth ({})",
                crate::schema_validation::MAX_SUBMODULE_DEPTH,
            )));
        }
        observations = observations.saturating_add(module.diagnostics.len());
        pending.extend(module.submodules.iter().map(|child| (child, depth + 1)));
        visits += 1;
        if visits % 128 == 0 {
            checkpoint(budget)?;
        }
    }
    budget.check_structure(
        ResourcePhase::Normalization,
        crate::normalized::structural_resources(modules),
    )?;
    budget.check_whole_resource(
        ResourceKind::ModelNodes,
        ResourcePhase::Normalization,
        observations as u128,
    )?;
    checkpoint(budget)
}

/// Project only acquired modules. Callers finish dependency discovery and meter
/// this input before entering this Python-free boundary.
#[cfg(test)]
pub(crate) fn project(
    modules: &[Module],
    facts: &AnnotationFacts,
    cfg: &Config,
) -> Result<Projection> {
    project_with_diagnostics(modules, facts, cfg, &[])
}

#[cfg(test)]
pub(crate) fn project_with_diagnostics(
    modules: &[Module],
    facts: &AnnotationFacts,
    cfg: &Config,
    dependency_diagnostics: &[DomainDiagnostic],
) -> Result<Projection> {
    let budget = BudgetTracker::new(crate::GenerationBudget::default());
    project_metered(modules, facts, cfg, dependency_diagnostics, &budget)
}

pub(crate) fn project_metered(
    modules: &[Module],
    facts: &AnnotationFacts,
    cfg: &Config,
    dependency_diagnostics: &[DomainDiagnostic],
    budget: &BudgetTracker,
) -> Result<Projection> {
    check_input(modules, facts, dependency_diagnostics, budget)?;
    let mut projector = Projector {
        facts,
        include_docs: cfg.generate_docs,
        classes: BTreeMap::new(),
        nominal_paths: BTreeSet::new(),
        losses: BTreeSet::new(),
        discovery_complete: true,
        acquisition_observations: BTreeMap::new(),
        budget,
        nodes: 0,
        visits: 0,
    };
    projector.capture_observation_losses()?;
    for diagnostic in dependency_diagnostics {
        projector.acquisition_diagnostic(diagnostic, "<dependency>")?;
    }
    let mut pending = modules.iter().collect::<Vec<_>>();
    while let Some(module) = pending.pop() {
        projector.tick()?;
        let module_path = module.name.to_py();
        for diagnostic in &module.diagnostics {
            projector.acquisition_diagnostic(diagnostic, &module_path)?;
        }
        for class in &module.classes {
            projector.reserve(2)?;
            projector.classes.insert(class.name.to_py(), class);
            projector.nominal_paths.insert(class.name.to_py());
            for failure in facts.class_failures(&class.name.to_py()) {
                use crate::annotation::ClassAnnotationIssue;
                let code = match failure.issue {
                    ClassAnnotationIssue::HierarchyUnavailable => {
                        "capture_class_hierarchy_unavailable"
                    }
                    ClassAnnotationIssue::OwnerDictionaryUnavailable => {
                        "capture_class_dictionary_unavailable"
                    }
                    ClassAnnotationIssue::DeclarationsUnavailable => {
                        "capture_class_declarations_unknown"
                    }
                    ClassAnnotationIssue::DeferredAnnotationsUnreadable => {
                        "capture_class_deferred_annotations_unreadable"
                    }
                    ClassAnnotationIssue::MappingUnreadable => {
                        "capture_class_annotation_mapping_unreadable"
                    }
                    ClassAnnotationIssue::EntryUnreadable => {
                        "capture_class_annotation_entry_unreadable"
                    }
                    ClassAnnotationIssue::NameInvalid => "capture_class_annotation_name_invalid",
                };
                projector.discovery_complete = false;
                projector.observe_acquisition(
                    code,
                    Some(class.name.to_py()),
                    Some(failure.owner.clone()),
                )?;
            }
        }
        for py_enum in &module.enums {
            if !matches!(
                py_enum.kind,
                super::enumeration::PyEnumKind::Flag | super::enumeration::PyEnumKind::IntFlag
            ) {
                projector.reserve(1)?;
                projector.nominal_paths.insert(py_enum.name.to_py());
            }
        }
        projector.reserve(module.type_vars.len())?;
        projector
            .nominal_paths
            .extend(module.type_vars.iter().map(|item| item.name.to_py()));
        pending.extend(&module.submodules);
    }
    let mut schema = SchemaIr {
        modules: modules
            .iter()
            .map(|module| projector.module(module))
            .collect::<Result<_>>()?,
    };
    // Retained definitions are portable input for later emission policies. Do not
    // hide invalid captured surfaces behind this run's disabled Rust categories.
    let validation_cfg = Config::default();
    projector.repair_graph(&mut schema, &validation_cfg)?;
    projector.check_annotation_contexts(&mut schema)?;
    // A collection of individually plausible declarations is not yet valid IR.
    budget.check_structure(
        ResourcePhase::Validation,
        crate::external_ir::ExternalIrState::schema_resources(&schema)?,
    )?;
    checkpoint(budget)?;
    crate::schema_validation::validate_schema(&schema, &validation_cfg)?;
    checkpoint(budget)?;
    Ok(Projection {
        schema,
        losses: projector.losses.into_iter().collect(),
        discovery: DiscoveryStatus {
            complete: projector.discovery_complete,
            observations: projector
                .acquisition_observations
                .into_iter()
                .map(
                    |((code, path, owner), occurrences)| AcquisitionObservation {
                        code,
                        path,
                        owner,
                        occurrences,
                    },
                )
                .collect(),
        },
    })
}

impl Projector<'_> {
    fn tick(&mut self) -> Result<()> {
        self.visits = self.visits.wrapping_add(1);
        if self.visits % 128 == 0 {
            checkpoint(self.budget)?;
        }
        Ok(())
    }

    fn reserve(&mut self, count: usize) -> Result<()> {
        self.tick()?;
        let nodes = self.nodes.saturating_add(count);
        self.budget.check_whole_resource(
            ResourceKind::ModelNodes,
            ResourcePhase::Normalization,
            nodes as u128,
        )?;
        self.nodes = nodes;
        Ok(())
    }

    fn observe_acquisition(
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

    fn acquisition_diagnostic(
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

    fn repair_graph(&mut self, schema: &mut SchemaIr, cfg: &Config) -> Result<()> {
        // Resolve against the complete candidate first so valid chains and
        // synthetic parents do not depend on module or import iteration order.
        let mut missing_imports: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        let mut pending = schema.modules.iter().collect::<Vec<_>>();
        while let Some(module) = pending.pop() {
            self.tick()?;
            // Missing edges may be omitted; malformed paths and duplicate prelude
            // entries must not disappear before the final validator sees them.
            crate::schema_validation::validate_capture_edges(module)?;
            for import in &module.imports {
                self.tick()?;
                if !crate::schema_validation::resolves_schema_path(
                    &schema.modules,
                    &import.origin,
                    cfg,
                )? {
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
        let mut pending = schema.modules.iter().collect::<Vec<_>>();
        while let Some(module) = pending.pop() {
            self.tick()?;
            for name in &module.prelude {
                self.tick()?;
                let path = format!("{}.{name}", module.name);
                if !crate::schema_validation::resolves_schema_path(&schema.modules, &path, cfg)? {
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

    fn capture_observation_losses(&mut self) -> Result<()> {
        use crate::annotation::{CaptureMember, OverloadObservation, QualifiedOwnership};
        let Some(facts) = self.facts.capture() else {
            return Ok(());
        };
        for (key, observation) in &facts.observations {
            self.tick()?;
            let position = match key.member {
                CaptureMember::Definition | CaptureMember::Callable => Position::Definition,
                CaptureMember::Getter => Position::Getter,
                CaptureMember::Setter => Position::Setter,
            };
            let ownership = match observation.ownership {
                QualifiedOwnership::FitsBinding => None,
                QualifiedOwnership::Nested => Some(LossReason::NestedOwnership),
                QualifiedOwnership::Unavailable => Some(LossReason::OwnershipUnavailable),
            };
            if let Some(reason) = ownership {
                self.loss(&key.path, position.clone(), reason)?;
            }
            let overloads = match observation.overloads {
                None | Some(OverloadObservation::Empty) => None,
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

    fn check_annotation_contexts(&mut self, schema: &mut SchemaIr) -> Result<()> {
        // Keep one local reader table at a time. Global qualified mappings appear
        // in every table, so retaining all tables would make the working set grow
        // with both module count and the number of captured type names.
        let shared = super::IrSchemaAnnotations::new(&schema.modules);
        let mut repairs: BTreeMap<String, BTreeSet<AnnotationSlot>> = BTreeMap::new();
        let mut pending = schema.modules.iter().collect::<Vec<_>>();
        while let Some(module) = pending.pop() {
            self.tick()?;
            let scope = super::IrAnnotationTypes::new(Module::ir_annotation_types(module, &shared));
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
            for function in module
                .functions
                .iter()
                .chain(module.classes.iter().flat_map(|class| &class.methods))
            {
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
            for property in module
                .properties
                .iter()
                .chain(module.classes.iter().flat_map(|class| &class.properties))
            {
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
            for function in module.functions.iter_mut().chain(
                module
                    .classes
                    .iter_mut()
                    .flat_map(|class| &mut class.methods),
            ) {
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
            for property in module.properties.iter_mut().chain(
                module
                    .classes
                    .iter_mut()
                    .flat_map(|class| &mut class.properties),
            ) {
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

    fn check_annotation_context(
        &mut self,
        annotation: &str,
        scope: &super::IrAnnotationTypes,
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

    fn docstring(&self, value: Option<&str>) -> Option<String> {
        value.filter(|_| self.include_docs).map(str::to_owned)
    }

    fn loss(&mut self, symbol: &str, position: Position, reason: LossReason) -> Result<()> {
        let loss = Loss {
            symbol: symbol.to_owned(),
            position,
            reason,
        };
        self.tick()?;
        if !self.losses.contains(&loss) {
            self.reserve(1)?;
            self.losses.insert(loss);
        }
        Ok(())
    }

    fn module(&mut self, module: &Module) -> Result<ModuleIr> {
        self.reserve(1 + module.prelude.len() + module.imports.len() + module.type_vars.len())?;
        let name = module.name.to_py();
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
            functions: module
                .functions
                .iter()
                .map(|item| self.function(item, &name, item.name.to_py()))
                .collect::<Result<_>>()?,
            properties: module
                .properties
                .iter()
                .map(|item| self.property(item, &name, item.name.to_py(), false))
                .collect::<Result<Vec<_>>>()?
                .into_iter()
                .flatten()
                .collect(),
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

    fn class(&mut self, class: &Class, module: &str) -> Result<ClassIr> {
        self.reserve(1 + class.direct_base_classes.len())?;
        let name = class.name.to_py();
        let mut base_classes = Vec::new();
        for base in &class.direct_base_classes {
            self.tick()?;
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
                methods.push(self.function(method, module, bound)?);
            }
        }
        let mut properties = Vec::new();
        for property in &class.properties {
            let bound = format!("{name}.{}", property.name.name().as_py());
            if !self.inherited(&bound, &name, MemberKind::Property)? {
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

    fn inherited(&mut self, member: &str, class: &str, kind: MemberKind) -> Result<bool> {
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

    fn function(&mut self, function: &Function, module: &str, name: String) -> Result<FunctionIr> {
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
                )
            })
            .unwrap_or(module);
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
                super::function::ParameterKind::PositionalOnly => ParameterKindIr::PositionalOnly,
                super::function::ParameterKind::PositionalOrKeyword => {
                    ParameterKindIr::PositionalOrKeyword
                }
                super::function::ParameterKind::VarPositional => ParameterKindIr::VarPositional,
                super::function::ParameterKind::KeywordOnly => ParameterKindIr::KeywordOnly,
                super::function::ParameterKind::VarKeyword => ParameterKindIr::VarKeyword,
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
                    module,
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
            module,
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

    fn property(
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
        let module = observations
            .and_then(|item| source_module(&item.source_member, class_member))
            .unwrap_or(module);
        let declaration = self.facts.get_class_field(&name);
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
            module,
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
                    module,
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

    fn enumeration(&mut self, py_enum: &PyEnum) -> Result<Option<EnumIr>> {
        self.reserve(1 + py_enum.variants.len() + py_enum.aliases.len())?;
        use super::enumeration::PyEnumKind;
        let name = py_enum.name.to_py();
        let kind = match py_enum.kind {
            PyEnumKind::Enum => EnumKindIr::Enum,
            PyEnumKind::IntEnum => EnumKindIr::IntEnum,
            PyEnumKind::StrEnum => EnumKindIr::StrEnum,
            PyEnumKind::Flag | PyEnumKind::IntFlag => {
                self.loss(&name, Position::Definition, LossReason::FlagEnum)?;
                return Ok(None);
            }
        };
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
            is_flag: false,
            is_open: false,
            string_backed: false,
            plain_mirror: false,
        }))
    }

    fn annotation(
        &mut self,
        typ: &Type,
        observation: Option<&AnnotationObservation>,
        module: &str,
        symbol: &str,
        position: Position,
    ) -> Result<String> {
        self.tick()?;
        use AnnotationObservation as Observation;
        // The live runtime-value parser retains None as Unknown. Its explicit
        // observation distinguishes it from an absent or failed declaration.
        if matches!(
            observation,
            Some(Observation::Declared {
                form: AnnotationForm::NoneValue,
                ..
            })
        ) {
            return Ok("None".to_owned());
        }
        let reason = match observation {
            None => Some(LossReason::MissingObservation),
            Some(
                Observation::Unreadable
                | Observation::Declared {
                    outcome:
                        AnnotationOutcome::Unmapped
                        | AnnotationOutcome::ParseFailed
                        | AnnotationOutcome::UntrustedSource,
                    ..
                },
            ) => Some(LossReason::AnnotationUnavailable),
            Some(Observation::Uninspected(
                UninspectedReason::AsyncResult | UninspectedReason::AsyncSetter,
            )) => Some(LossReason::AsyncSemantics),
            Some(Observation::Declared { parse_facts, .. })
                if [
                    ParseCause::Mapping,
                    ParseCause::Sequence,
                    ParseCause::Iterable,
                    ParseCause::Iterator,
                    ParseCause::Callable,
                    ParseCause::ForbiddenName,
                ]
                .into_iter()
                .any(|cause| parse_facts.contains(cause)) =>
            {
                Some(LossReason::AnnotationNotRepresentable)
            }
            _ => None,
        };
        if let Some(reason) = reason {
            self.loss(symbol, position.clone(), reason)?;
        }
        Ok(match annotation_text(typ, module, &self.nominal_paths, 0) {
            Some(annotation) => annotation,
            None => {
                self.loss(symbol, position, LossReason::AnnotationNotRepresentable)?;
                "typing.Any".to_owned()
            }
        })
    }
}

fn source_module(source_member: &str, class_member: bool) -> Option<&str> {
    let (owner, _) = source_member.rsplit_once('.')?;
    if class_member {
        owner.rsplit_once('.').map(|(module, _)| module)
    } else {
        Some(owner)
    }
}

#[test]
fn capture_standard_looking_namespace_cannot_silently_reinterpret_native_types() {
    let cfg = Config::default();
    let ir = serde_json::from_str::<ModuleIr>(
        r#"{
        "name":"builtins", "is_package":false,
        "classes":[{"name":"builtins.int"}],
        "functions":[{"name":"builtins.echo", "kind":"Function",
            "params":[{"name":"value", "kind":"PositionalOrKeyword", "annotation":"Any"}]}]
    }"#,
    )
    .unwrap();
    let mut module = Module::from_ir(&cfg, &ir).unwrap();
    // A native live type remains a primitive even when its defining class is in
    // the acquired graph. Authored IR gives that local class stronger precedence.
    module.functions[0].parameters[0].annotation = Type::PyInt;
    module.functions[0].return_annotation = Type::PyInt;
    let projected = project(&[module], &AnnotationFacts::default(), &cfg).unwrap();
    let function = &projected.schema.modules[0].functions[0];
    assert!(function.params[0].annotation.is_empty());
    assert!(function.return_type.is_empty());
    for position in [Position::Parameter(0), Position::Return] {
        assert!(projected.losses.contains(&Loss {
            symbol: "builtins.echo".into(),
            position,
            reason: LossReason::AnnotationContextChanged
        }));
    }
}

/// Canonical text for the supported retained tree. Unknown has the same dynamic
/// generated mapping as Any; unsupported shapes report a loss at the whole slot.
fn annotation_text(
    typ: &Type,
    module: &str,
    nominal_paths: &BTreeSet<String>,
    depth: usize,
) -> Option<String> {
    if depth >= 32 {
        return None;
    }
    let child = |typ: &Type| annotation_text(typ, module, nominal_paths, depth + 1);
    let generic = |head: &str, typ: &Type| child(typ).map(|inner| format!("{head}[{inner}]"));
    let multiple = |head: &str, types: &[Type]| {
        let items = types.iter().map(child).collect::<Option<Vec<_>>>()?;
        Some(format!("{head}[{}]", items.join(", ")))
    };
    Some(match typ {
        Type::PyAny | Type::Unknown => "typing.Any".to_owned(),
        Type::Other(name) => {
            if nominal_paths.contains(name) || name == "numpy.ndarray" {
                name.clone()
            } else {
                let qualified = format!("{module}.{name}");
                if nominal_paths.contains(&qualified) {
                    qualified
                } else {
                    return None;
                }
            }
        }
        Type::PyBool => "builtins.bool".to_owned(),
        Type::PyByteArray => "builtins.bytearray".to_owned(),
        Type::PyBytes => "builtins.bytes".to_owned(),
        Type::PyFloat => "builtins.float".to_owned(),
        Type::PyInt => "builtins.int".to_owned(),
        Type::PyString => "builtins.str".to_owned(),
        Type::Optional(inner) => return generic("typing.Optional", inner),
        Type::Union(types) if types.len() >= 2 => return multiple("typing.Union", types),
        Type::Union(_) => return None,
        Type::PyNone => "None".to_owned(),
        // Collection/Array are IR-only semantics even if supplied as live strings.
        Type::Collection(_) | Type::FixedArray(..) => return None,
        Type::PyDict {
            key_type,
            value_type,
        } => format!(
            "builtins.dict[{}, {}]",
            child(key_type)?,
            child(value_type)?
        ),
        Type::PyFrozenSet(inner) => return generic("builtins.frozenset", inner),
        Type::PyList(inner) => return generic("builtins.list", inner),
        Type::PySet(inner) => return generic("builtins.set", inner),
        Type::PyTuple(types) if !types.is_empty() => return multiple("builtins.tuple", types),
        Type::PyTuple(_) => return None,
        Type::IpV4Addr => "ipaddress.IPv4Address".to_owned(),
        Type::IpV6Addr => "ipaddress.IPv6Address".to_owned(),
        Type::Path => "pathlib.Path".to_owned(),
        Type::PySlice => "builtins.slice".to_owned(),
        Type::PyComplex => "builtins.complex".to_owned(),
        #[cfg(not(Py_LIMITED_API))]
        Type::PyDate => "datetime.date".to_owned(),
        #[cfg(not(Py_LIMITED_API))]
        Type::PyDateTime => "datetime.datetime".to_owned(),
        Type::PyDelta => "datetime.timedelta".to_owned(),
        #[cfg(not(Py_LIMITED_API))]
        Type::PyTime => "datetime.time".to_owned(),
        #[cfg(not(Py_LIMITED_API))]
        Type::PyTzInfo => "datetime.tzinfo".to_owned(),
        Type::PyCapsule => "builtins.capsule".to_owned(),
        Type::PyCFunction => "builtins.cfunction".to_owned(),
        #[cfg(not(Py_LIMITED_API))]
        Type::PyCode => "builtins.code".to_owned(),
        Type::PyEllipsis => "...".to_owned(),
        #[cfg(all(not(Py_LIMITED_API), not(any(PyPy, GraalPy))))]
        Type::PyFrame => "builtins.frame".to_owned(),
        Type::PyFunction {
            param_types,
            return_annotation,
        } if param_types == &[Type::PyEllipsis] && **return_annotation == Type::Unknown => {
            "builtins.function".to_owned()
        }
        Type::PyFunction { .. } => return None,
        Type::PyModule => "builtins.module".to_owned(),
        #[cfg(not(PyPy))]
        Type::PySuper => "builtins.super".to_owned(),
        Type::PyTraceback => "builtins.traceback".to_owned(),
        Type::PyType => "builtins.type".to_owned(),
    })
}
