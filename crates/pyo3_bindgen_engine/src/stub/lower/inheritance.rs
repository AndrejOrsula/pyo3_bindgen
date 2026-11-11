//! Materialization of inherited special methods with qualified annotations.

use super::super::{StubDiagnostic, StubDiagnostics, StubFailure, StubOverload, StubTargetProfile};
use super::ClassFacts;
use super::annotations::is_identifier_continue;
use crate::{FunctionIr, FunctionKindIr, MethodKindIr, SchemaIr};
use std::collections::{BTreeMap, BTreeSet};

pub(super) fn materialize_inherited_special_methods(
    schema: &mut SchemaIr,
    overloads: &mut Vec<StubOverload>,
    facts: &BTreeMap<String, ClassFacts>,
    profile: &StubTargetProfile,
    max_bytes: usize,
    diagnostics: &mut StubDiagnostics,
) -> Result<(), StubFailure> {
    let mut expansion = ExpansionBudget {
        remaining: max_bytes,
        work_remaining: max_bytes,
    };
    let index = InheritanceIndex::collect(schema, &mut expansion, max_bytes)?;
    let Some(mros) = resolve_inheritance(&index.direct_bases, max_bytes, diagnostics)? else {
        drop(index);
        clear_base_edges(schema);
        return Ok(());
    };
    let own_overloads = index_overloads(overloads, &mut expansion)?;
    let additions = InheritedExpansion {
        index: &index,
        own_overloads: &own_overloads,
        facts,
        profile,
        budget: &mut expansion,
        diagnostics,
        additions: InheritedAdditions::default(),
    }
    .collect(&mros)?;
    drop(index);
    additions.apply(schema, overloads);
    Ok(())
}

/// Original declarations only: copied members never become inputs to later children.
#[derive(Default)]
struct InheritanceIndex<'a> {
    direct_bases: BTreeMap<String, Vec<String>>,
    own_methods: BTreeMap<String, BTreeMap<String, &'a FunctionIr>>,
    class_modules: BTreeMap<String, BTreeSet<String>>,
    graph_copy_bytes: usize,
}

impl<'a> InheritanceIndex<'a> {
    fn collect(
        schema: &'a SchemaIr,
        budget: &mut ExpansionBudget,
        max_bytes: usize,
    ) -> Result<Self, StubFailure> {
        let mut index = Self::default();
        for module in &schema.modules {
            index.collect_module(module, budget, max_bytes)?;
        }
        Ok(index)
    }

    fn collect_module(
        &mut self,
        module: &'a crate::ModuleIr,
        budget: &mut ExpansionBudget,
        max_bytes: usize,
    ) -> Result<(), StubFailure> {
        budget.charge(Meter::Work, 1)?;
        budget.charge(Meter::Bytes, module.name.len().saturating_add(24))?;
        let local_types = self.class_modules.entry(module.name.clone()).or_default();
        collect_module_types(module, local_types, budget)?;
        for class in &module.classes {
            self.collect_class(module, class, budget, max_bytes)?;
        }
        Ok(())
    }

    fn collect_class(
        &mut self,
        module: &crate::ModuleIr,
        class: &'a crate::ClassIr,
        budget: &mut ExpansionBudget,
        max_bytes: usize,
    ) -> Result<(), StubFailure> {
        self.check_graph_copy(class, max_bytes)?;
        charge_class_bases(class, budget)?;
        self.direct_bases
            .insert(class.name.clone(), class.base_classes.clone());
        let short_name = class.name.rsplit('.').next().unwrap_or(&class.name);
        let local_types = self
            .class_modules
            .get_mut(&module.name)
            .expect("module types were indexed before its classes");
        collect_local_type(local_types, short_name, budget)?;
        let members = index_methods(class, budget)?;
        budget.charge(Meter::Bytes, class.name.len().saturating_add(24))?;
        self.own_methods.insert(class.name.clone(), members);
        Ok(())
    }

    fn check_graph_copy(
        &mut self,
        class: &crate::ClassIr,
        max_bytes: usize,
    ) -> Result<(), StubFailure> {
        self.graph_copy_bytes = class
            .base_classes
            .iter()
            .try_fold(self.graph_copy_bytes, |total, base| {
                total.checked_add(base.len().saturating_add(24))
            })
            .ok_or_else(|| {
                StubFailure::Limit(
                    "inherited class hierarchy exceeded its configured bound".to_owned(),
                )
            })?;
        if self.graph_copy_bytes > max_bytes {
            return Err(StubFailure::Limit(
                "inherited class hierarchy exceeded its configured bound".to_owned(),
            ));
        }
        Ok(())
    }
}

fn collect_module_types(
    module: &crate::ModuleIr,
    local_types: &mut BTreeSet<String>,
    budget: &mut ExpansionBudget,
) -> Result<(), StubFailure> {
    let enum_names = module
        .enums
        .iter()
        .map(|item| item.name.rsplit('.').next().unwrap_or(&item.name));
    for name in enum_names.chain(module.type_vars.iter().map(String::as_str)) {
        budget.charge(Meter::Work, 1)?;
        collect_local_type(local_types, name, budget)?;
    }
    Ok(())
}

fn collect_local_type(
    local_types: &mut BTreeSet<String>,
    name: &str,
    budget: &mut ExpansionBudget,
) -> Result<(), StubFailure> {
    budget.charge(Meter::Bytes, name.len().saturating_add(24))?;
    local_types.insert(name.to_owned());
    Ok(())
}

fn charge_class_bases(
    class: &crate::ClassIr,
    budget: &mut ExpansionBudget,
) -> Result<(), StubFailure> {
    budget.charge(Meter::Work, 1)?;
    budget.charge(Meter::Bytes, class.name.len().saturating_add(24))?;
    for base in &class.base_classes {
        budget.charge(Meter::Work, 1)?;
        budget.charge(Meter::Bytes, base.len().saturating_add(24))?;
    }
    Ok(())
}

fn index_methods<'a>(
    class: &'a crate::ClassIr,
    budget: &mut ExpansionBudget,
) -> Result<BTreeMap<String, &'a FunctionIr>, StubFailure> {
    let mut members = BTreeMap::new();
    for method in &class.methods {
        budget.charge(Meter::Work, 1)?;
        let Some(name) = method
            .name
            .strip_prefix(&class.name)
            .and_then(|name| name.strip_prefix('.'))
            .filter(|name| !name.contains('.'))
        else {
            continue;
        };
        budget.charge(Meter::Bytes, name.len().saturating_add(24))?;
        members.insert(name.to_owned(), method);
    }
    Ok(members)
}

fn resolve_inheritance(
    direct_bases: &BTreeMap<String, Vec<String>>,
    max_bytes: usize,
    diagnostics: &mut StubDiagnostics,
) -> Result<Option<BTreeMap<String, Vec<String>>>, StubFailure> {
    match crate::hierarchy::c3_linearizations(
        direct_bases,
        Some(crate::hierarchy::C3Limits {
            max_work: max_bytes,
            max_retained_bytes: max_bytes,
        }),
    ) {
        Ok(mros) => Ok(Some(mros)),
        Err(
            error @ (crate::hierarchy::C3Error::WorkLimitExceeded { .. }
            | crate::hierarchy::C3Error::RetainedBytesLimitExceeded { .. }),
        ) => Err(StubFailure::Limit(format!(
            "inherited class hierarchy exceeded its configured bound: {error:?}"
        ))),
        Err(error) => {
            diagnostics.push(StubDiagnostic::new(
                "inheritance_resolution",
                format!("inherited callable expansion was omitted because the class graph is not resolvable: {error:?}"),
                None,
                None,
                None,
            ));
            Ok(None)
        }
    }
}

fn clear_base_edges(schema: &mut SchemaIr) {
    for module in &mut schema.modules {
        for class in &mut module.classes {
            class.base_classes.clear();
        }
    }
}

fn index_overloads<'a>(
    overloads: &'a [StubOverload],
    budget: &mut ExpansionBudget,
) -> Result<BTreeMap<&'a str, &'a StubOverload>, StubFailure> {
    for _ in overloads {
        budget.charge(Meter::Work, 1)?;
        budget.charge(Meter::Bytes, 24)?;
    }
    Ok(overloads
        .iter()
        .map(|group| (group.path.as_str(), group))
        .collect())
}

/// Ordered traversal state; publish only after every expansion succeeds.
struct InheritedExpansion<'a, 'schema> {
    index: &'a InheritanceIndex<'schema>,
    own_overloads: &'a BTreeMap<&'a str, &'a StubOverload>,
    facts: &'a BTreeMap<String, ClassFacts>,
    profile: &'a StubTargetProfile,
    budget: &'a mut ExpansionBudget,
    diagnostics: &'a mut StubDiagnostics,
    additions: InheritedAdditions,
}

impl InheritedExpansion<'_, '_> {
    fn collect(
        mut self,
        mros: &BTreeMap<String, Vec<String>>,
    ) -> Result<InheritedAdditions, StubFailure> {
        for (child, mro) in mros {
            self.collect_child(child, mro)?;
        }
        Ok(self.additions)
    }

    fn collect_child(&mut self, child: &str, mro: &[String]) -> Result<(), StubFailure> {
        self.budget.charge(Meter::Work, 1)?;
        let child_facts = self.facts.get(child);
        if child_facts.is_some_and(|facts| facts.opaque) {
            return Ok(());
        }
        let mut decided = declared_child_members(child_facts, self.budget)?;
        for ancestor in mro.iter().skip(1) {
            self.budget.charge(Meter::Work, 1)?;
            let ancestor_facts = self.facts.get(ancestor);
            if ancestor_facts.is_some_and(|facts| facts.opaque) {
                break;
            }
            self.collect_ancestor(child, ancestor, ancestor_facts, &mut decided)?;
        }
        Ok(())
    }

    fn collect_ancestor(
        &mut self,
        child: &str,
        ancestor: &str,
        ancestor_facts: Option<&ClassFacts>,
        decided: &mut BTreeSet<String>,
    ) -> Result<(), StubFailure> {
        let ancestor_module = ancestor.rsplit_once('.').map_or("", |(module, _)| module);
        let empty_types = BTreeSet::new();
        let local_types = self
            .index
            .class_modules
            .get(ancestor_module)
            .unwrap_or(&empty_types);
        let empty_roots = BTreeSet::new();
        let canonical_roots = ancestor_facts.map_or(&empty_roots, |facts| &facts.canonical_roots);
        let empty_imports = BTreeSet::new();
        let canonical_imports =
            ancestor_facts.map_or(&empty_imports, |facts| &facts.canonical_imports);
        let scope = InheritedAnnotationScope {
            declaring_module: ancestor_module,
            local_types,
            canonical_roots,
            canonical_imports,
            profile: self.profile,
        };
        let ancestor_methods = self.index.own_methods.get(ancestor).into_iter().flatten();
        for (member, function) in ancestor_methods {
            self.collect_method(child, member, function, &scope, decided)?;
        }
        for (path, group) in self.own_overloads {
            self.collect_overload(child, ancestor, path, group, &scope, decided)?;
        }
        declare_ancestor_members(ancestor_facts, decided, self.budget)
    }

    fn collect_method(
        &mut self,
        child: &str,
        member: &str,
        function: &FunctionIr,
        scope: &InheritedAnnotationScope<'_>,
        decided: &mut BTreeSet<String>,
    ) -> Result<(), StubFailure> {
        self.budget.charge(Meter::Work, 1)?;
        if decided.contains(member) {
            return Ok(());
        }
        self.budget
            .charge(Meter::Bytes, member.len().saturating_add(24))?;
        decided.insert(member.to_owned());
        if !is_inheritable_method(&function.kind) {
            return Ok(());
        }
        self.copy_method(child, member, function, scope)
    }

    fn copy_method(
        &mut self,
        child: &str,
        member: &str,
        function: &FunctionIr,
        scope: &InheritedAnnotationScope<'_>,
    ) -> Result<(), StubFailure> {
        let child_path = inherited_path(child, member, self.budget)?;
        match qualify_inherited_function(function, &child_path, scope, self.budget)? {
            Some(copied) => self.additions.push_method(child, copied, self.budget)?,
            None => diagnose_unsupported_annotation(&child_path, self.diagnostics),
        }
        Ok(())
    }

    fn collect_overload(
        &mut self,
        child: &str,
        ancestor: &str,
        path: &str,
        group: &StubOverload,
        scope: &InheritedAnnotationScope<'_>,
        decided: &mut BTreeSet<String>,
    ) -> Result<(), StubFailure> {
        self.budget.charge(Meter::Work, 1)?;
        let Some(member) = inherited_overload_member(ancestor, path, group, decided) else {
            return Ok(());
        };
        self.budget
            .charge(Meter::Bytes, member.len().saturating_add(24))?;
        decided.insert(member.to_owned());
        self.copy_overload(child, member, group, scope)
    }

    fn copy_overload(
        &mut self,
        child: &str,
        member: &str,
        group: &StubOverload,
        scope: &InheritedAnnotationScope<'_>,
    ) -> Result<(), StubFailure> {
        let child_path = inherited_path(child, member, self.budget)?;
        if let Some(copied) = qualify_inherited_overload(group, &child_path, scope, self.budget)? {
            self.budget.charge(Meter::Bytes, 24)?;
            self.additions.overloads.push(copied);
        } else {
            diagnose_unsupported_annotation(&child_path, self.diagnostics);
        }
        Ok(())
    }
}

fn declared_child_members(
    facts: Option<&ClassFacts>,
    budget: &mut ExpansionBudget,
) -> Result<BTreeSet<String>, StubFailure> {
    let mut decided = BTreeSet::new();
    if let Some(facts) = facts {
        for member in &facts.declared {
            budget.charge(Meter::Work, 1)?;
            budget.charge(Meter::Bytes, member.len().saturating_add(24))?;
            decided.insert(member.clone());
        }
    }
    Ok(decided)
}

fn declare_ancestor_members(
    facts: Option<&ClassFacts>,
    decided: &mut BTreeSet<String>,
    budget: &mut ExpansionBudget,
) -> Result<(), StubFailure> {
    if let Some(facts) = facts {
        for member in &facts.declared {
            budget.charge(Meter::Work, 1)?;
            if !decided.contains(member) {
                budget.charge(Meter::Bytes, member.len().saturating_add(24))?;
                decided.insert(member.clone());
            }
        }
    }
    Ok(())
}

fn inherited_overload_member<'a>(
    ancestor: &str,
    path: &'a str,
    group: &StubOverload,
    decided: &BTreeSet<String>,
) -> Option<&'a str> {
    let member = path
        .strip_prefix(ancestor)
        .and_then(|suffix| suffix.strip_prefix('.'))?;
    if member.contains('.') || decided.contains(member) || !is_inheritable_method(&group.kind) {
        return None;
    }
    Some(member)
}

fn inherited_path(
    child: &str,
    member: &str,
    budget: &mut ExpansionBudget,
) -> Result<String, StubFailure> {
    budget.charge(
        Meter::Bytes,
        child.len().saturating_add(member.len()).saturating_add(1),
    )?;
    Ok(format!("{child}.{member}"))
}

fn diagnose_unsupported_annotation(path: &str, diagnostics: &mut StubDiagnostics) {
    diagnostics.push(StubDiagnostic::new(
        "inherited_annotation_unsupported",
        format!(
            "inherited callable '{path}' has annotation metadata whose scope cannot be preserved"
        ),
        None,
        None,
        None,
    ));
}

#[derive(Default)]
struct InheritedAdditions {
    methods: BTreeMap<String, Vec<FunctionIr>>,
    overloads: Vec<StubOverload>,
}

impl InheritedAdditions {
    fn push_method(
        &mut self,
        child: &str,
        copied: FunctionIr,
        budget: &mut ExpansionBudget,
    ) -> Result<(), StubFailure> {
        budget.charge(Meter::Bytes, 24)?;
        if let Some(existing) = self.methods.get_mut(child) {
            existing.push(copied);
        } else {
            budget.charge(Meter::Bytes, child.len().saturating_add(24))?;
            self.methods.insert(child.to_owned(), vec![copied]);
        }
        Ok(())
    }

    fn apply(mut self, schema: &mut SchemaIr, overloads: &mut Vec<StubOverload>) {
        for module in &mut schema.modules {
            for class in &mut module.classes {
                if let Some(mut copied) = self.methods.remove(&class.name) {
                    class.methods.append(&mut copied);
                    class
                        .methods
                        .sort_by(|left, right| left.name.cmp(&right.name));
                }
            }
        }
        overloads.extend(self.overloads);
    }
}

fn is_inheritable_method(kind: &FunctionKindIr) -> bool {
    matches!(
        kind,
        FunctionKindIr::Method {
            method_type: MethodKindIr::Constructor | MethodKindIr::Static | MethodKindIr::Class
        }
    )
}

struct ExpansionBudget {
    remaining: usize,
    work_remaining: usize,
}

struct InheritedAnnotationScope<'a> {
    declaring_module: &'a str,
    local_types: &'a BTreeSet<String>,
    canonical_roots: &'a BTreeSet<String>,
    canonical_imports: &'a BTreeSet<String>,
    profile: &'a StubTargetProfile,
}

/// The two independent expansion meters; each has its own exhaustion message.
#[derive(Clone, Copy)]
enum Meter {
    Work,
    Bytes,
}

impl ExpansionBudget {
    fn charge(&mut self, meter: Meter, amount: usize) -> Result<(), StubFailure> {
        let (remaining, exhausted) = match meter {
            Meter::Work => (
                &mut self.work_remaining,
                "inherited callable expansion work exceeded its configured byte budget",
            ),
            Meter::Bytes => (
                &mut self.remaining,
                "inherited callable expansion exceeded its configured byte budget",
            ),
        };
        *remaining = remaining
            .checked_sub(amount)
            .ok_or_else(|| StubFailure::Limit(exhausted.to_owned()))?;
        Ok(())
    }
}

fn qualify_inherited_function(
    function: &FunctionIr,
    path: &str,
    scope: &InheritedAnnotationScope<'_>,
    budget: &mut ExpansionBudget,
) -> Result<Option<FunctionIr>, StubFailure> {
    if !function.return_type.is_ascii()
        || has_unsupported_annotation_metadata(&function.return_type)
    {
        return Ok(None);
    }
    budget.charge(
        Meter::Bytes,
        function
            .name
            .len()
            .saturating_add(24)
            .saturating_add(path.len())
            .saturating_add(function.return_type.len())
            .saturating_add(function.docstring.as_ref().map_or(0, String::len))
            .saturating_add(function.params.len().saturating_mul(24))
            .saturating_add(function.params.iter().fold(0usize, |total, parameter| {
                total
                    .saturating_add(parameter.name.len())
                    .saturating_add(parameter.annotation.len())
            })),
    )?;
    let mut copied = function.clone();
    path.clone_into(&mut copied.name);
    for parameter in &mut copied.params {
        if !parameter.annotation.is_ascii()
            || has_unsupported_annotation_metadata(&parameter.annotation)
        {
            return Ok(None);
        }
        parameter.annotation = qualify_inherited_annotation(&parameter.annotation, scope, budget)?;
    }
    copied.return_type = qualify_inherited_annotation(&copied.return_type, scope, budget)?;
    Ok(Some(copied))
}

fn qualify_inherited_overload(
    group: &StubOverload,
    path: &str,
    scope: &InheritedAnnotationScope<'_>,
    budget: &mut ExpansionBudget,
) -> Result<Option<StubOverload>, StubFailure> {
    let copied_bytes = group
        .path
        .len()
        .saturating_add(24)
        .saturating_add(path.len())
        .saturating_add(group.signatures.len().saturating_mul(24))
        .saturating_add(group.signatures.iter().fold(0usize, |total, signature| {
            total
                .saturating_add(signature.return_type.len())
                .saturating_add(signature.parameters.len().saturating_mul(24))
                .saturating_add(signature.parameters.iter().fold(
                    0usize,
                    |parameter_total, parameter| {
                        parameter_total
                            .saturating_add(parameter.name.len())
                            .saturating_add(parameter.annotation.len())
                    },
                ))
        }));
    budget.charge(Meter::Bytes, copied_bytes)?;
    let mut copied = group.clone();
    path.clone_into(&mut copied.path);
    for signature in &mut copied.signatures {
        if !qualify_inherited_signature(signature, scope, budget)? {
            return Ok(None);
        }
    }
    Ok(Some(copied))
}

fn qualify_inherited_signature(
    signature: &mut super::super::StubOverloadSignature,
    scope: &InheritedAnnotationScope<'_>,
    budget: &mut ExpansionBudget,
) -> Result<bool, StubFailure> {
    if !qualify_overload_annotation(&mut signature.return_type, scope, budget)? {
        return Ok(false);
    }
    for parameter in &mut signature.parameters {
        if !qualify_overload_annotation(&mut parameter.annotation, scope, budget)? {
            return Ok(false);
        }
    }
    Ok(true)
}

fn qualify_overload_annotation(
    annotation: &mut String,
    scope: &InheritedAnnotationScope<'_>,
    budget: &mut ExpansionBudget,
) -> Result<bool, StubFailure> {
    if !annotation.is_ascii() || has_unsupported_annotation_metadata(annotation) {
        return Ok(false);
    }
    *annotation = qualify_inherited_annotation(annotation, scope, budget)?;
    Ok(true)
}

fn has_unsupported_annotation_metadata(annotation: &str) -> bool {
    ["Literal", "Annotated"].iter().any(|name| {
        annotation.match_indices(name).any(|(start, _)| {
            let before = annotation[..start].chars().next_back();
            let end = start + name.len();
            let after = annotation[end..].chars().next();
            !before.is_some_and(is_identifier_continue)
                && !after.is_some_and(is_identifier_continue)
                && annotation[end..].trim_start().starts_with('[')
        })
    })
}

fn qualify_inherited_annotation(
    annotation: &str,
    scope: &InheritedAnnotationScope<'_>,
    budget: &mut ExpansionBudget,
) -> Result<String, StubFailure> {
    let mut output = String::new();
    let mut previous_non_whitespace = None;
    let mut index = 0;
    while index < annotation.len() {
        budget.charge(Meter::Work, 1)?;
        let (next, last_non_whitespace) = append_annotation_unit(
            &mut output,
            annotation,
            index,
            previous_non_whitespace,
            scope,
            budget,
        )?;
        previous_non_whitespace = last_non_whitespace.or(previous_non_whitespace);
        index = next;
    }
    budget.charge(Meter::Bytes, output.len())?;
    Ok(output)
}

/// Appends the quoted segment, identifier or single character starting at `index`.
///
/// Returns the index after it and its last non-whitespace character, if it has one that
/// later identifiers should see.
fn append_annotation_unit(
    output: &mut String,
    annotation: &str,
    index: usize,
    previous_non_whitespace: Option<char>,
    scope: &InheritedAnnotationScope<'_>,
    budget: &mut ExpansionBudget,
) -> Result<(usize, Option<char>), StubFailure> {
    let character = annotation[index..]
        .chars()
        .next()
        .expect("index stays on a character boundary");
    if character == '\'' || character == '"' {
        let close = append_quoted_annotation(output, annotation, index, character, scope, budget)?;
        return Ok(close.map_or((annotation.len(), None), |close| {
            (close + character.len_utf8(), Some(character))
        }));
    }
    if character == '_' || character.is_ascii_alphabetic() {
        return append_annotation_identifier(
            output,
            annotation,
            index,
            previous_non_whitespace == Some('.'),
            scope,
            budget,
        );
    }
    append_annotation_char(output, character, budget)?;
    Ok((
        index + character.len_utf8(),
        (!character.is_whitespace()).then_some(character),
    ))
}

/// Appends the canonical import or identifier starting at `index` and returns the index
/// after it and its last character.
fn append_annotation_identifier(
    output: &mut String,
    annotation: &str,
    index: usize,
    after_dot: bool,
    scope: &InheritedAnnotationScope<'_>,
    budget: &mut ExpansionBudget,
) -> Result<(usize, Option<char>), StubFailure> {
    if let Some(imported) = longest_canonical_import(&annotation[index..], scope, budget)? {
        append_annotation_text(output, imported, budget)?;
        return Ok((index + imported.len(), imported.chars().next_back()));
    }
    let end = identifier_end(annotation, index + 1, budget)?;
    let token = &annotation[index..end];
    let before_dot = next_non_whitespace(annotation, end, budget)? == Some('.');
    append_inherited_identifier(output, token, after_dot, before_dot, scope, budget)?;
    Ok((end, token.chars().next_back()))
}

/// Appends the quoted segment opening at `open` and returns its closing index, if any.
///
/// An interior without backslashes cannot contain its own quote character, so each
/// recursion level loses one of the two quote characters: depth stays at most two.
fn append_quoted_annotation(
    output: &mut String,
    annotation: &str,
    open: usize,
    quote: char,
    scope: &InheritedAnnotationScope<'_>,
    budget: &mut ExpansionBudget,
) -> Result<Option<usize>, StubFailure> {
    let interior_start = open + quote.len_utf8();
    let close = find_closing_quote(annotation, interior_start, quote, budget)?;
    let interior = &annotation[interior_start..close.unwrap_or(annotation.len())];
    append_annotation_char(output, quote, budget)?;
    if interior.contains('\\') {
        append_annotation_text(output, interior, budget)?;
    } else {
        let qualified = qualify_inherited_annotation(interior, scope, budget)?;
        append_annotation_text(output, &qualified, budget)?;
    }
    if close.is_some() {
        append_annotation_char(output, quote, budget)?;
    }
    Ok(close)
}

fn find_closing_quote(
    annotation: &str,
    mut cursor: usize,
    quote: char,
    budget: &mut ExpansionBudget,
) -> Result<Option<usize>, StubFailure> {
    let mut escaped = false;
    while cursor < annotation.len() {
        budget.charge(Meter::Work, 1)?;
        let inner = annotation[cursor..]
            .chars()
            .next()
            .expect("cursor stays on a character boundary");
        if inner == quote && !escaped {
            return Ok(Some(cursor));
        }
        escaped = inner == '\\' && !escaped;
        if inner != '\\' {
            escaped = false;
        }
        cursor += inner.len_utf8();
    }
    Ok(None)
}

/// Returns the longest canonical import that `rest` starts with as a whole identifier.
fn longest_canonical_import<'a>(
    rest: &str,
    scope: &InheritedAnnotationScope<'a>,
    budget: &mut ExpansionBudget,
) -> Result<Option<&'a String>, StubFailure> {
    let mut imported_match = None;
    for imported in scope.canonical_imports {
        budget.charge(Meter::Work, imported.len().saturating_add(1))?;
        if imported.len() <= imported_match.map_or(0, |current: &String| current.len())
            || !rest.starts_with(imported)
        {
            continue;
        }
        let next = rest[imported.len()..].chars().next();
        if next.is_none_or(|next| !is_identifier_continue(next)) {
            imported_match = Some(imported);
        }
    }
    Ok(imported_match)
}

fn identifier_end(
    annotation: &str,
    mut end: usize,
    budget: &mut ExpansionBudget,
) -> Result<usize, StubFailure> {
    while end < annotation.len() {
        let next = annotation[end..]
            .chars()
            .next()
            .expect("end stays on a character boundary");
        if next != '_' && !next.is_ascii_alphanumeric() {
            break;
        }
        budget.charge(Meter::Work, 1)?;
        end += next.len_utf8();
    }
    Ok(end)
}

fn next_non_whitespace(
    annotation: &str,
    mut index: usize,
    budget: &mut ExpansionBudget,
) -> Result<Option<char>, StubFailure> {
    while index < annotation.len() {
        let next = annotation[index..]
            .chars()
            .next()
            .expect("index stays on a character boundary");
        if !next.is_whitespace() {
            return Ok(Some(next));
        }
        budget.charge(Meter::Work, 1)?;
        index += next.len_utf8();
    }
    Ok(None)
}

/// Appends one identifier: an attribute segment verbatim, a dotted root resolved against
/// the declaring scope, and any other name as an inherited type name.
fn append_inherited_identifier(
    output: &mut String,
    token: &str,
    after_dot: bool,
    before_dot: bool,
    scope: &InheritedAnnotationScope<'_>,
    budget: &ExpansionBudget,
) -> Result<(), StubFailure> {
    if after_dot {
        return append_annotation_text(output, token, budget);
    }
    if !before_dot {
        return append_inherited_type_name(output, token, scope, budget);
    }
    if !scope.local_types.contains(token)
        && (scope.canonical_roots.contains(token)
            || matches!(token, "builtins" | "typing" | "typing_extensions"))
    {
        append_annotation_text(output, token, budget)
    } else {
        append_qualified_name(output, scope.declaring_module, token, budget)
    }
}

fn append_annotation_text(
    output: &mut String,
    text: &str,
    budget: &ExpansionBudget,
) -> Result<(), StubFailure> {
    let new_len = output.len().checked_add(text.len()).ok_or_else(|| {
        StubFailure::Limit(
            "inherited annotation qualification exceeded its configured byte budget".to_owned(),
        )
    })?;
    if new_len > budget.remaining {
        return Err(StubFailure::Limit(
            "inherited annotation qualification exceeded its configured byte budget".to_owned(),
        ));
    }
    output.try_reserve_exact(text.len()).map_err(|_| {
        StubFailure::Limit(
            "inherited annotation qualification exceeded its configured byte budget".to_owned(),
        )
    })?;
    output.push_str(text);
    Ok(())
}

fn append_annotation_char(
    output: &mut String,
    character: char,
    budget: &ExpansionBudget,
) -> Result<(), StubFailure> {
    let mut encoded = [0u8; 4];
    append_annotation_text(output, character.encode_utf8(&mut encoded), budget)
}

fn append_qualified_name(
    output: &mut String,
    declaring_module: &str,
    name: &str,
    budget: &ExpansionBudget,
) -> Result<(), StubFailure> {
    append_annotation_text(output, declaring_module, budget)?;
    append_annotation_text(output, ".", budget)?;
    append_annotation_text(output, name, budget)
}

fn append_inherited_type_name(
    output: &mut String,
    name: &str,
    scope: &InheritedAnnotationScope<'_>,
    budget: &ExpansionBudget,
) -> Result<(), StubFailure> {
    if matches!(name, "None" | "True" | "False" | "self" | "cls" | "...") {
        return append_annotation_text(output, name, budget);
    }
    if scope.local_types.contains(name) {
        return append_qualified_name(output, scope.declaring_module, name, budget);
    }
    if is_builtin_annotation_type(name, scope.profile) {
        append_qualified_name(output, "builtins", name, budget)
    } else if matches!(
        name,
        "AbstractSet"
            | "Any"
            | "AsyncIterable"
            | "AsyncIterator"
            | "Awaitable"
            | "Callable"
            | "ClassVar"
            | "Collection"
            | "Concatenate"
            | "Dict"
            | "FrozenSet"
            | "Final"
            | "Generator"
            | "Generic"
            | "Iterable"
            | "Iterator"
            | "Literal"
            | "List"
            | "Mapping"
            | "Never"
            | "NoReturn"
            | "NotRequired"
            | "Optional"
            | "Protocol"
            | "Required"
            | "Sequence"
            | "Self"
            | "Set"
            | "Type"
            | "Tuple"
            | "TypeGuard"
            | "TypeIs"
            | "TypedDict"
            | "TypeVar"
            | "Union"
    ) {
        append_qualified_name(output, "typing", name, budget)
    } else {
        append_qualified_name(output, scope.declaring_module, name, budget)
    }
}

fn is_builtin_annotation_type(name: &str, profile: &StubTargetProfile) -> bool {
    const ALWAYS: &[&str] = &[
        "ArithmeticError",
        "AssertionError",
        "AttributeError",
        "BaseException",
        "BufferError",
        "BytesWarning",
        "DeprecationWarning",
        "EnvironmentError",
        "EOFError",
        "Exception",
        "FloatingPointError",
        "FutureWarning",
        "GeneratorExit",
        "ImportError",
        "ImportWarning",
        "IOError",
        "IndentationError",
        "IndexError",
        "KeyError",
        "KeyboardInterrupt",
        "LookupError",
        "MemoryError",
        "NameError",
        "NotImplementedError",
        "OSError",
        "OverflowError",
        "PendingDeprecationWarning",
        "ReferenceError",
        "RuntimeError",
        "RuntimeWarning",
        "StopIteration",
        "SyntaxError",
        "SyntaxWarning",
        "SystemError",
        "SystemExit",
        "TabError",
        "TypeError",
        "UnboundLocalError",
        "UnicodeDecodeError",
        "UnicodeEncodeError",
        "UnicodeError",
        "UnicodeTranslateError",
        "UnicodeWarning",
        "UserWarning",
        "ValueError",
        "Warning",
        "ZeroDivisionError",
        "bool",
        "bytearray",
        "bytes",
        "classmethod",
        "complex",
        "dict",
        "enumerate",
        "filter",
        "float",
        "frozenset",
        "int",
        "list",
        "map",
        "memoryview",
        "object",
        "property",
        "range",
        "reversed",
        "set",
        "slice",
        "staticmethod",
        "str",
        "super",
        "tuple",
        "type",
        "zip",
    ];
    const VERSIONED: &[(u8, u8, &[&str])] = &[
        (
            3,
            3,
            &[
                "BlockingIOError",
                "BrokenPipeError",
                "ChildProcessError",
                "ConnectionAbortedError",
                "ConnectionError",
                "ConnectionRefusedError",
                "ConnectionResetError",
                "FileExistsError",
                "FileNotFoundError",
                "InterruptedError",
                "IsADirectoryError",
                "NotADirectoryError",
                "PermissionError",
                "ProcessLookupError",
                "TimeoutError",
            ],
        ),
        (3, 2, &["ResourceWarning"]),
        (3, 5, &["RecursionError", "StopAsyncIteration"]),
        (3, 6, &["ModuleNotFoundError"]),
        (3, 10, &["EncodingWarning"]),
        (3, 11, &["BaseExceptionGroup", "ExceptionGroup"]),
        (3, 13, &["PythonFinalizationError"]),
    ];
    ALWAYS.contains(&name)
        || VERSIONED.iter().any(|(major, minor, names)| {
            python_profile_at_least(profile, *major, *minor) && names.contains(&name)
        })
        || (profile.platform() == "win32" && name == "WindowsError")
}

fn python_profile_at_least(profile: &StubTargetProfile, major: u8, minor: u8) -> bool {
    (profile.python_major(), profile.python_minor()) >= (major, minor)
}

#[cfg(test)]
mod tests {
    use super::{ExpansionBudget, StubFailure, append_annotation_text};

    #[test]
    fn annotation_text_may_fill_the_byte_budget_exactly_but_not_exceed_it() {
        let budget = ExpansionBudget {
            remaining: 3,
            work_remaining: 0,
        };
        let mut output = String::from("a");
        assert!(append_annotation_text(&mut output, "bc", &budget).is_ok());
        assert_eq!(output, "abc");
        assert!(matches!(
            append_annotation_text(&mut output, "d", &budget),
            Err(StubFailure::Limit(message)) if message.contains("annotation qualification")
        ));
        assert_eq!(output, "abc");
    }
}
