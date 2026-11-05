//! Selected-member emission state.
//!
//! Selection can discover additional required members while an emission pass is
//! walking the hierarchy.  This context keeps that set monotonic and lets the
//! hierarchy validation pass reuse a member lowered for the same Rust namespace.

use super::{
    Function, FunctionImplementation, FunctionType, ImportModeView, LocalTypes, Path, Property,
    PropertyOwner,
};
use crate::annotation::{AnnotationFacts, AsyncRole, PropertyAccessor, RetainedAnnotationScope};
use crate::emission::selected::SelectionAccounting;
use crate::report::DomainDiagnostic;
use crate::syntax::function::MethodType;
use crate::{Config, Result};
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::rc::Rc;

/// A live lookup can dispatch through a descendant while its annotations belong to an
/// ancestor. These acquired facts never replace the function's runtime dispatch path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct MemberScope {
    pub(crate) source_member: Path,
    pub(crate) annotation_scope: Path,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct CacheKey {
    member: Path,
    source_member: Path,
    emitting_module: Option<Path>,
    lookup_scope: Option<Path>,
    declaration_owner: Option<Path>,
    annotation_scope: Option<Path>,
    setter_annotation_scope: Option<Path>,
    setter_declaration_owner: Option<Path>,
    dispatch: Option<FunctionType>,
    deduplicated: bool,
    builders: bool,
    async_return_handle: bool,
}

impl CacheKey {
    fn new(
        member: &Path,
        local_types: &LocalTypes,
        import_mode: &ImportModeView<'_>,
        builders: bool,
        source_member: &Path,
        dispatch: Option<FunctionType>,
        async_return_handle: bool,
    ) -> Self {
        let (emitting_module, lookup_scope, declaration_owner) = local_types.namespace_key();
        Self {
            member: member.clone(),
            source_member: source_member.clone(),
            emitting_module,
            lookup_scope,
            declaration_owner,
            setter_declaration_owner: None,
            annotation_scope: local_types.annotation_scope().as_deref().cloned(),
            setter_annotation_scope: None,
            dispatch,
            deduplicated: import_mode.uses_dedup_model(),
            builders,
            async_return_handle,
        }
    }
}

#[derive(Clone)]
struct CachedFunction {
    implementation: FunctionImplementation,
    diagnostics: Vec<DomainDiagnostic>,
    has_literal_union_helper: bool,
}

#[derive(Clone)]
struct CachedProperty {
    implementation: FunctionImplementation,
    has_literal_union_helper: bool,
}

/// Validated IR class members may use an unqualified leaf spelling.
pub(crate) fn qualified_member(owner: &Path, member: &Path) -> Path {
    if member.len() == 1 {
        owner.concat(member)
    } else {
        member.clone()
    }
}

/// Shared retained-member state for one fixed generation configuration.
///
/// The retained set is intentionally grow-only.  The cache is per namespace and
/// object model so a relative type path lowered in one module cannot be replayed in
/// another module. Helper-free implementations can be replayed directly; entries that
/// requested literal-union helpers are lowered again so the current module registry can
/// supply the right identities. Interior mutability is limited to this emission-local
/// cache; callers can pass the same context through class ancestor validation and final
/// assembly without cloning the context.
pub(crate) struct SelectedMembers {
    retained: RefCell<BTreeSet<Path>>,
    scopes: BTreeMap<Path, MemberScope>,
    functions: RefCell<HashMap<CacheKey, CachedFunction>>,
    properties: RefCell<HashMap<CacheKey, CachedProperty>>,
    accounting: Option<Rc<SelectionAccounting>>,
    /// Ordered retention answers observed while one class is being prepared.
    retention_log: RefCell<Option<Vec<(Path, bool)>>>,
    /// The latest pure render of each retained class, keyed by its complete inputs.
    class_renders: RefCell<HashMap<Path, (ClassRenderInputs, proc_macro2::TokenStream)>>,
}

/// Every input of a prepared class render that can differ between fixpoint rounds of one
/// selected emission. Everything else a class render reads (configuration, the normalized
/// plan, the completed module namespace, and builder entry names) is fixed for the whole
/// emission. Retained member surfaces reach a render only through answered retention
/// queries. Helper-free cache entries remain immutable; helper-bearing entries are
/// lowered against the current registry, and their returned identities are recorded
/// below. Equal retention answers and helper identities therefore prove an equal pure
/// class render for the fixed semantic inputs.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct ClassRenderInputs {
    pub(crate) namespace: (Option<Path>, Option<Path>, Option<Path>),
    pub(crate) annotation_scope: Option<Path>,
    pub(crate) deduplicated: bool,
    /// Ordered retention queries and answers, covering own and ancestor members,
    /// forwarder winners, overload groups, and the class itself.
    pub(crate) retention: Vec<(Path, bool)>,
    /// Literal-union helper identities returned by the module registry.
    pub(crate) helpers: Vec<syn::Ident>,
    /// Call-builder helper type identities reserved from the module allocator.
    pub(crate) builders: Vec<syn::Ident>,
}

#[cfg(test)]
thread_local! {
    /// Test-only switch that renders every prepared class, as before memoization.
    pub(crate) static CLASS_RENDER_MEMO: std::cell::Cell<bool> = const { std::cell::Cell::new(true) };
}

#[derive(Clone, Copy)]
pub(crate) struct SelectedPropertyPolicy<'a> {
    pub(crate) import_mode: &'a ImportModeView<'a>,
    pub(crate) explicit_none: bool,
    pub(crate) annotations: Option<&'a AnnotationFacts>,
    pub(crate) async_adapters: bool,
}

#[derive(Clone, Copy)]
pub(crate) struct SelectedFunctionPolicy<'a> {
    pub(crate) call_builders: bool,
    pub(crate) explicit_none: bool,
    pub(crate) annotations: Option<&'a AnnotationFacts>,
    pub(crate) async_return_handle: bool,
}

pub(crate) struct SelectedFunctionContext<'a, 'mode> {
    pub(crate) function: &'a Function,
    pub(crate) bound_owner: Option<&'a Path>,
    pub(crate) cfg: &'a Config,
    pub(crate) name_allocator: &'a mut super::naming::NameAllocator,
    pub(crate) local_types: &'a LocalTypes,
    pub(crate) diagnostics: &'a mut Vec<DomainDiagnostic>,
    pub(crate) import_mode: &'a ImportModeView<'mode>,
    pub(crate) policy: SelectedFunctionPolicy<'a>,
}

impl SelectedMembers {
    pub(crate) fn new(retained: BTreeSet<Path>) -> Self {
        Self {
            retained: RefCell::new(retained),
            scopes: BTreeMap::new(),
            functions: RefCell::new(HashMap::new()),
            properties: RefCell::new(HashMap::new()),
            accounting: None,
            retention_log: RefCell::new(None),
            class_renders: RefCell::new(HashMap::new()),
        }
    }

    pub(crate) fn with_accounting(mut self, accounting: Rc<SelectionAccounting>) -> Self {
        self.accounting = Some(accounting);
        self
    }

    pub(crate) fn charge(&self, amount: usize) -> Result<()> {
        if let Some(accounting) = &self.accounting {
            accounting.charge(amount)?;
        }
        Ok(())
    }

    pub(crate) fn with_scopes(mut self, scopes: BTreeMap<Path, MemberScope>) -> Self {
        self.scopes = scopes;
        self
    }

    /// Add newly discovered members without removing anything already retained.
    pub(crate) fn update_retained(&self, retained: BTreeSet<Path>) {
        self.retained.borrow_mut().extend(retained);
    }

    pub(crate) fn retains(&self, path: &Path) -> bool {
        let retained = self.retained.borrow().contains(path);
        if let Some(log) = self.retention_log.borrow_mut().as_mut() {
            log.push((path.clone(), retained));
        }
        retained
    }

    /// Start recording retention queries for one class preparation.
    pub(crate) fn record_retention(&self) {
        let previous = self.retention_log.borrow_mut().replace(Vec::new());
        debug_assert!(previous.is_none(), "class preparations do not nest");
    }

    /// Stop recording and return the ordered queries with their answers.
    pub(crate) fn finish_retention(&self) -> Vec<(Path, bool)> {
        self.retention_log.borrow_mut().take().unwrap_or_default()
    }

    /// Reuse this class's previous render when its complete inputs are unchanged.
    ///
    /// Only the pure token assembly is skipped: the caller has already run the class's
    /// whole preparation, including every validation, diagnostic, name reservation,
    /// cache decision, and charge. At most one entry is kept per class, holding the same
    /// shared tokens that the emission output carries.
    pub(crate) fn render_class(
        &self,
        class: &Path,
        inputs: ClassRenderInputs,
        render: impl FnOnce() -> proc_macro2::TokenStream,
    ) -> proc_macro2::TokenStream {
        #[cfg(test)]
        if !CLASS_RENDER_MEMO.with(std::cell::Cell::get) {
            return render();
        }
        if let Some((previous, tokens)) = self.class_renders.borrow().get(class) {
            if previous == &inputs {
                return tokens.clone();
            }
        }
        let tokens = render();
        self.class_renders
            .borrow_mut()
            .insert(class.clone(), (inputs, tokens.clone()));
        tokens
    }

    fn replay_function_names(
        function: &Function,
        name_allocator: &mut super::naming::NameAllocator,
        diagnostics: &mut Vec<DomainDiagnostic>,
        import_mode: &ImportModeView<'_>,
    ) {
        // Name allocation is deliberately replayed even when the lowered result is
        // cached or the member is omitted.  The allocator's full reservation state
        // must remain identical to an unselected generation. Omitted members keep
        // their naming diagnostics; cache hits discard this replay's diagnostics
        // and use the cached complete set exactly once.
        let _ = function.allocate_names(name_allocator, diagnostics, import_mode);
    }

    fn empty_function(function: &Function) -> FunctionImplementation {
        match function.typ {
            FunctionType::Method {
                typ: MethodType::InstanceMethod | MethodType::Callable | MethodType::Unknown,
                ..
            } => FunctionImplementation::empty_method(),
            FunctionType::Function | FunctionType::Closure | FunctionType::Method { .. } => {
                FunctionImplementation::empty_function()
            }
        }
    }

    /// Generate or replay one selected function.
    pub(crate) fn function(
        &self,
        context: SelectedFunctionContext<'_, '_>,
    ) -> Result<FunctionImplementation> {
        let SelectedFunctionContext {
            function,
            bound_owner,
            cfg,
            name_allocator,
            local_types,
            diagnostics,
            import_mode,
            policy,
        } = context;
        let SelectedFunctionPolicy {
            call_builders,
            explicit_none,
            annotations,
            async_return_handle,
        } = policy;
        self.charge(1)?;
        let member = match (bound_owner, &function.typ) {
            (Some(owner), _) => owner.concat(&Path::from(function.name.name().clone())),
            (None, FunctionType::Method { class_path, .. }) => {
                qualified_member(class_path, &function.name)
            }
            _ => function.name.clone(),
        };
        if !self.retains(&member) {
            Self::replay_function_names(function, name_allocator, diagnostics, import_mode);
            return Ok(Self::empty_function(function));
        }

        let scope = self.scopes.get(&member);
        let signature_scope =
            annotations.and_then(|facts| facts.callable_annotation_scope(&function.name.to_py()));
        let annotation_scope = signature_scope
            .map(RetainedAnnotationScope::module_or_builtins)
            .or_else(|| scope.map(|scope| scope.annotation_scope.clone()));
        let declaration_owner = annotations.and_then(|facts| {
            facts
                .callable_annotation_owner(&function.name.to_py())
                .and_then(|owner| facts.verified_nested_annotation_owner(owner))
        });
        let own_declaration = declaration_owner.as_ref().is_some_and(|owner| {
            bound_owner == Some(owner)
                && annotation_scope
                    .as_ref()
                    .is_some_and(|scope| local_types.has_original_lookup_for(scope))
        });
        let scoped_types = annotation_scope.and_then(|scope| {
            if own_declaration {
                declaration_owner
                    .as_ref()
                    .map(|owner| local_types.with_declaring_class(owner.clone()))
            } else if let Some(owner) = &declaration_owner {
                Some(local_types.scoped_to_declaration(scope, owner.clone()))
            } else if bound_owner.is_some() && signature_scope.is_some() {
                Some(local_types.scoped_to(scope))
            } else if local_types.annotation_scope().as_deref() == Some(&scope) {
                None
            } else {
                Some(local_types.scoped_to(scope))
            }
        });
        let local_types = scoped_types.as_ref().unwrap_or(local_types);
        let key = CacheKey::new(
            &member,
            local_types,
            import_mode,
            call_builders,
            scope.map_or(&member, |scope| &scope.source_member),
            Some(function.typ.clone()),
            async_return_handle,
        );

        let cached = self.functions.borrow().get(&key).cloned();
        let refreshing_helper = cached
            .as_ref()
            .is_some_and(|cached| cached.has_literal_union_helper);
        if let Some(cached) = cached {
            if !refreshing_helper {
                Self::replay_function_names(function, name_allocator, &mut Vec::new(), import_mode);
                diagnostics.extend(cached.diagnostics);
                return Ok(cached.implementation);
            }
        }

        // Cache refreshes retain the cache-hit charge; generating the member performs
        // the name allocations that a normal hit would otherwise replay.
        if !refreshing_helper {
            self.charge(1)?;
        }
        let helper_requests_before = local_types
            .literal_union_registry()
            .map(|registry| registry.request_count());
        let mut member_diagnostics = Vec::new();
        let function = if member == function.name {
            std::borrow::Cow::Borrowed(function)
        } else {
            let mut function = function.clone();
            function.name = member.clone();
            std::borrow::Cow::Owned(function)
        };
        let annotation_path = scope.map_or(&member, |scope| &scope.source_member);
        let annotation_kind = function.annotation_kind();
        let observations = annotations.and_then(|facts| {
            facts.get_selected_callable(&annotation_path.to_py(), annotation_kind)
        });
        let result = function.generate(
            cfg,
            name_allocator,
            local_types,
            &mut member_diagnostics,
            import_mode,
            super::function::FunctionGenerationPolicy {
                call_builders,
                explicit_none,
                observations,
                signature_ordinal: None,
                rust_name_override: None,
                async_return_handle: async_return_handle
                    && !matches!(
                        &function.typ,
                        FunctionType::Method {
                            typ: MethodType::Constructor,
                            ..
                        }
                    ),
            },
        );
        diagnostics.extend(member_diagnostics.iter().cloned());
        let implementation = result?;
        let helper_requests_after = local_types
            .literal_union_registry()
            .map(|registry| registry.request_count());
        let has_literal_union_helper =
            refreshing_helper || helper_requests_before != helper_requests_after;
        self.functions.borrow_mut().insert(
            key,
            CachedFunction {
                implementation: implementation.clone(),
                diagnostics: member_diagnostics,
                has_literal_union_helper,
            },
        );
        Ok(implementation)
    }

    /// Generate or replay one selected property.  Properties do not currently
    /// produce name diagnostics, but they still replay the complete allocator plan
    /// before using a cached implementation.
    pub(crate) fn property(
        &self,
        property: &Property,
        owner: &Path,
        cfg: &Config,
        name_allocator: &mut super::naming::NameAllocator,
        local_types: &LocalTypes,
        policy: SelectedPropertyPolicy<'_>,
    ) -> Result<FunctionImplementation> {
        let SelectedPropertyPolicy {
            import_mode,
            explicit_none,
            annotations,
            async_adapters,
        } = policy;
        self.charge(1)?;
        let member = owner.concat(&Path::from(property.name.name().clone()));
        if !self.retains(&member) {
            property.plan_module_names(name_allocator);
            return Ok(match property.owner() {
                PropertyOwner::Module => FunctionImplementation::empty_function(),
                PropertyOwner::Class => FunctionImplementation::empty_method(),
            });
        }

        let scope = self.scopes.get(&member);
        let getter_owner = annotations.and_then(|facts| {
            facts
                .property_annotation_owner(&member.to_py(), PropertyAccessor::Getter)
                .and_then(|owner| facts.verified_nested_annotation_owner(owner))
        });
        let setter_owner = annotations.and_then(|facts| {
            facts
                .property_annotation_owner(&member.to_py(), PropertyAccessor::Setter)
                .and_then(|owner| facts.verified_nested_annotation_owner(owner))
        });
        let has_accessor_scope = annotations.is_some_and(|facts| {
            facts
                .property_annotation_scope(&member.to_py(), PropertyAccessor::Getter)
                .is_some()
                || facts
                    .property_annotation_scope(&member.to_py(), PropertyAccessor::Setter)
                    .is_some()
        });
        let scoped_types = scope
            .filter(|scope| {
                !has_accessor_scope
                    && local_types.annotation_scope().as_deref() != Some(&scope.annotation_scope)
            })
            .map(|scope| local_types.scoped_to(scope.annotation_scope.clone()));
        let local_types = scoped_types.as_ref().unwrap_or(local_types);
        let mut key = CacheKey::new(
            &member,
            local_types,
            import_mode,
            false,
            scope.map_or(&member, |scope| &scope.source_member),
            None,
            false,
        );
        key.declaration_owner = getter_owner;
        key.setter_annotation_scope = annotations
            .and_then(|facts| {
                facts.property_annotation_scope(&member.to_py(), PropertyAccessor::Setter)
            })
            .map(RetainedAnnotationScope::module_or_builtins);
        key.setter_declaration_owner = setter_owner;

        let cached = self.properties.borrow().get(&key).cloned();
        let refreshing_helper = cached
            .as_ref()
            .is_some_and(|cached| cached.has_literal_union_helper);
        if let Some(cached) = cached {
            if !refreshing_helper {
                property.plan_module_names(name_allocator);
                return Ok(cached.implementation);
            }
        }

        // A refresh is still a cache hit for selection metering.
        if !refreshing_helper {
            self.charge(1)?;
        }
        let helper_requests_before = local_types
            .literal_union_registry()
            .map(|registry| registry.request_count());
        let property = if member == property.name {
            std::borrow::Cow::Borrowed(property)
        } else {
            let mut property = property.clone();
            property.name = member.clone();
            std::borrow::Cow::Owned(property)
        };
        let annotation_path = scope.map_or(&member, |scope| &scope.source_member);
        let property_annotations = super::property::PropertyAnnotationPolicy::from_facts(
            annotations,
            &annotation_path.to_py(),
            explicit_none,
        )
        .with_accessor_scopes(annotations, &member.to_py())
        .with_async_getter_handle(
            async_adapters
                && annotations.is_some_and(|facts| {
                    facts
                        .get_async_callable(&member.to_py(), AsyncRole::Getter)
                        .is_some()
                }),
        );
        let implementation = property.generate(
            cfg,
            name_allocator,
            local_types,
            import_mode,
            property_annotations,
        )?;
        let helper_requests_after = local_types
            .literal_union_registry()
            .map(|registry| registry.request_count());
        let has_literal_union_helper =
            refreshing_helper || helper_requests_before != helper_requests_after;
        self.properties.borrow_mut().insert(
            key,
            CachedProperty {
                implementation: implementation.clone(),
                has_literal_union_helper,
            },
        );
        Ok(implementation)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::syntax::naming::NameAllocator;
    use crate::syntax::{ImportMode, MethodType};
    use crate::typing::Type;

    fn local_types() -> LocalTypes {
        LocalTypes::default().in_module(Path::from_py("selected_test"))
    }

    fn function(path: &str, typ: FunctionType) -> Function {
        Function {
            name: Path::from_py(path),
            typ,
            parameters: Vec::new(),
            return_annotation: Type::PyInt,
            docstring: None,
        }
    }

    #[test]
    fn recovered_method_retention_uses_bound_class_without_rewriting_dispatch() {
        let original = Path::from_py("selected_test.original.C");
        let bound = Path::from_py("selected_test.C");
        let member = Path::from_py("selected_test.C.value");
        let function = function(
            "selected_test.original.C.value",
            FunctionType::Method {
                class_path: original.clone(),
                typ: MethodType::InstanceMethod,
            },
        );
        let selected = SelectedMembers::new(BTreeSet::from([member.clone()]));
        let implementation = selected
            .function(SelectedFunctionContext {
                function: &function,
                bound_owner: Some(&bound),
                cfg: &Config::default(),
                name_allocator: &mut NameAllocator::default(),
                local_types: &local_types(),
                diagnostics: &mut Vec::new(),
                import_mode: &ImportModeView::from(&ImportMode::Static(
                    rustc_hash::FxHashSet::default(),
                )),
                policy: SelectedFunctionPolicy {
                    call_builders: false,
                    explicit_none: false,
                    annotations: None,
                    async_return_handle: false,
                },
            })
            .unwrap();
        let FunctionImplementation::Method(method) = implementation else {
            panic!("instance method");
        };
        assert_eq!(method.signatures.len(), 1);
        assert_eq!(method.signatures[0].member, member);
        assert_eq!(
            function.typ,
            FunctionType::Method {
                class_path: original,
                typ: MethodType::InstanceMethod
            }
        );
    }

    #[test]
    fn omitted_function_does_not_run_lowering_or_unknown_diagnostics() {
        let path = Path::from_py("selected_test.unknown");
        let function = function(
            "selected_test.unknown",
            FunctionType::Method {
                class_path: Path::from_py("selected_test.Owner"),
                typ: MethodType::Unknown,
            },
        );
        let selected = SelectedMembers::new(BTreeSet::new());
        let mut diagnostics = Vec::new();
        let implementation = selected
            .function(SelectedFunctionContext {
                function: &function,
                bound_owner: None,
                cfg: &Config::default(),
                name_allocator: &mut NameAllocator::default(),
                local_types: &local_types(),
                diagnostics: &mut diagnostics,
                import_mode: &ImportModeView::from(&ImportMode::Static(
                    rustc_hash::FxHashSet::default(),
                )),
                policy: SelectedFunctionPolicy {
                    call_builders: true,
                    explicit_none: false,
                    annotations: None,
                    async_return_handle: false,
                },
            })
            .unwrap();
        assert_eq!((diagnostics).len(), 0);
        assert!(matches!(implementation, FunctionImplementation::Method(_)));
        assert!(!selected.retains(&path));
    }

    #[test]
    fn retained_function_cache_replays_warning_and_tokens_once() {
        let function = function("selected_test.Self", FunctionType::Function);
        let path = function.name.clone();
        let selected = SelectedMembers::new(BTreeSet::from([path]));
        let cfg = Config::default();
        let mode = ImportMode::Static(rustc_hash::FxHashSet::default());
        let mode_view = ImportModeView::from(&mode);

        let mut first_diagnostics = Vec::new();
        let first = selected
            .function(SelectedFunctionContext {
                function: &function,
                bound_owner: None,
                cfg: &cfg,
                name_allocator: &mut NameAllocator::default(),
                local_types: &local_types(),
                diagnostics: &mut first_diagnostics,
                import_mode: &mode_view,
                policy: SelectedFunctionPolicy {
                    call_builders: true,
                    explicit_none: false,
                    annotations: None,
                    async_return_handle: false,
                },
            })
            .unwrap();
        let mut second_diagnostics = Vec::new();
        let second = selected
            .function(SelectedFunctionContext {
                function: &function,
                bound_owner: None,
                cfg: &cfg,
                name_allocator: &mut NameAllocator::default(),
                local_types: &local_types(),
                diagnostics: &mut second_diagnostics,
                import_mode: &mode_view,
                policy: SelectedFunctionPolicy {
                    call_builders: true,
                    explicit_none: false,
                    annotations: None,
                    async_return_handle: false,
                },
            })
            .unwrap();

        match (first, second) {
            (
                FunctionImplementation::Function(first_tokens, first_signatures),
                FunctionImplementation::Function(second_tokens, second_signatures),
            ) => {
                assert_eq!(first_tokens.to_string(), second_tokens.to_string());
                assert_eq!(first_signatures.len(), second_signatures.len());
            }
            _ => panic!("module function cache changed implementation kind"),
        }
        assert_eq!(first_diagnostics.len(), 1);
        assert_eq!(first_diagnostics, second_diagnostics);
    }

    #[test]
    fn omitted_function_preserves_full_namespace_warning() {
        let function = function("selected_test.Self", FunctionType::Function);
        let selected = SelectedMembers::new(BTreeSet::new());
        let mut diagnostics = Vec::new();
        let implementation = selected
            .function(SelectedFunctionContext {
                function: &function,
                bound_owner: None,
                cfg: &Config::default(),
                name_allocator: &mut NameAllocator::default(),
                local_types: &local_types(),
                diagnostics: &mut diagnostics,
                import_mode: &ImportModeView::from(&ImportMode::Static(
                    rustc_hash::FxHashSet::default(),
                )),
                policy: SelectedFunctionPolicy {
                    call_builders: false,
                    explicit_none: false,
                    annotations: None,
                    async_return_handle: false,
                },
            })
            .unwrap();
        let FunctionImplementation::Function(tokens, signatures) = implementation else {
            panic!("module function must remain a function");
        };
        assert!(tokens.is_empty());
        assert!(signatures.is_empty());
        assert_eq!(diagnostics.len(), 1);
        assert_eq!(diagnostics[0].path.as_deref(), Some("selected_test.Self"));
    }
}
