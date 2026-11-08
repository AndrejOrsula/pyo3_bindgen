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
    let mut direct_bases = BTreeMap::new();
    let mut own_methods = BTreeMap::<String, BTreeMap<String, &FunctionIr>>::new();
    let mut class_modules = BTreeMap::<String, BTreeSet<String>>::new();
    let mut expansion = ExpansionBudget {
        remaining: max_bytes,
        work_remaining: max_bytes,
    };
    let mut graph_copy_bytes = 0usize;
    for module in &schema.modules {
        expansion.charge_work(1)?;
        expansion.charge_bytes(module.name.len().saturating_add(24))?;
        let local_type_names = class_modules.entry(module.name.clone()).or_default();
        for item in &module.enums {
            let name = item.name.rsplit('.').next().unwrap_or(&item.name);
            expansion.charge_work(1)?;
            expansion.charge_bytes(name.len().saturating_add(24))?;
            local_type_names.insert(name.to_owned());
        }
        for name in &module.type_vars {
            expansion.charge_work(1)?;
            expansion.charge_bytes(name.len().saturating_add(24))?;
            local_type_names.insert(name.clone());
        }
        for class in &module.classes {
            graph_copy_bytes = class
                .base_classes
                .iter()
                .try_fold(graph_copy_bytes, |total, base| {
                    total.checked_add(base.len().saturating_add(24))
                })
                .ok_or_else(|| {
                    StubFailure::Limit(
                        "inherited class hierarchy exceeded its configured bound".to_owned(),
                    )
                })?;
            if graph_copy_bytes > max_bytes {
                return Err(StubFailure::Limit(
                    "inherited class hierarchy exceeded its configured bound".to_owned(),
                ));
            }
            expansion.charge_work(1)?;
            expansion.charge_bytes(class.name.len().saturating_add(24))?;
            for base in &class.base_classes {
                expansion.charge_work(1)?;
                expansion.charge_bytes(base.len().saturating_add(24))?;
            }
            direct_bases.insert(class.name.clone(), class.base_classes.clone());
            let short_name = class.name.rsplit('.').next().unwrap_or(&class.name);
            expansion.charge_bytes(short_name.len().saturating_add(24))?;
            local_type_names.insert(short_name.to_owned());
            let mut members = BTreeMap::new();
            for method in &class.methods {
                expansion.charge_work(1)?;
                let Some(name) = method
                    .name
                    .strip_prefix(&class.name)
                    .and_then(|name| name.strip_prefix('.'))
                    .filter(|name| !name.contains('.'))
                else {
                    continue;
                };
                expansion.charge_bytes(name.len().saturating_add(24))?;
                members.insert(name.to_owned(), method);
            }
            expansion.charge_bytes(class.name.len().saturating_add(24))?;
            own_methods.insert(class.name.clone(), members);
        }
    }
    let mros = match crate::hierarchy::c3_linearizations(
        &direct_bases,
        Some(crate::hierarchy::C3Limits {
            max_work: max_bytes,
            max_retained_bytes: max_bytes,
        }),
    ) {
        Ok(mros) => mros,
        Err(
            error @ (crate::hierarchy::C3Error::WorkLimitExceeded { .. }
            | crate::hierarchy::C3Error::RetainedBytesLimitExceeded { .. }),
        ) => {
            return Err(StubFailure::Limit(format!(
                "inherited class hierarchy exceeded its configured bound: {error:?}"
            )));
        }
        Err(error) => {
            diagnostics.push(StubDiagnostic::new(
                "inheritance_resolution",
                format!("inherited callable expansion was omitted because the class graph is not resolvable: {error:?}"),
                None,
                None,
                None,
            ));
            drop(own_methods);
            for module in &mut schema.modules {
                for class in &mut module.classes {
                    class.base_classes.clear();
                }
            }
            return Ok(());
        }
    };
    for _ in overloads.iter() {
        expansion.charge_work(1)?;
        expansion.charge_bytes(24)?;
    }
    let own_overloads = overloads
        .iter()
        .map(|group| (group.path.as_str(), group))
        .collect::<BTreeMap<_, _>>();
    let mut additions = BTreeMap::<String, Vec<FunctionIr>>::new();
    let mut overload_additions = Vec::new();
    for (child, mro) in &mros {
        expansion.charge_work(1)?;
        let child_facts = facts.get(child);
        if child_facts.is_some_and(|facts| facts.opaque) {
            continue;
        }
        let mut decided = BTreeSet::new();
        if let Some(child_facts) = child_facts {
            for member in &child_facts.declared {
                expansion.charge_work(1)?;
                expansion.charge_bytes(member.len().saturating_add(24))?;
                decided.insert(member.clone());
            }
        }
        let inherited_ancestors = mro.iter().skip(1);
        for ancestor in inherited_ancestors {
            expansion.charge_work(1)?;
            let ancestor_facts = facts.get(ancestor);
            if ancestor_facts.is_some_and(|facts| facts.opaque) {
                break;
            }
            let ancestor_module = ancestor.rsplit_once('.').map_or("", |(module, _)| module);
            let empty_types = BTreeSet::new();
            let local_types = class_modules.get(ancestor_module).unwrap_or(&empty_types);
            let empty_roots = BTreeSet::new();
            let canonical_roots =
                ancestor_facts.map_or(&empty_roots, |facts| &facts.canonical_roots);
            let empty_imports = BTreeSet::new();
            let canonical_imports =
                ancestor_facts.map_or(&empty_imports, |facts| &facts.canonical_imports);
            let annotation_scope = InheritedAnnotationScope {
                declaring_module: ancestor_module,
                local_types,
                canonical_roots,
                canonical_imports,
                profile,
            };
            let ancestor_methods = own_methods.get(ancestor).into_iter().flatten();
            for (member, function) in ancestor_methods {
                expansion.charge_work(1)?;
                if decided.contains(member) {
                    continue;
                }
                expansion.charge_bytes(member.len().saturating_add(24))?;
                decided.insert(member.clone());
                if !is_inheritable_method(&function.kind) {
                    continue;
                }
                expansion
                    .charge_bytes(child.len().saturating_add(member.len()).saturating_add(1))?;
                let child_path = format!("{child}.{member}");
                match qualify_inherited_function(
                    function,
                    &child_path,
                    &annotation_scope,
                    &mut expansion,
                )? {
                    Some(copied) => {
                        expansion.charge_bytes(24)?;
                        if let Some(existing) = additions.get_mut(child) {
                            existing.push(copied);
                        } else {
                            expansion.charge_bytes(child.len().saturating_add(24))?;
                            additions.insert(child.clone(), vec![copied]);
                        }
                    }
                    None => diagnostics.push(StubDiagnostic::new(
                        "inherited_annotation_unsupported",
                        format!("inherited callable '{child_path}' has annotation metadata whose scope cannot be preserved"),
                        None,
                        None,
                        None,
                    )),
                }
            }
            for (path, group) in &own_overloads {
                expansion.charge_work(1)?;
                let Some(member) = path
                    .strip_prefix(ancestor)
                    .and_then(|suffix| suffix.strip_prefix('.'))
                else {
                    continue;
                };
                if member.contains('.')
                    || decided.contains(member)
                    || !is_inheritable_method(&group.kind)
                {
                    continue;
                }
                expansion.charge_bytes(member.len().saturating_add(24))?;
                decided.insert(member.to_owned());
                expansion
                    .charge_bytes(child.len().saturating_add(member.len()).saturating_add(1))?;
                let child_path = format!("{child}.{member}");
                if let Some(copied) = qualify_inherited_overload(
                    group,
                    &child_path,
                    &annotation_scope,
                    &mut expansion,
                )? {
                    expansion.charge_bytes(24)?;
                    overload_additions.push(copied);
                } else {
                    diagnostics.push(StubDiagnostic::new(
                        "inherited_annotation_unsupported",
                        format!("inherited callable '{child_path}' has annotation metadata whose scope cannot be preserved"),
                        None,
                        None,
                        None,
                    ));
                }
            }
            if let Some(ancestor_facts) = ancestor_facts {
                for member in &ancestor_facts.declared {
                    expansion.charge_work(1)?;
                    if !decided.contains(member) {
                        expansion.charge_bytes(member.len().saturating_add(24))?;
                        decided.insert(member.clone());
                    }
                }
            }
        }
    }
    for module in &mut schema.modules {
        for class in &mut module.classes {
            if let Some(mut copied) = additions.remove(&class.name) {
                class.methods.append(&mut copied);
                class
                    .methods
                    .sort_by(|left, right| left.name.cmp(&right.name));
            }
        }
    }
    overloads.extend(overload_additions);
    Ok(())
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

impl ExpansionBudget {
    fn charge_work(&mut self, amount: usize) -> Result<(), StubFailure> {
        self.work_remaining = self.work_remaining.checked_sub(amount).ok_or_else(|| {
            StubFailure::Limit(
                "inherited callable expansion work exceeded its configured byte budget".to_owned(),
            )
        })?;
        Ok(())
    }

    fn charge_bytes(&mut self, amount: usize) -> Result<(), StubFailure> {
        self.remaining = self.remaining.checked_sub(amount).ok_or_else(|| {
            StubFailure::Limit(
                "inherited callable expansion exceeded its configured byte budget".to_owned(),
            )
        })?;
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
    budget.charge_bytes(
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
    budget.charge_bytes(copied_bytes)?;
    let mut copied = group.clone();
    path.clone_into(&mut copied.path);
    for signature in &mut copied.signatures {
        if !signature.return_type.is_ascii()
            || has_unsupported_annotation_metadata(&signature.return_type)
        {
            return Ok(None);
        }
        signature.return_type =
            qualify_inherited_annotation(&signature.return_type, scope, budget)?;
        for parameter in &mut signature.parameters {
            if !parameter.annotation.is_ascii()
                || has_unsupported_annotation_metadata(&parameter.annotation)
            {
                return Ok(None);
            }
            parameter.annotation =
                qualify_inherited_annotation(&parameter.annotation, scope, budget)?;
        }
    }
    Ok(Some(copied))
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
        budget.charge_work(1)?;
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
    budget.charge_bytes(output.len())?;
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
        budget.charge_work(1)?;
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
        budget.charge_work(imported.len().saturating_add(1))?;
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
        budget.charge_work(1)?;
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
        budget.charge_work(1)?;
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
    if matches!(
        name,
        "ArithmeticError"
            | "AssertionError"
            | "AttributeError"
            | "BaseException"
            | "BufferError"
            | "BytesWarning"
            | "DeprecationWarning"
            | "EnvironmentError"
            | "EOFError"
            | "Exception"
            | "FloatingPointError"
            | "FutureWarning"
            | "GeneratorExit"
            | "ImportError"
            | "ImportWarning"
            | "IOError"
            | "IndentationError"
            | "IndexError"
            | "KeyError"
            | "KeyboardInterrupt"
            | "LookupError"
            | "MemoryError"
            | "NameError"
            | "NotImplementedError"
            | "OSError"
            | "OverflowError"
            | "PendingDeprecationWarning"
            | "ReferenceError"
            | "RuntimeError"
            | "RuntimeWarning"
            | "StopIteration"
            | "SyntaxError"
            | "SyntaxWarning"
            | "SystemError"
            | "SystemExit"
            | "TabError"
            | "TypeError"
            | "UnboundLocalError"
            | "UnicodeDecodeError"
            | "UnicodeEncodeError"
            | "UnicodeError"
            | "UnicodeTranslateError"
            | "UnicodeWarning"
            | "UserWarning"
            | "ValueError"
            | "Warning"
            | "ZeroDivisionError"
            | "bool"
            | "bytearray"
            | "bytes"
            | "classmethod"
            | "complex"
            | "dict"
            | "enumerate"
            | "filter"
            | "float"
            | "frozenset"
            | "int"
            | "list"
            | "map"
            | "memoryview"
            | "object"
            | "property"
            | "range"
            | "reversed"
            | "set"
            | "slice"
            | "staticmethod"
            | "str"
            | "super"
            | "tuple"
            | "type"
            | "zip"
    ) {
        return true;
    }
    (python_profile_at_least(profile, 3, 3)
        && matches!(
            name,
            "BlockingIOError"
                | "BrokenPipeError"
                | "ChildProcessError"
                | "ConnectionAbortedError"
                | "ConnectionError"
                | "ConnectionRefusedError"
                | "ConnectionResetError"
                | "FileExistsError"
                | "FileNotFoundError"
                | "InterruptedError"
                | "IsADirectoryError"
                | "NotADirectoryError"
                | "PermissionError"
                | "ProcessLookupError"
                | "TimeoutError"
        ))
        || (python_profile_at_least(profile, 3, 2) && name == "ResourceWarning")
        || (python_profile_at_least(profile, 3, 5)
            && matches!(name, "RecursionError" | "StopAsyncIteration"))
        || (python_profile_at_least(profile, 3, 6) && name == "ModuleNotFoundError")
        || (python_profile_at_least(profile, 3, 10) && name == "EncodingWarning")
        || (python_profile_at_least(profile, 3, 11)
            && matches!(name, "BaseExceptionGroup" | "ExceptionGroup"))
        || (python_profile_at_least(profile, 3, 13) && name == "PythonFinalizationError")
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
