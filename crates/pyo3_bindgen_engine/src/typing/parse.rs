use super::Type;
use crate::annotation::{ParseCause, ParseFacts};
use crate::{PyBindgenError, Result};
use std::collections::HashSet;

// `Type::from_str` has a large match frame; keep this below the point where Rust's
// smaller test/worker thread stacks overflow before the guard can report an error.
const MAX_TYPE_PARSE_DEPTH: usize = 64;

std::thread_local! {
    static TYPE_PARSE_DEPTH: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

pub(super) struct TypeParseDepthGuard;

impl TypeParseDepthGuard {
    pub(super) fn enter() -> Result<Self> {
        TYPE_PARSE_DEPTH.with(|depth| {
            let current = depth.get();
            if current >= MAX_TYPE_PARSE_DEPTH {
                return Err(PyBindgenError::CodegenError(format!(
                    "type annotation nesting exceeds the supported depth \
                     ({MAX_TYPE_PARSE_DEPTH})"
                )));
            }
            depth.set(current + 1);
            Ok(Self)
        })
    }
}

impl Drop for TypeParseDepthGuard {
    fn drop(&mut self) {
        TYPE_PARSE_DEPTH.with(|depth| {
            let current = depth.get();
            debug_assert!(current > 0, "type parse depth guard underflow");
            depth.set(current.saturating_sub(1));
        });
    }
}

impl Type {
    #[must_use]
    pub(super) fn union_from(inner_types: Vec<Self>) -> Self {
        /// Distinct members in first-seen order; the set only answers membership.
        #[derive(Default)]
        struct Distinct {
            members: Vec<Type>,
            seen: HashSet<Type>,
        }
        fn push_normalized(inner: Type, distinct: &mut Distinct) {
            match inner {
                Type::Union(members) => {
                    for member in members {
                        push_normalized(member, distinct);
                    }
                }
                Type::Optional(inner) => {
                    push_normalized(*inner, distinct);
                    push_normalized(Type::PyNone, distinct);
                }
                inner => {
                    #[cfg(test)]
                    tests::UNION_PROBES.with(|probes| probes.set(probes.get() + 1));
                    if distinct.seen.insert(inner.clone()) {
                        distinct.members.push(inner);
                    }
                }
            }
        }

        let mut distinct = Distinct::default();
        for inner in inner_types {
            push_normalized(inner, &mut distinct);
        }
        let mut distinct = distinct.members;
        match distinct.len() {
            0 => Self::Unknown,
            1 => distinct.pop().expect("union length was checked"),
            2 if distinct[0] == Self::PyNone => {
                Self::Optional(Box::new(distinct.pop().expect("union length was checked")))
            }
            2 if distinct[1] == Self::PyNone => Self::Optional(Box::new(distinct.swap_remove(0))),
            _ => Self::Union(distinct),
        }
    }
}

impl std::str::FromStr for Type {
    type Err = PyBindgenError;
    fn from_str(value: &str) -> Result<Self> {
        Self::parse_str(value, &mut ParseFacts::default())
    }
}

impl Type {
    pub(crate) fn parse_str(value: &str, facts: &mut ParseFacts) -> Result<Self> {
        let _depth_guard = TypeParseDepthGuard::enter()?;
        let value = value.trim();
        validate_balanced_brackets(value)?;
        if let Some(unquoted) = strip_exact_quoted_payload(value) {
            return Self::parse_str(unquoted, facts);
        }
        if let Some(forward_arg) = strip_textual_forward_ref(value) {
            return Self::parse_str(forward_arg, facts);
        }

        if let Some(annotated_args) = strip_named_generic(
            value,
            &[
                "Annotated",
                "typing.Annotated",
                "typing_extensions.Annotated",
            ],
        ) {
            let annotated_args =
                split_nonempty_top_level(annotated_args, ',', true, "Annotated", value)?;
            if annotated_args.len() < 2 {
                return Err(PyBindgenError::CodegenError(format!(
                    "Invalid Annotated annotation '{value}' \
                     (expected a wrapped type and at least one metadata argument)"
                )));
            }
            return Self::parse_str(&annotated_args[0], facts);
        }

        // Literal arguments are values, not annotation expressions. Keep the
        // result dynamic without parsing strings, numbers, or enums as Python types.
        if value.starts_with("Literal[") && value.ends_with(']') {
            return Ok(Self::PyAny);
        }

        Ok(match value {
            "Any" => {
                facts.record(ParseCause::ExplicitAny);
                Self::PyAny
            }

            // Primitives
            "bool" => Self::PyBool,
            "bytearray" => Self::PyByteArray,
            "bytes" => Self::PyBytes,
            "float" => Self::PyFloat,
            "int" => Self::PyInt,
            "str" => Self::PyString,

            // Enums
            //
            // PEP 604 unions (`X | Y`). The split must be bracket-aware and operate on
            // **top-level** `|` only, so that a `|` nested inside a container's type
            // arguments (e.g. `dict[str, int | float]`) is left for the container arm
            // below to recurse into — splitting it here would mangle the container
            // (`["dict[str, int", "float]"]`) and abort generation. A `X | None` shape
            // lowers to `Optional<X>`; a genuine multi-type union (no `None`) has no
            // faithful Rust type, so it falls back to the untyped `Union` (which lowers
            // to `PyAny`) rather than aborting.
            r#union if has_top_level(r#union, '|') => {
                let parts = split_nonempty_top_level(r#union, '|', false, "union", r#union)?;
                let inner_types = parts
                    .iter()
                    .map(|part| Self::parse_str(part, facts))
                    .collect::<Result<Vec<_>>>()?;
                // Shared with the live-object path (`from_union_args`/`from_parameterized`)
                // so a string annotation and its equivalent runtime object normalize
                // (dedup + single-element/`None`-pair collapse) to the identical `Type`.
                Self::union_from(inner_types)
            }
            "Union" => Self::Union(vec![Self::Unknown]),
            optional if optional.starts_with("Optional[") && optional.ends_with(']') => {
                // Unlike ordinary subscriptions, `typing.Optional[int,]` passes a
                // one-tuple to Optional and Python rejects it. Keep that distinction
                // while still requiring exactly one ordinary argument.
                let inner = single_generic_argument(optional, "Optional", false, "Optional")?;
                let inner_type = Self::parse_str(&inner, facts)?;
                Self::union_from(vec![inner_type, Self::PyNone])
            }
            // Pre-PEP-604 `typing.Union[X, Y, ...]`. This is the only textual spelling
            // for a forward-reference string (e.g. under `from __future__ import
            // annotations`) or an external-IR schema annotation, so it must be handled
            // here rather than relying on the live-object `__args__` path. Split on
            // top-level commas (mirrors the `Callable[`/`dict[`/`tuple[` arms below) and
            // reuse `union_from` so the result matches the live-object path exactly.
            union_generic
                if union_generic.starts_with("Union[") && union_generic.ends_with(']') =>
            {
                let inner_types = union_generic
                    .strip_prefix("Union[")
                    .expect("the match guard checked the prefix")
                    .strip_suffix(']')
                    .expect("the match guard checked the suffix");
                let inner_types = split_nonempty_top_level(inner_types, ',', true, "Union", value)?;
                let inner_types = inner_types
                    .iter()
                    .map(|x| Self::parse_str(x, facts))
                    .collect::<Result<Vec<_>>>()?;
                Self::union_from(inner_types)
            }
            "" | "None" | "NoneType" => Self::PyNone,

            // Collections
            // Generic collection-protocol container annotation. Only an external
            // IR provider emits `Collection[<elem>]` (the live path emits `list[...]`),
            // so this branch never fires on the live introspection path.
            collection if collection.starts_with("Collection[") && collection.ends_with(']') => {
                let inner = single_generic_argument(collection, "Collection", true, "Collection")?;
                let inner_type = Self::parse_str(&inner, facts)?;
                Self::Collection(Box::new(inner_type))
            }
            // Fixed-shape numeric array annotation `Array[<elem>; d1, d2, ...]`.
            // Only an external IR provider emits this (the live path emits
            // `list[...]` for arrays), so this branch never fires on the live
            // introspection path and the live output stays byte-identical.
            fixed_array
                if fixed_array.starts_with("Array[")
                    && fixed_array.ends_with(']')
                    // The `;` separator is what makes this annotation IR-exclusive:
                    // Python subscript syntax cannot contain it, so a live annotation
                    // like `Array[float]` falls through to `Other` instead of aborting
                    // generation here.
                    && fixed_array.contains(';') =>
            {
                let inner = fixed_array
                    .strip_prefix("Array[")
                    .expect("the match guard checked the prefix")
                    .strip_suffix(']')
                    .expect("the match guard checked the suffix");
                let parts = split_nonempty_top_level(inner, ';', false, "fixed-array", value)?;
                let [elem_str, dims_str] = parts.as_slice() else {
                    return Err(PyBindgenError::CodegenError(format!(
                        "Invalid fixed-array annotation '{value}' \
                         (expected exactly one top-level separator: \
                         'Array[<elem>; d1, d2, ...]')"
                    )));
                };
                let dims = dims_str
                    .split(',')
                    .map(str::trim)
                    .map(|dim| {
                        dim.parse::<usize>().map_err(|_| {
                            PyBindgenError::CodegenError(format!(
                                "Invalid fixed-array dimension '{dim}' in annotation '{value}'"
                            ))
                        })
                    })
                    .collect::<Result<Vec<usize>>>()?;
                let inner_type = Self::parse_str(elem_str, facts)?;
                Self::FixedArray(Box::new(inner_type), dims)
            }
            // Capitalized `typing` spellings of the PEP 585 builtin generics. A
            // forward-ref or external-IR string such as `List[int]` must lower like
            // `list[int]` when it does not name a generated local type. External-IR
            // conversion qualifies local shadowing names before this parser runs.
            generic_annotation
                if generic_annotation.ends_with(']') && generic_annotation.starts_with("List[") =>
            {
                Self::parse_str(
                    &["list", &generic_annotation["List".len()..]].concat(),
                    facts,
                )?
            }
            generic_annotation
                if generic_annotation.ends_with(']') && generic_annotation.starts_with("Dict[") =>
            {
                Self::parse_str(
                    &["dict", &generic_annotation["Dict".len()..]].concat(),
                    facts,
                )?
            }
            generic_annotation
                if generic_annotation.ends_with(']') && generic_annotation.starts_with("Set[") =>
            {
                Self::parse_str(&["set", &generic_annotation["Set".len()..]].concat(), facts)?
            }
            generic_annotation
                if generic_annotation.ends_with(']')
                    && generic_annotation.starts_with("FrozenSet[") =>
            {
                Self::parse_str(
                    &["frozenset", &generic_annotation["FrozenSet".len()..]].concat(),
                    facts,
                )?
            }
            generic_annotation
                if generic_annotation.ends_with(']')
                    && generic_annotation.starts_with("Tuple[") =>
            {
                Self::parse_str(
                    &["tuple", &generic_annotation["Tuple".len()..]].concat(),
                    facts,
                )?
            }
            generic_annotation
                if generic_annotation.ends_with(']') && generic_annotation.starts_with("Type[") =>
            {
                Self::parse_str(
                    &["type", &generic_annotation["Type".len()..]].concat(),
                    facts,
                )?
            }
            dict if dict.starts_with("dict[") && dict.ends_with(']') => {
                let inner_types = dict
                    .strip_prefix("dict[")
                    .expect("the match guard checked the prefix")
                    .strip_suffix(']')
                    .expect("the match guard checked the suffix");
                let inner_types = split_nonempty_top_level(inner_types, ',', true, "dict", value)?;
                // debug_assert_eq!(inner_types.len(), 2);
                let inner_types = inner_types
                    .iter()
                    .map(|x| Self::parse_str(x, facts))
                    .collect::<Result<Vec<_>>>()?;
                if inner_types.len() == 2 {
                    let mut inner_types = inner_types.into_iter();
                    Self::PyDict {
                        key_type: Box::new(inner_types.next().expect("dict arity was checked")),
                        value_type: Box::new(inner_types.next().expect("dict arity was checked")),
                    }
                } else {
                    // A subscripted `dict[...]` with other than two arguments is
                    // malformed; surface it rather than silently emitting an untyped
                    // dict (mirrors the crate's "surface malformed IR" stance). A bare
                    // `dict` is still accepted as untyped by the arm below.
                    return Err(PyBindgenError::CodegenError(format!(
                        "Invalid dict annotation '{value}' \
                         (expected two type arguments, 'dict[<key>, <value>]')"
                    )));
                }
            }
            "dict" | "typing.Dict" | "typing_extensions.Dict" => Self::PyDict {
                key_type: Box::new(Self::Unknown),
                value_type: Box::new(Self::Unknown),
            },
            // `Mapping` is any mapping, not specifically a `dict`; a non-`dict` mapping
            // (`types.MappingProxyType`, a custom `collections.abc.Mapping`) fails
            // `Bound<PyDict>` extraction in return position. Degrade to `PyAny` -- which
            // also matches how subscripted `Mapping[...]` already resolves. `dict`/`Dict`
            // stay `PyDict`: every `dict` subclass passes `PyDict_Check`.
            "Mapping" => {
                facts.record(ParseCause::Mapping);
                Self::PyAny
            }
            frozenset if frozenset.starts_with("frozenset[") && frozenset.ends_with(']') => {
                let inner = single_generic_argument(frozenset, "frozenset", true, "frozenset")?;
                let inner_type = Self::parse_str(&inner, facts)?;
                Self::PyFrozenSet(Box::new(inner_type))
            }
            "frozenset" | "typing.FrozenSet" | "typing_extensions.FrozenSet" => {
                Self::PyFrozenSet(Box::new(Self::Unknown))
            }
            list if list.starts_with("list[") && list.ends_with(']') => {
                let inner = single_generic_argument(list, "list", true, "list")?;
                let inner_type = Self::parse_str(&inner, facts)?;
                Self::PyList(Box::new(inner_type))
            }
            "list" | "typing.List" | "typing_extensions.List" => {
                Self::PyList(Box::new(Self::Unknown))
            }
            // `Sequence` is a protocol, not specifically a `list`: tuples, ranges, and
            // custom sequence implementations are all valid values but fail `PyList`
            // extraction. Keep both bare and parameterized spellings safely untyped.
            "Sequence" => {
                facts.record(ParseCause::Sequence);
                Self::PyAny
            }
            sequence if sequence.starts_with("Sequence[") && sequence.ends_with(']') => {
                let _ = single_generic_argument(sequence, "Sequence", true, "Sequence")?;
                facts.record(ParseCause::Sequence);
                Self::PyAny
            }
            // `Iterable`/`Iterator` (subscripted or bare) map to `PyAny`, NOT
            // `Vec`/`PyList`: pyo3's `Vec` extraction rejects a generator (the canonical
            // iterator value), so lowering to `Vec` produced bindings that fail at
            // runtime on any real iterator. `PyAny` is the faithful, always-extractable
            // handle; the consumer can `try_iter()` it as needed.
            "Iterable" => {
                facts.record(ParseCause::Iterable);
                Self::PyAny
            }
            "Iterator" => {
                facts.record(ParseCause::Iterator);
                Self::PyAny
            }
            iterable if iterable.starts_with("Iterable[") && iterable.ends_with(']') => {
                let _ = single_generic_argument(iterable, "Iterable", true, "Iterable")?;
                facts.record(ParseCause::Iterable);
                Self::PyAny
            }
            iterator if iterator.starts_with("Iterator[") && iterator.ends_with(']') => {
                let _ = single_generic_argument(iterator, "Iterator", true, "Iterator")?;
                facts.record(ParseCause::Iterator);
                Self::PyAny
            }
            set if set.starts_with("set[") && set.ends_with(']') => {
                let inner = single_generic_argument(set, "set", true, "set")?;
                let inner_type = Self::parse_str(&inner, facts)?;
                Self::PySet(Box::new(inner_type))
            }
            "set" | "typing.Set" | "typing_extensions.Set" => Self::PySet(Box::new(Self::Unknown)),
            tuple if tuple.starts_with("tuple[") && tuple.ends_with(']') => {
                let inner_types = tuple
                    .strip_prefix("tuple[")
                    .expect("the match guard checked the prefix")
                    .strip_suffix(']')
                    .expect("the match guard checked the suffix");
                let inner_types = split_nonempty_top_level(inner_types, ',', true, "tuple", value)?;
                let inner_types = inner_types
                    .iter()
                    .map(|x| Self::parse_str(x, facts))
                    .collect::<Result<_>>()?;
                Self::PyTuple(inner_types)
            }
            "tuple" | "typing.Tuple" | "typing_extensions.Tuple" => {
                Self::PyTuple(vec![Self::Unknown])
            }

            // Additional types - std
            "ipaddress.IPv4Address" => Self::IpV4Addr,
            "ipaddress.IPv6Address" => Self::IpV6Addr,
            "os.PathLike" | "pathlib.Path" => Self::Path,
            path_like if path_like.starts_with("os.PathLike[") && path_like.ends_with(']') => {
                let _ = single_generic_argument(path_like, "os.PathLike", true, "os.PathLike")?;
                Self::Path
            }
            "slice" => Self::PySlice,

            // Additional types - num-complex
            "complex" => Self::PyComplex,

            // Additional types - datetime
            #[cfg(not(Py_LIMITED_API))]
            "datetime.date" => Self::PyDate,
            #[cfg(not(Py_LIMITED_API))]
            "datetime.datetime" => Self::PyDateTime,
            "timedelta" | "datetime.timedelta" => Self::PyDelta,
            #[cfg(not(Py_LIMITED_API))]
            "datetime.time" => Self::PyTime,
            #[cfg(not(Py_LIMITED_API))]
            "datetime.tzinfo" => Self::PyTzInfo,

            // Python-specific types
            "capsule" => Self::PyCapsule,
            "cfunction" => Self::PyCFunction,
            #[cfg(not(Py_LIMITED_API))]
            "code" => Self::PyCode,
            "Ellipsis" | "..." => Self::PyEllipsis,
            #[cfg(all(not(Py_LIMITED_API), not(any(PyPy, GraalPy))))]
            "frame" => Self::PyFrame,
            "function" => Self::PyFunction {
                param_types: vec![Self::PyEllipsis],
                return_annotation: Box::new(Self::Unknown),
            },
            // `Callable`/`Callable[...]` denotes any callable object, not specifically a
            // `def`/`lambda`. `Bound<PyFunction>` only extracts real Python functions, so
            // a builtin, bound method, `functools.partial`, or callable instance fails
            // extraction in return position and is over-restricted in argument position.
            // Degrade to `PyAny` -- the faithful, always-extractable handle -- exactly as
            // for `Iterable`/`Iterator`. (The literal `"function"` above stays
            // `PyFunction`: that name is only produced for a genuine function type.)
            "Callable" | "callable" => {
                facts.record(ParseCause::Callable);
                Self::PyAny
            }
            callable if callable.starts_with("Callable[") && callable.ends_with(']') => {
                facts.record(ParseCause::Callable);
                Self::PyAny
            }
            "module" => Self::PyModule,
            #[cfg(not(PyPy))]
            "super" => Self::PySuper,
            "traceback" => Self::PyTraceback,
            // `type[X]` is a Python *type object* (a class), not an instance of
            // `X`. Unwrapping it to `X` made return-position extraction always fail (a
            // class object cannot be extracted as an instance) and forward-position
            // callers pass an instance where a class is expected. Map it to the Python
            // type object instead; the inner `X` carries no faithful Rust type here.
            type_annotation
                if type_annotation.starts_with("type[") && type_annotation.ends_with(']') =>
            {
                let _ = single_generic_argument(type_annotation, "type", true, "type")?;
                Self::PyType
            }
            "type" | "typing.Type" | "typing_extensions.Type" => Self::PyType,

            // classes
            class if class.starts_with("<class '") && class.ends_with("'>") => Self::parse_str(
                class
                    .strip_prefix("<class '")
                    .expect("the match guard checked the prefix")
                    .strip_suffix("'>")
                    .expect("the match guard checked the suffix"),
                facts,
            )?,

            // enums
            enum_annotation
                if enum_annotation.starts_with("<enum '") && enum_annotation.ends_with("'>") =>
            {
                Self::parse_str(
                    enum_annotation
                        .strip_prefix("<enum '")
                        .expect("the match guard checked the prefix")
                        .strip_suffix("'>")
                        .expect("the match guard checked the suffix"),
                    facts,
                )?
            }

            // typing
            builtins if builtins.starts_with("builtins.") => Self::parse_str(
                builtins
                    .strip_prefix("builtins.")
                    .expect("the match guard checked the prefix"),
                facts,
            )?,
            typing if typing.starts_with("typing.") => {
                let suffix = typing
                    .strip_prefix("typing.")
                    .expect("the match guard checked the prefix");
                if is_known_prefixed_type("typing", suffix) {
                    Self::parse_str(suffix, facts)?
                } else {
                    Self::Other(typing.to_owned())
                }
            }
            typing_extensions if typing_extensions.starts_with("typing_extensions.") => {
                let suffix = typing_extensions
                    .strip_prefix("typing_extensions.")
                    .expect("the match guard checked the prefix");
                if is_known_prefixed_type("typing_extensions", suffix) {
                    Self::parse_str(suffix, facts)?
                } else {
                    Self::Other(typing_extensions.to_owned())
                }
            }

            // collections.abc
            collections_abc if collections_abc.starts_with("collections.abc.") => {
                let suffix = collections_abc
                    .strip_prefix("collections.abc.")
                    .expect("the match guard checked the prefix");
                if is_known_prefixed_type("collections.abc", suffix) {
                    Self::parse_str(suffix, facts)?
                } else {
                    Self::Other(collections_abc.to_owned())
                }
            }
            // collections
            collections if collections.starts_with("collections.") => {
                let suffix = collections
                    .strip_prefix("collections.")
                    .expect("the match guard checked the prefix");
                if is_known_prefixed_type("collections", suffix) {
                    Self::parse_str(suffix, facts)?
                } else {
                    Self::Other(collections.to_owned())
                }
            }

            // Forbidden types
            forbidden if crate::config::FORBIDDEN_TYPE_NAMES.contains(&forbidden) => {
                facts.record(ParseCause::ForbiddenName);
                Self::PyAny
            }

            // Other types, that might be known (custom types of modules)
            other => Self::Other(other.to_owned()),
        })
    }
}

#[must_use]
fn is_known_prefixed_type(namespace: &str, spelling: &str) -> bool {
    let mut namespace = namespace;
    let mut spelling = spelling;
    loop {
        let prefixed = [
            ("typing", spelling.strip_prefix("typing.")),
            (
                "typing_extensions",
                spelling.strip_prefix("typing_extensions."),
            ),
            ("collections.abc", spelling.strip_prefix("collections.abc.")),
            ("collections", spelling.strip_prefix("collections.")),
        ]
        .into_iter()
        .find_map(|(nested_namespace, suffix)| suffix.map(|suffix| (nested_namespace, suffix)));
        let Some((nested_namespace, suffix)) = prefixed else {
            break;
        };
        namespace = nested_namespace;
        spelling = suffix;
    }
    let name = spelling.split(['[', '.']).next().unwrap_or(spelling);
    match namespace {
        "typing" | "typing_extensions" => matches!(
            name,
            "Annotated"
                | "Any"
                | "Callable"
                | "Collection"
                | "Dict"
                | "FrozenSet"
                | "Iterable"
                | "Iterator"
                | "List"
                | "Literal"
                | "Mapping"
                | "Optional"
                | "Sequence"
                | "Set"
                | "Tuple"
                | "Type"
                | "Union"
                | "bool"
                | "bytearray"
                | "bytes"
                | "complex"
                | "dict"
                | "float"
                | "frozenset"
                | "int"
                | "list"
                | "set"
                | "str"
                | "tuple"
                | "type"
        ),
        "collections.abc" => matches!(
            name,
            "Callable" | "Collection" | "Iterable" | "Iterator" | "Mapping" | "Sequence"
        ),
        _ => false,
    }
}

fn validate_balanced_brackets(value: &str) -> Result<()> {
    let mut delimiters = Vec::new();
    let mut characters = crate::lexical::unquoted_chars(value);
    for (_, character) in characters.by_ref() {
        match character {
            '[' | '(' | '{' => delimiters.push(character),
            ']' | ')' | '}' => {
                let expected = match character {
                    ']' => '[',
                    ')' => '(',
                    _ => '{',
                };
                if delimiters.pop() != Some(expected) {
                    return Err(PyBindgenError::CodegenError(format!(
                        "Unbalanced brackets in type annotation '{value}'"
                    )));
                }
            }
            _ => {}
        }
    }
    if characters.unterminated() {
        Err(PyBindgenError::CodegenError(format!(
            "Unbalanced quotes in type annotation '{value}'"
        )))
    } else if delimiters.is_empty() {
        Ok(())
    } else {
        Err(PyBindgenError::CodegenError(format!(
            "Unbalanced brackets in type annotation '{value}'"
        )))
    }
}

/// Strip one complete quoted payload.
///
/// Matching first/last quotes are not enough: `'pkg.A' | 'pkg.B'` is a union of two
/// quoted forward references, not one outer-quoted annotation. Requiring no unescaped
/// matching quote inside also prevents `ForwardRef('X', module='m')` from being partially
/// unwrapped as the nonsensical type `X', module='m`.
#[must_use]
fn strip_exact_quoted_payload(value: &str) -> Option<&str> {
    let width = crate::lexical::quote_width(value, 0)?;
    let (end, closed) = crate::lexical::quoted_span(value, 0)?;
    (closed && end == value.len()).then(|| &value[width..end - width])
}

/// Unwrap the textual spellings emitted for a `typing.ForwardRef` without evaluating
/// the annotation. Exact wrapper names and a single quoted payload are required, so
/// malformed/call-like strings safely fall through to the ordinary `Other` path.
#[must_use]
fn strip_textual_forward_ref(value: &str) -> Option<&str> {
    [
        "ForwardRef",
        "typing.ForwardRef",
        "typing_extensions.ForwardRef",
    ]
    .iter()
    .find_map(|name| {
        let inner = value
            .strip_prefix(name)?
            .strip_prefix('(')?
            .strip_suffix(')')?
            .trim();
        strip_exact_quoted_payload(inner)
    })
}

/// Return the contents of an exact named `[...]` generic spelling.
#[must_use]
fn strip_named_generic<'a>(value: &'a str, names: &[&str]) -> Option<&'a str> {
    names.iter().find_map(|name| {
        value
            .strip_prefix(name)?
            .strip_prefix('[')?
            .strip_suffix(']')
    })
}

/// Whether `s` contains `sep` outside nested delimiters and quoted strings.
///
/// Used to detect a **top-level** PEP 604 union `|` so a `|` nested inside a
/// container's type arguments (`dict[str, int | float]`) is not mistaken for a
/// top-level union operator.
#[must_use]
fn has_top_level(s: &str, sep: char) -> bool {
    let mut depth: isize = 0;
    for (_, c) in crate::lexical::unquoted_chars(s) {
        match c {
            '[' | '(' | '{' => depth += 1,
            ']' | ')' | '}' => depth -= 1,
            _ if c == sep && depth == 0 => return true,
            _ => {}
        }
    }
    false
}

/// Split `s` on `sep` occurrences outside nested delimiters and quoted strings.
///
/// Nested separators are preserved intact so the container arms can recurse into
/// them.
#[must_use]
fn split_top_level(s: &str, sep: char) -> Vec<String> {
    let mut parts = Vec::new();
    let mut depth: isize = 0;
    let mut start = 0;
    for (index, c) in crate::lexical::unquoted_chars(s) {
        match c {
            '[' | '(' | '{' => depth += 1,
            ']' | ')' | '}' => depth -= 1,
            _ if c == sep && depth == 0 => {
                parts.push(s[start..index].trim().to_owned());
                start = index + c.len_utf8();
            }
            _ => {}
        }
    }
    parts.push(s[start..].trim().to_owned());
    parts
}

/// Extract exactly one top-level type argument from `Name[...]`.
fn single_generic_argument(
    annotation: &str,
    name: &str,
    allow_trailing: bool,
    kind: &str,
) -> Result<String> {
    let inner = annotation
        .strip_prefix(name)
        .and_then(|value| value.strip_prefix('['))
        .and_then(|value| value.strip_suffix(']'))
        .expect("guarded by the caller's exact generic match");
    let mut arguments = split_top_level(inner, ',');
    if allow_trailing && arguments.last().is_some_and(String::is_empty) {
        arguments.pop();
    }
    if arguments.len() != 1 || arguments[0].is_empty() {
        return Err(PyBindgenError::CodegenError(format!(
            "Invalid {kind} annotation '{annotation}' \
             (expected exactly one type argument)"
        )));
    }
    Ok(arguments.pop().expect("the argument count was checked"))
}

/// Split a generic argument list while rejecting missing operands.
///
/// Python subscriptions accept one trailing comma (`tuple[int,]`,
/// `dict[str, int,]`, `Union[int,]`), but an empty argument anywhere else is
/// malformed. Operators such as PEP 604 `|` opt out of trailing-comma handling,
/// so `int |` remains an error instead of being misread as `Optional[int]`.
fn split_nonempty_top_level(
    s: &str,
    sep: char,
    allow_trailing: bool,
    kind: &str,
    annotation: &str,
) -> Result<Vec<String>> {
    let mut parts = split_top_level(s, sep);
    if allow_trailing && parts.last().is_some_and(String::is_empty) {
        parts.pop();
    }
    if parts.is_empty() || parts.iter().any(String::is_empty) {
        return Err(PyBindgenError::CodegenError(format!(
            "Invalid {kind} annotation '{annotation}' (empty type argument)"
        )));
    }
    Ok(parts)
}
#[cfg(test)]
mod tests {
    use super::*;
    use std::str::FromStr;

    thread_local! {
        pub(super) static UNION_PROBES: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    }

    #[test]
    fn parse_facts_record_only_branches_the_parser_visits() {
        let mut facts = ParseFacts::default();
        assert_eq!(
            Type::parse_str("typing.Annotated[int, 'Any']", &mut facts).unwrap(),
            Type::PyInt
        );
        assert_eq!(
            facts,
            ParseFacts::default(),
            "opaque metadata is not parsed as a type"
        );
        assert_eq!(
            Type::parse_str("Sequence[Any]", &mut facts).unwrap(),
            Type::PyAny
        );
        assert!(facts.contains(ParseCause::Sequence));
        assert!(
            !facts.contains(ParseCause::ExplicitAny),
            "the legacy Sequence branch does not parse its parameter"
        );
        let mut facts = ParseFacts::default();
        assert_eq!(
            Type::parse_str("Optional[ForwardRef('typing.Any')]", &mut facts).unwrap(),
            Type::Optional(Box::new(Type::PyAny))
        );
        assert!(facts.contains(ParseCause::ExplicitAny));
        assert!(!facts.contains(ParseCause::Sequence));
    }

    #[test]
    fn union_members_dedupe_by_one_set_probe_in_first_seen_order() {
        let counts = [128, 256].map(|count| {
            let members: Vec<Type> = (0..count)
                .map(|index| Type::Other(format!("pkg.T{index}")))
                .collect();
            // The former normalization compared each member with every earlier distinct one.
            let scanned = count * (count - 1) / 2;
            UNION_PROBES.with(|probes| probes.set(0));
            assert_eq!(Type::union_from(members.clone()), Type::Union(members));
            (scanned, UNION_PROBES.with(std::cell::Cell::get))
        });
        assert_eq!(counts, [(8_128, 128), (32_640, 256)]);

        let other = |name: &str| Type::Other(name.to_owned());
        assert_eq!(
            Type::union_from(vec![
                other("b"),
                Type::Optional(Box::new(other("a"))),
                Type::Union(vec![other("b"), Type::PyNone, other("c")]),
                other("a"),
            ]),
            Type::Union(vec![other("b"), other("a"), Type::PyNone, other("c")])
        );
        assert_eq!(
            Type::union_from(vec![Type::PyNone, other("a"), Type::PyNone]),
            Type::Optional(Box::new(other("a")))
        );
    }

    #[test]
    fn triple_quoted_literal_values_parse_as_one_string() {
        for annotation in [
            r#"Literal["""a "Color" b"""]"#,
            r#"Literal['''it's''', "x"]"#,
            r#"Optional[Literal['''a, "b"]''']]"#,
        ] {
            assert!(
                Type::parse_str(annotation, &mut ParseFacts::default()).is_ok(),
                "{annotation}"
            );
        }
        let error = Type::parse_str("Literal['''open]", &mut ParseFacts::default()).unwrap_err();
        assert!(error.to_string().contains("Unbalanced quotes"), "{error}");
    }

    #[test]
    fn spelled_unpacked_tuple_keeps_the_segment_for_tuple_handle_lowering() {
        for spelling in [
            "tuple[int, *tuple[str, ...]]",
            "tuple[int, typing.Unpack[tuple[str, ...]]]",
        ] {
            let parsed = Type::parse_str(spelling, &mut ParseFacts::default()).unwrap();
            let Type::PyTuple(items) = &parsed else {
                panic!("{spelling} should parse as a tuple: {parsed:?}");
            };
            assert!(
                matches!(items.last(), Some(Type::Other(segment)) if segment.starts_with('*') || segment.contains("Unpack[")),
                "{spelling} should keep its unpacked segment: {parsed:?}"
            );
        }
    }

    #[test]
    fn malformed_generic_brackets_are_rejected_before_fallback() {
        for malformed in [
            "list[int",
            "dict[str, int]]",
            "Optional[list[int]",
            "ForwardRef('User']",
            "Literal[{'key': (1, 2}]",
        ] {
            let error = malformed
                .parse::<Type>()
                .expect_err("malformed generic annotations must not degrade to Other/PyAny");
            assert!(
                error.to_string().contains("Unbalanced brackets"),
                "{malformed}: {error}"
            );
        }
    }

    #[test]
    fn brackets_inside_annotated_string_metadata_are_ignored() {
        assert_eq!(
            r#"Annotated[dict[str, int], "range["]"#.parse::<Type>().unwrap(),
            Type::PyDict {
                key_type: Box::new(Type::PyString),
                value_type: Box::new(Type::PyInt),
            }
        );
    }

    #[test]
    fn capitalized_typing_generics_lower_like_lowercase_builtins() {
        for (upper, lower) in [
            ("List[int]", "list[int]"),
            ("Dict[str, int]", "dict[str, int]"),
            ("Set[int]", "set[int]"),
            ("FrozenSet[int]", "frozenset[int]"),
            ("Tuple[int, str]", "tuple[int, str]"),
        ] {
            assert_eq!(
                upper.parse::<Type>().unwrap(),
                lower.parse::<Type>().unwrap(),
                "capitalized `{upper}` must lower like `{lower}`",
            );
        }
        // A bare capitalized name (no subscript) stays a user-class reference, not a container.
        assert_eq!(
            "Listener".parse::<Type>().unwrap(),
            Type::Other("Listener".to_owned())
        );
    }

    #[test]
    fn union_normalization_is_total_for_duplicate_and_all_none_args() {
        assert_eq!(
            Type::union_from(vec![Type::PyNone, Type::PyNone]),
            Type::PyNone
        );
        assert_eq!(
            Type::union_from(vec![Type::PyInt, Type::PyInt, Type::PyNone]),
            Type::Optional(Box::new(Type::PyInt))
        );
        assert_eq!(Type::union_from(Vec::new()), Type::Unknown);
    }

    #[test]
    fn union_normalization_recursively_flattens_union_and_optional_members() {
        assert_eq!(
            Type::union_from(vec![
                Type::Union(vec![Type::PyInt, Type::PyString]),
                Type::Optional(Box::new(Type::PyInt)),
            ]),
            Type::Union(vec![Type::PyInt, Type::PyString, Type::PyNone])
        );
        assert_eq!(
            Type::union_from(vec![Type::Optional(Box::new(Type::Optional(Box::new(
                Type::PyInt,
            ))))]),
            Type::Optional(Box::new(Type::PyInt))
        );
    }

    #[test]
    fn separately_quoted_forward_refs_form_a_union_without_outer_quote_mangling() {
        assert_eq!(
            Type::from_str("'pkg.A' | 'pkg.A'").unwrap(),
            Type::Other("pkg.A".to_owned()),
        );
        assert_eq!(
            Type::from_str("'pkg.A' | 'pkg.B'").unwrap(),
            Type::Union(vec![
                Type::Other("pkg.A".to_owned()),
                Type::Other("pkg.B".to_owned()),
            ]),
        );
    }

    // An annotation whose fragmentation yields an excess `]` (`tuple[int], str]`)
    // must return Err from `from_str` rather than panicking.
    #[test]
    fn from_str_unbalanced_bracket_annotation_returns_err() {
        assert!(
            Type::from_str("tuple[int], str]").is_err(),
            "unbalanced-bracket annotation must be Err, not panic"
        );
    }

    #[test]
    fn unmatched_opening_bracket_annotation_returns_err() {
        assert!(
            Type::from_str("dict[str, list[int]").is_err(),
            "an annotation missing its outer closing `]` must be rejected"
        );
    }

    #[test]
    fn top_level_split_ignores_nested_and_quoted_commas() {
        assert_eq!(
            split_top_level(
                r#"Literal["a,b"], dict[str, int], ForwardRef('X', module='m')"#,
                ',',
            ),
            vec![
                r#"Literal["a,b"]"#.to_owned(),
                "dict[str, int]".to_owned(),
                "ForwardRef('X', module='m')".to_owned(),
            ]
        );
    }

    #[test]
    fn quoted_literal_brackets_and_commas_are_valid_nested_types() {
        let parsed = Type::from_str(r#"tuple[Literal["["], Literal["a,b"], int]"#).unwrap();
        assert!(
            matches!(parsed, Type::PyTuple(ref items) if items.len() == 3 && items[2] == Type::PyInt),
            "quoted Literal payloads must not perturb delimiter parsing: {parsed:?}"
        );
    }

    #[test]
    fn generic_argument_trailing_commas_match_python_subscription_syntax() {
        assert_eq!(
            Type::from_str("tuple[int,]").unwrap(),
            Type::PyTuple(vec![Type::PyInt])
        );
        assert_eq!(
            Type::from_str("dict[str, int,]").unwrap(),
            Type::PyDict {
                key_type: Box::new(Type::PyString),
                value_type: Box::new(Type::PyInt),
            }
        );
        assert_eq!(Type::from_str("Union[int,]").unwrap(), Type::PyInt);
        assert_eq!(
            Type::from_str(r#"Annotated[int, "metadata",]"#).unwrap(),
            Type::PyInt
        );
        assert_eq!(
            Type::from_str("typing_extensions.List[int,]").unwrap(),
            Type::PyList(Box::new(Type::PyInt))
        );
        assert_eq!(
            Type::from_str("collections.abc.Sequence[int,]").unwrap(),
            Type::PyAny
        );
        assert_eq!(Type::from_str("typing.Type[int,]").unwrap(), Type::PyType);
        assert_eq!(Type::from_str("os.PathLike[str,]").unwrap(), Type::Path);
    }

    #[test]
    fn missing_generic_and_union_operands_are_rejected() {
        for malformed in [
            "int |",
            "| int",
            "int || str",
            "Union[, int]",
            "Union[int, , str]",
            "tuple[, int]",
            "tuple[int, , str]",
            "dict[, int]",
            "dict[str, ,]",
            "Annotated[int, , metadata]",
            "Array[; 2]",
        ] {
            let error = Type::from_str(malformed)
                .expect_err("empty operands must not be interpreted as Python None");
            assert!(
                error.to_string().contains("empty type argument"),
                "{malformed}: {error}"
            );
        }
    }

    #[test]
    fn single_argument_generics_reject_missing_or_multiple_arguments() {
        for malformed in [
            "Optional[]",
            "typing.Optional[int,]",
            "Optional[int, str]",
            "Collection[]",
            "typing.Collection[int, str]",
            "list[]",
            "typing_extensions.List[int, str]",
            "set[]",
            "Set[int, str]",
            "frozenset[]",
            "typing.FrozenSet[int, str]",
            "type[]",
            "typing.Type[int, str]",
            "os.PathLike[]",
            "os.PathLike[str, bytes]",
            "Sequence[]",
            "collections.abc.Sequence[int, str]",
            "Iterable[]",
            "typing.Iterator[int, str]",
        ] {
            let error = Type::from_str(malformed)
                .expect_err("single-argument generic arity must be validated");
            assert!(
                error
                    .to_string()
                    .contains("expected exactly one type argument"),
                "{malformed}: {error}"
            );
        }
    }

    #[test]
    fn deeply_nested_annotations_fail_cleanly_and_reset_depth() {
        let nested =
            (0..MAX_TYPE_PARSE_DEPTH).fold("int".to_owned(), |inner, _| format!("list[{inner}]"));
        let error = Type::from_str(&nested)
            .expect_err("annotation recursion must stop before overflowing the process stack");
        assert!(
            error
                .to_string()
                .contains("type annotation nesting exceeds the supported depth"),
            "{error}"
        );

        // Every active guard must unwind on the error path.
        assert_eq!(Type::from_str("int").unwrap(), Type::PyInt);
    }

    #[test]
    fn deeply_repeated_qualified_prefixes_share_the_depth_limit() {
        let prefixed = format!("{}int", "typing.".repeat(MAX_TYPE_PARSE_DEPTH));
        let error = Type::from_str(&prefixed)
            .expect_err("prefix normalization recursion must share the nesting bound");
        assert!(
            error
                .to_string()
                .contains("type annotation nesting exceeds the supported depth"),
            "{error}"
        );
        assert_eq!(Type::from_str("typing.int").unwrap(), Type::PyInt);
    }

    #[test]
    fn fixed_array_separator_ignores_nested_and_quoted_semicolons() {
        assert_eq!(
            Type::from_str(r#"Array[Literal[";"]; 2]"#).unwrap(),
            Type::FixedArray(Box::new(Type::PyAny), vec![2],)
        );
        assert!(Type::from_str("Array[int; 2; 3]").is_err());
    }

    // A `|` nested inside a container's type arguments must NOT be split at the
    // top level; the container arm handles it (the nested union lowering to PyAny).
    #[test]
    fn nested_union_inside_container_is_not_top_level_split() {
        let parsed = Type::from_str("dict[str, int | float]").unwrap();
        match parsed {
            Type::PyDict {
                key_type,
                value_type,
            } => {
                assert_eq!(*key_type, Type::PyString);
                // The nested `int | float` union is a genuine multi-type union.
                assert!(
                    matches!(*value_type, Type::Union(_)),
                    "nested `int | float` should parse as a union, got {value_type:?}"
                );
            }
            other => panic!("expected PyDict, got {other:?}"),
        }
    }

    // `X | None` at the top level lowers to Optional<X>.
    #[test]
    fn top_level_optional_union() {
        assert_eq!(
            Type::from_str("int | None").unwrap(),
            Type::Optional(Box::new(Type::PyInt))
        );
    }

    // A genuine multi-type union (no None) is a `Union` (lowers to PyAny) rather
    // than aborting generation.
    #[test]
    fn top_level_multi_type_union_is_union_not_abort() {
        let parsed = Type::from_str("int | str | bytes").unwrap();
        assert!(
            matches!(parsed, Type::Union(ref v) if v.len() == 3),
            "a 3-way union must parse as Union(3), got {parsed:?}"
        );
    }

    // A top-level PEP 604 union with a duplicate member must dedup down to the bare
    // type, exactly like the live-object path's `union_from`, instead of a redundant
    // 2-element `Union`.
    #[test]
    fn top_level_union_dedups_duplicate_members() {
        assert_eq!(Type::from_str("int | int").unwrap(), Type::PyInt);
    }

    // The pre-PEP-604 `typing.Optional[X]` spelling must parse identically to the
    // live-object path, since it is the only spelling forward-reference strings and
    // external-IR annotations ever see.
    #[test]
    fn optional_bracket_form_keeps_its_inner_type() {
        assert_eq!(
            Type::from_str("Optional[int]").unwrap(),
            Type::Optional(Box::new(Type::PyInt))
        );
    }

    #[test]
    fn union_bracket_form_keeps_its_members() {
        assert_eq!(
            Type::from_str("Union[int, str]").unwrap(),
            Type::Union(vec![Type::PyInt, Type::PyString])
        );
    }

    // `Union[X, None]` collapses to `Optional<X>`, matching the live-object path.
    #[test]
    fn union_bracket_form_with_none_is_optional() {
        assert_eq!(
            Type::from_str("Union[int, None]").unwrap(),
            Type::Optional(Box::new(Type::PyInt))
        );
    }

    // A `Union[...]` with a duplicate member must dedup down to the bare type.
    #[test]
    fn union_bracket_form_dedups_duplicate_members() {
        assert_eq!(Type::from_str("Union[int, int]").unwrap(), Type::PyInt);
    }

    // Nested brackets inside a `Union[...]` argument must not be mistaken for the
    // top-level comma split (mirrors `nested_union_inside_container_is_not_top_level_split`
    // for the `Union[` bracket form).
    #[test]
    fn union_bracket_form_respects_nested_brackets() {
        assert_eq!(
            Type::from_str("Union[dict[str, int], str]").unwrap(),
            Type::Union(vec![
                Type::PyDict {
                    key_type: Box::new(Type::PyString),
                    value_type: Box::new(Type::PyInt),
                },
                Type::PyString,
            ])
        );
    }

    // `type[X]` maps to a Python type object, not to `X`.
    #[test]
    fn type_subscript_maps_to_py_type() {
        assert_eq!(Type::from_str("type[int]").unwrap(), Type::PyType);
    }

    #[test]
    fn bare_collections_and_qualified_aliases_are_recognized() {
        assert_eq!(
            Type::from_str("set").unwrap(),
            Type::PySet(Box::new(Type::Unknown))
        );
        assert_eq!(
            Type::from_str("typing.FrozenSet").unwrap(),
            Type::PyFrozenSet(Box::new(Type::Unknown))
        );
        assert_eq!(Type::from_str("typing.Type[int]").unwrap(), Type::PyType);
        assert_eq!(
            Type::from_str("typing_extensions.Set[int]").unwrap(),
            Type::PySet(Box::new(Type::PyInt))
        );
    }

    #[test]
    fn unqualified_capitalized_collection_names_remain_local_types() {
        for name in ["Dict", "List", "Set", "FrozenSet", "Tuple", "Type"] {
            assert_eq!(
                Type::from_str(name).unwrap(),
                Type::Other(name.to_owned()),
                "{name} may name a user-defined class"
            );
        }

        assert_eq!(
            Type::from_str("typing.Dict").unwrap(),
            Type::PyDict {
                key_type: Box::new(Type::Unknown),
                value_type: Box::new(Type::Unknown),
            }
        );
        assert_eq!(
            Type::from_str("typing_extensions.List").unwrap(),
            Type::PyList(Box::new(Type::Unknown))
        );
        assert_eq!(Type::from_str("typing.Type").unwrap(), Type::PyType);
    }

    // Iterator/Iterable annotations map to PyAny (a generator is not extractable
    // as a `Vec`), not to `PyList`.
    #[test]
    fn iterator_iterable_map_to_py_any_not_list() {
        assert_eq!(Type::from_str("Iterator[int]").unwrap(), Type::PyAny);
        assert_eq!(Type::from_str("Iterable[int]").unwrap(), Type::PyAny);
        assert_eq!(Type::from_str("Iterator").unwrap(), Type::PyAny);
        assert_eq!(Type::from_str("Iterable").unwrap(), Type::PyAny);
    }

    #[test]
    fn annotated_strings_keep_only_bracket_aware_wrapped_type() {
        assert_eq!(
            Type::from_str(r#"Annotated[int, "metadata"]"#).unwrap(),
            Type::PyInt
        );
        assert_eq!(
            Type::from_str("typing.Annotated[dict[str, tuple[int, int]], Meta[list[str]]]")
                .unwrap(),
            Type::PyDict {
                key_type: Box::new(Type::PyString),
                value_type: Box::new(Type::PyTuple(vec![Type::PyInt, Type::PyInt])),
            }
        );
        assert_eq!(
            Type::from_str(
                r#"typing_extensions.Annotated[Optional["User"], "comma, in metadata"]"#,
            )
            .unwrap(),
            Type::Optional(Box::new(Type::Other("User".to_owned())))
        );
    }

    #[test]
    fn textual_forward_refs_unwrap_without_evaluation() {
        assert_eq!(
            Type::from_str("ForwardRef('User')").unwrap(),
            Type::Other("User".to_owned())
        );
        assert_eq!(
            Type::from_str(r#"typing.ForwardRef("package.User")"#).unwrap(),
            Type::Other("package.User".to_owned())
        );
        assert_eq!(
            Type::from_str("Optional[typing_extensions.ForwardRef('User')]").unwrap(),
            Type::Optional(Box::new(Type::Other("User".to_owned())))
        );
        assert_eq!(
            Type::from_str("list[ForwardRef('User')]").unwrap(),
            Type::PyList(Box::new(Type::Other("User".to_owned())))
        );
        let extended = "ForwardRef('User', module='package')";
        assert_eq!(
            Type::from_str(extended).unwrap(),
            Type::Other(extended.to_owned()),
            "call arguments outside the quoted payload must not be partially unwrapped"
        );
    }

    #[test]
    fn qualified_builtin_and_standard_types_have_string_parity() {
        assert_eq!(
            Type::from_str("builtins.list[int]").unwrap(),
            Type::PyList(Box::new(Type::PyInt))
        );
        assert_eq!(
            Type::from_str("builtins.dict[str, float]").unwrap(),
            Type::PyDict {
                key_type: Box::new(Type::PyString),
                value_type: Box::new(Type::PyFloat),
            }
        );
        assert_eq!(Type::from_str("datetime.timedelta").unwrap(), Type::PyDelta);
        assert_eq!(Type::from_str("os.PathLike[str]").unwrap(), Type::Path);
    }
}
