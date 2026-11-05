//! Bounded, static planning and emission for finite scalar annotations.
//!
//! This module deliberately has no dependency on the engine's `Type` model. The
//! current model erases `typing.Literal` values, so adapters can construct
//! [`NormalizedAnnotation`] from either captured runtime facts or IR text before
//! asking this leaf to plan a helper.

use proc_macro2::TokenStream;
use quote::{format_ident, quote};
use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, BTreeSet};
use std::iter::Peekable;
use std::rc::Rc;
use std::str::Chars;
use syn::Ident;

pub(crate) const MAX_UNION_BRANCHES: usize = 8;
pub(crate) const MAX_LITERAL_VALUES: usize = 32;
/// Keep recursive parsing comfortably below the engine's shared type parser
/// limit. This also bounds the temporary delimiter stack used by preflight.
const MAX_ANNOTATION_DEPTH: usize = 64;

/// Exact scalar type. Boolean is separate from integer despite Python's subtype
/// relation (`bool` is an `int` subclass).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum ScalarType {
    Bool,
    Int,
    Str,
}

/// A Python literal that has a deterministic Rust representation.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum ScalarValue {
    Bool(bool),
    Int(i64),
    Str(String),
}

impl ScalarValue {
    #[must_use]
    fn scalar_type(&self) -> ScalarType {
        match self {
            Self::Bool(_) => ScalarType::Bool,
            Self::Int(_) => ScalarType::Int,
            Self::Str(_) => ScalarType::Str,
        }
    }
}

/// A normalized annotation fact supplied by an acquisition adapter.
///
/// Literal values are sets: duplicate values normalize away. Branch ordering and
/// equality are not significant and are canonicalized by [`plan`]. `None` is
/// intentionally represented by the caller's existing `Option` layer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum NormalizedBranch {
    Broad(ScalarType),
    Literals(Vec<ScalarValue>),
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(crate) struct NormalizedAnnotation {
    pub(crate) branches: Vec<NormalizedBranch>,
    pub(crate) optional: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FallbackReason {
    Empty,
    UnsupportedSyntax,
    UnsupportedScalar,
    TooDeep,
    Overlapping,
    TooManyBranches,
    TooManyLiteralValues,
}

impl FallbackReason {
    #[must_use]
    pub(crate) const fn analysis_code(self) -> &'static str {
        match self {
            Self::Overlapping => "literal_union_ambiguous",
            Self::TooManyBranches | Self::TooManyLiteralValues | Self::TooDeep => {
                "literal_union_limit"
            }
            Self::Empty | Self::UnsupportedSyntax | Self::UnsupportedScalar => {
                "literal_union_unsupported"
            }
        }
    }
}

/// Canonical branch representation emitted by this module.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum PlannedBranch {
    Broad(ScalarType),
    Literals(Vec<ScalarValue>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Plan {
    branches: Vec<PlannedBranch>,
    canonical_key: String,
    optional: bool,
}

/// Module-scoped helper reuse and collision-safe names. Its allocator is shared
/// with generated call-builder types so neither generated namespace can collide.
pub(crate) struct HelperRegistry {
    names: Rc<RefCell<crate::syntax::naming::NameAllocator>>,
    helpers: RefCell<BTreeMap<String, (Ident, Plan)>>,
    /// Number of helper identity requests, including reuse of an existing helper.
    requests: Cell<u64>,
    /// Helper identities handed out while a selected class is being prepared.
    observed: RefCell<Option<Vec<Ident>>>,
}

impl HelperRegistry {
    pub(crate) fn new(names: Rc<RefCell<crate::syntax::naming::NameAllocator>>) -> Self {
        Self {
            names,
            helpers: RefCell::new(BTreeMap::new()),
            requests: Cell::new(0),
            observed: RefCell::new(None),
        }
    }

    pub(crate) fn ident_for(&self, plan: Plan) -> Ident {
        self.requests.set(self.requests.get().wrapping_add(1));
        let existing = self
            .helpers
            .borrow()
            .get(plan.canonical_key())
            .map(|(ident, _)| ident.clone());
        let ident = existing.unwrap_or_else(|| {
            let ident = self.names.borrow_mut().allocate("Pyo3BindgenLiteralUnion");
            let key = plan.canonical_key().to_owned();
            self.helpers.borrow_mut().insert(key, (ident.clone(), plan));
            ident
        });
        if let Some(observed) = self.observed.borrow_mut().as_mut() {
            observed.push(ident.clone());
        }
        ident
    }

    /// Number of helper identity requests, whether or not they allocated a new helper.
    #[must_use]
    pub(crate) fn request_count(&self) -> u64 {
        self.requests.get()
    }

    /// Start recording every helper identity returned by [`Self::ident_for`].
    pub(crate) fn observe(&self) {
        *self.observed.borrow_mut() = Some(Vec::new());
    }

    /// Stop recording and return the identities in request order.
    pub(crate) fn finish_observing(&self) -> Vec<Ident> {
        self.observed.borrow_mut().take().unwrap_or_default()
    }

    #[must_use]
    pub(crate) fn helpers(&self) -> Vec<(Ident, Plan)> {
        self.helpers.borrow().values().cloned().collect()
    }
}

impl Plan {
    /// Stable, unambiguous identity for helper reuse. This is independent of
    /// source spelling, branch order, and hash-map iteration order.
    #[must_use]
    pub(crate) fn canonical_key(&self) -> &str {
        &self.canonical_key
    }

    /// Whether the source annotation includes `None`. The caller wraps the
    /// helper type with its existing `Option` lowering.
    #[must_use]
    pub(crate) const fn is_optional(&self) -> bool {
        self.optional
    }

    /// Whether this annotation needs a new helper type. A lone broad scalar
    /// preserves the existing primitive/`Option<primitive>` surface.
    #[must_use]
    pub(crate) fn uses_helper(&self) -> bool {
        self.branches
            .iter()
            .any(|branch| matches!(branch, PlannedBranch::Literals(_)))
            || self.branches.len() > 1
    }

    #[must_use]
    pub(crate) fn variant_count(&self) -> usize {
        self.branches
            .iter()
            .map(|branch| match branch {
                PlannedBranch::Literals(values) => values.len(),
                PlannedBranch::Broad(_) => 1,
            })
            .sum()
    }

    /// Emit a public helper enum with exact extraction and owned/borrowed
    /// `IntoPyObject` implementations. Variant contract:
    /// `Literal0..LiteralN` follow canonical literal order; broad payloads are
    /// `Bool(bool)`, `Int(i64)`, and `Str(String)`.
    pub(crate) fn emit(&self, ident: &Ident) -> TokenStream {
        let mut variants = Vec::new();
        let mut extract_arms = Vec::new();
        let mut to_python_arms = Vec::new();
        let mut literal_index = 0usize;

        for branch in &self.branches {
            match branch {
                PlannedBranch::Literals(values) => {
                    for value in values {
                        let variant = format_ident!("Literal{literal_index}");
                        literal_index += 1;
                        variants.push(quote!(#variant));
                        let (ty, value_tokens, exact_type) = literal_parts(value);
                        extract_arms.push(quote! {
                            if ::pyo3::types::PyAnyMethods::is_exact_instance_of::<#exact_type>(obj.as_any()) {
                                let extracted = match ::pyo3::types::PyAnyMethods::extract::<#ty>(obj.as_any()) {
                                    ::std::result::Result::Ok(value) => value,
                                    ::std::result::Result::Err(_) => {
                                        return ::std::result::Result::Err(
                                            ::pyo3::exceptions::PyTypeError::new_err(
                                                ::std::format!("value does not match {}", stringify!(#ident)),
                                            ),
                                        );
                                    }
                                };
                                if extracted == #value_tokens {
                                    return ::std::result::Result::Ok(Self::#variant);
                                }
                            }
                        });
                        to_python_arms.push(quote!(Self::#variant => ::pyo3::IntoPyObjectExt::into_bound_py_any(#value_tokens, py)));
                    }
                }
                PlannedBranch::Broad(scalar) => {
                    let (variant, ty, exact_type) = broad_parts(*scalar);
                    variants.push(quote!(#variant(#ty)));
                    extract_arms.push(quote! {
                        if ::pyo3::types::PyAnyMethods::is_exact_instance_of::<#exact_type>(obj.as_any()) {
                            return match ::pyo3::types::PyAnyMethods::extract::<#ty>(obj.as_any()) {
                                ::std::result::Result::Ok(value) => ::std::result::Result::Ok(Self::#variant(value)),
                                ::std::result::Result::Err(_) => ::std::result::Result::Err(
                                    ::pyo3::exceptions::PyTypeError::new_err(
                                        ::std::format!("value does not match {}", stringify!(#ident)),
                                    ),
                                ),
                            };
                        }
                    });
                    to_python_arms.push(quote!(Self::#variant(value) => ::pyo3::IntoPyObjectExt::into_bound_py_any(value, py)));
                }
            }
        }

        quote! {
            #[derive(Debug, Clone, PartialEq)]
            pub enum #ident {
                #(#variants,)*
            }

            #[automatically_derived]
            impl<'py> ::pyo3::FromPyObject<'_, 'py> for #ident {
                type Error = ::pyo3::PyErr;

                fn extract(
                    obj: ::pyo3::Borrowed<'_, 'py, ::pyo3::types::PyAny>,
                ) -> ::std::result::Result<Self, ::pyo3::PyErr> {
                    #(#extract_arms)*
                    ::std::result::Result::Err(
                        ::pyo3::exceptions::PyTypeError::new_err(
                            ::std::format!("value does not match {}", stringify!(#ident)),
                        ),
                    )
                }
            }

            #[automatically_derived]
            impl<'py> ::pyo3::IntoPyObject<'py> for #ident {
                type Target = ::pyo3::types::PyAny;
                type Output = ::pyo3::Bound<'py, ::pyo3::types::PyAny>;
                type Error = ::pyo3::PyErr;

                fn into_pyobject(
                    self,
                    py: ::pyo3::marker::Python<'py>,
                ) -> ::std::result::Result<Self::Output, Self::Error> {
                    match self {
                        #(#to_python_arms,)*
                    }
                }
            }

            #[automatically_derived]
            impl<'a, 'py> ::pyo3::IntoPyObject<'py> for &'a #ident {
                type Target = ::pyo3::types::PyAny;
                type Output = ::pyo3::Bound<'py, ::pyo3::types::PyAny>;
                type Error = ::pyo3::PyErr;

                fn into_pyobject(
                    self,
                    py: ::pyo3::marker::Python<'py>,
                ) -> ::std::result::Result<Self::Output, Self::Error> {
                    ::pyo3::IntoPyObjectExt::into_bound_py_any(self.clone(), py)
                }
            }
        }
    }
}

/// Plan normalized scalar facts. `Err` means the caller must keep the existing
/// dynamic mapping and report the returned explanation.
pub(crate) fn plan(input: NormalizedAnnotation) -> Result<Plan, FallbackReason> {
    let mut broad = BTreeSet::new();
    let mut literals = BTreeSet::new();
    for branch in input.branches {
        match branch {
            NormalizedBranch::Broad(scalar) => {
                broad.insert(scalar);
            }
            NormalizedBranch::Literals(values) => {
                literals.extend(values);
            }
        }
    }
    if broad.is_empty() && literals.is_empty() {
        return Err(FallbackReason::Empty);
    }
    if literals
        .iter()
        .any(|value| broad.contains(&value.scalar_type()))
    {
        return Err(FallbackReason::Overlapping);
    }
    // All Literal branches are one semantic finite-value set. Count that
    // canonical set once, independent of whether the source wrote one
    // `Literal[1, 2]` or a flattened union of `Literal[1] | Literal[2]`.
    let normalized_branch_count = usize::from(!literals.is_empty()) + broad.len();
    if normalized_branch_count > MAX_UNION_BRANCHES {
        return Err(FallbackReason::TooManyBranches);
    }
    if literals.len() > MAX_LITERAL_VALUES {
        return Err(FallbackReason::TooManyLiteralValues);
    }

    let mut branches = Vec::new();
    if !literals.is_empty() {
        branches.push(PlannedBranch::Literals(literals.into_iter().collect()));
    }
    branches.extend(broad.into_iter().map(PlannedBranch::Broad));
    let canonical_key = canonical_key(&branches);
    Ok(Plan {
        branches,
        canonical_key,
        optional: input.optional,
    })
}

/// Parse the intentionally restricted static annotation grammar used by IR
/// consumers. It never evaluates Python expressions. Supported forms are
/// `Literal[...]`, scalar names, `|`, `Union[...]`, and qualified `typing` /
/// `typing_extensions` spellings. Optional/None is left to the caller's existing
/// option lowering.
pub(crate) fn parse_static(annotation: &str) -> Result<Plan, FallbackReason> {
    validate_structure(annotation)?;
    let normalized = parse_annotation(annotation, 0)?;
    plan(normalized)
}

/// Whether a spelling belongs to the finite scalar annotation family, even when
/// one literal value or branch is unsupported. Used only to retain an opt-in
/// fallback explanation; it never makes an unsupported spelling mappable.
#[must_use]
pub(crate) fn is_candidate_spelling(annotation: &str) -> bool {
    if validate_structure(annotation).is_err() {
        return false;
    }
    let has_family_name = annotation
        .split(|character: char| !(character == '_' || character.is_alphanumeric()))
        .any(|word| matches!(word, "Literal" | "Union" | "Optional"));
    let has_top_level_union = split_top_level(annotation, '|').is_ok_and(|parts| parts.len() > 1);
    has_family_name || has_top_level_union
}

fn parse_annotation(source: &str, depth: usize) -> Result<NormalizedAnnotation, FallbackReason> {
    if depth > MAX_ANNOTATION_DEPTH {
        return Err(FallbackReason::TooDeep);
    }
    let source = strip_outer_parens(source.trim())?;
    let union_parts = split_top_level(source, '|')?;
    if union_parts.len() > 1 {
        let mut branches = Vec::new();
        let mut optional = false;
        for part in union_parts {
            let parsed = parse_annotation(part, depth + 1)?;
            branches.extend(parsed.branches);
            optional |= parsed.optional;
        }
        return Ok(NormalizedAnnotation { branches, optional });
    }

    let (name, args) = parse_subscript(source)?;
    let unqualified = name.rsplit('.').next().unwrap_or(name);
    match unqualified {
        "str" if args.is_none() && matches!(name, "str" | "builtins.str") => {
            Ok(NormalizedAnnotation {
                branches: vec![NormalizedBranch::Broad(ScalarType::Str)],
                optional: false,
            })
        }
        "int" if args.is_none() && matches!(name, "int" | "builtins.int") => {
            Ok(NormalizedAnnotation {
                branches: vec![NormalizedBranch::Broad(ScalarType::Int)],
                optional: false,
            })
        }
        "bool" if args.is_none() && matches!(name, "bool" | "builtins.bool") => {
            Ok(NormalizedAnnotation {
                branches: vec![NormalizedBranch::Broad(ScalarType::Bool)],
                optional: false,
            })
        }
        "Literal"
            if matches!(
                name,
                "Literal" | "typing.Literal" | "typing_extensions.Literal"
            ) =>
        {
            let args = args.ok_or(FallbackReason::UnsupportedSyntax)?;
            let values = parse_subscript_arguments(args)?
                .into_iter()
                .map(parse_literal)
                .collect::<Result<Vec<_>, _>>()?;
            if values.is_empty() {
                return Err(FallbackReason::Empty);
            }
            Ok(NormalizedAnnotation {
                branches: vec![NormalizedBranch::Literals(values)],
                optional: false,
            })
        }
        "Union" if matches!(name, "Union" | "typing.Union" | "typing_extensions.Union") => {
            let args = args.ok_or(FallbackReason::UnsupportedSyntax)?;
            let mut branches = Vec::new();
            let mut optional = false;
            for part in parse_subscript_arguments(args)? {
                let parsed = parse_annotation(part, depth + 1)?;
                branches.extend(parsed.branches);
                optional |= parsed.optional;
            }
            Ok(NormalizedAnnotation { branches, optional })
        }
        "Optional"
            if matches!(
                name,
                "Optional" | "typing.Optional" | "typing_extensions.Optional"
            ) =>
        {
            let args = args.ok_or(FallbackReason::UnsupportedSyntax)?;
            let parsed = parse_annotation(args, depth + 1)?;
            let mut parsed = parsed;
            parsed.optional = true;
            Ok(parsed)
        }
        "None" | "NoneType" if matches!(name, "None" | "NoneType" | "builtins.NoneType") => {
            Ok(NormalizedAnnotation {
                branches: Vec::new(),
                optional: true,
            })
        }
        _ => Err(FallbackReason::UnsupportedScalar),
    }
}

/// A tuple-wrapped subscript such as `Literal[('red', 'blue')]` or `Union[(str, int)]`
/// is the same subscription as its unwrapped spelling in Python. Unwrap only
/// this one outer argument tuple. Nested tuple members remain unsupported scalar
/// values and continue through the ordinary literal parser.
fn parse_subscript_arguments(arguments: &str) -> Result<Vec<&str>, FallbackReason> {
    let parts = split_top_level(arguments, ',')?;
    if parts.len() != 1 {
        return Ok(parts);
    }

    let only = parts[0].trim();
    if !only.starts_with('(') || !only.ends_with(')') {
        return Ok(parts);
    }
    if arguments.trim_end().ends_with(',') {
        return Ok(parts);
    }

    let tuple_items = &only[1..only.len() - 1];
    let items = split_top_level(tuple_items, ',')?;
    if items.len() > 1 || tuple_items.trim_end().ends_with(',') {
        return Ok(items);
    }
    Ok(parts)
}

fn parse_subscript(source: &str) -> Result<(&str, Option<&str>), FallbackReason> {
    let Some(open) = source.find('[') else {
        if source.contains(']') {
            return Err(FallbackReason::UnsupportedSyntax);
        }
        return Ok((source.trim(), None));
    };
    if !source.ends_with(']') || source[..open].trim().is_empty() {
        return Err(FallbackReason::UnsupportedSyntax);
    }
    let name = source[..open].trim();
    let inner = &source[open + 1..source.len() - 1];
    split_top_level(inner, '\0')?;
    Ok((name, Some(inner)))
}

fn parse_literal(source: &str) -> Result<ScalarValue, FallbackReason> {
    let source = source.trim();
    if source.is_empty() {
        return Err(FallbackReason::UnsupportedSyntax);
    }
    match source {
        "True" => return Ok(ScalarValue::Bool(true)),
        "False" => return Ok(ScalarValue::Bool(false)),
        _ => {}
    }
    if source.starts_with('\'') || source.starts_with('"') {
        return parse_python_string(source).map(ScalarValue::Str);
    }
    parse_python_integer(source).map(ScalarValue::Int)
}

fn parse_python_integer(source: &str) -> Result<i64, FallbackReason> {
    let (negative, unsigned) = if let Some(value) = source.strip_prefix('-') {
        (true, value)
    } else if let Some(value) = source.strip_prefix('+') {
        (false, value)
    } else {
        (false, source)
    };
    let (radix, digits, prefix_underscore_allowed) = if let Some(value) = unsigned
        .strip_prefix("0x")
        .or_else(|| unsigned.strip_prefix("0X"))
    {
        (16, value, true)
    } else if let Some(value) = unsigned
        .strip_prefix("0o")
        .or_else(|| unsigned.strip_prefix("0O"))
    {
        (8, value, true)
    } else if let Some(value) = unsigned
        .strip_prefix("0b")
        .or_else(|| unsigned.strip_prefix("0B"))
    {
        (2, value, true)
    } else {
        (10, unsigned, false)
    };
    let digits = if prefix_underscore_allowed {
        digits.strip_prefix('_').unwrap_or(digits)
    } else {
        digits
    };
    let normalized_digits = digits.replace('_', "");
    if digits.is_empty()
        || digits.starts_with('_')
        || digits.ends_with('_')
        || digits.contains("__")
        || (radix == 10
            && normalized_digits.len() > 1
            && normalized_digits.starts_with('0')
            && !normalized_digits.chars().all(|character| character == '0'))
        || !digits
            .chars()
            .all(|character| character == '_' || character.is_digit(radix))
    {
        return Err(FallbackReason::UnsupportedSyntax);
    }
    let magnitude = u64::from_str_radix(&normalized_digits, radix)
        .map_err(|_| FallbackReason::UnsupportedScalar)?;
    if negative {
        if magnitude == (i64::MAX as u64) + 1 {
            Ok(i64::MIN)
        } else {
            i64::try_from(magnitude)
                .map(|value| -value)
                .map_err(|_| FallbackReason::UnsupportedScalar)
        }
    } else {
        i64::try_from(magnitude).map_err(|_| FallbackReason::UnsupportedScalar)
    }
}

/// Decode Python's non-raw string subset without asking Rust to interpret Python
/// syntax. Single-quoted strings reject bare quotes and line breaks; triple-quoted
/// strings may contain both. Unknown escapes and malformed Unicode escapes are
/// rejected rather than silently changing the declared value.
fn parse_python_string(source: &str) -> Result<String, FallbackReason> {
    let width = crate::lexical::quote_width(source, 0).ok_or(FallbackReason::UnsupportedSyntax)?;
    if crate::lexical::quoted_span(source, 0) != Some((source.len(), true))
        || source.len() < 2 * width
    {
        return Err(FallbackReason::UnsupportedSyntax);
    }
    let triple = width == 3;
    let quote = source.as_bytes()[0];
    let body = &source[width..source.len() - width];
    let mut chars = body.chars().peekable();
    let mut result = String::new();
    while let Some(character) = chars.next() {
        if character != '\\' {
            if !triple && (character == quote as char || character == '\n' || character == '\r') {
                return Err(FallbackReason::UnsupportedSyntax);
            }
            result.push(character);
            continue;
        }
        let escaped = chars.next().ok_or(FallbackReason::UnsupportedSyntax)?;
        match escaped {
            '\\' => result.push('\\'),
            '\'' => result.push('\''),
            '"' => result.push('"'),
            'a' => result.push('\u{7}'),
            'b' => result.push('\u{8}'),
            'f' => result.push('\u{c}'),
            'n' => result.push('\n'),
            'r' => result.push('\r'),
            't' => result.push('\t'),
            'v' => result.push('\u{b}'),
            'x' => result.push(parse_hex_escape(&mut chars, 2)?),
            'u' => result.push(parse_hex_escape(&mut chars, 4)?),
            'U' => result.push(parse_hex_escape(&mut chars, 8)?),
            '0'..='7' => {
                let mut digits = String::from(escaped);
                for _ in 0..2 {
                    if let Some(digit) = chars.next_if(|next| matches!(next, '0'..='7')) {
                        digits.push(digit);
                    } else {
                        break;
                    }
                }
                let value = u32::from_str_radix(&digits, 8)
                    .map_err(|_| FallbackReason::UnsupportedSyntax)?;
                result.push(char::from_u32(value).ok_or(FallbackReason::UnsupportedSyntax)?);
            }
            _ => return Err(FallbackReason::UnsupportedSyntax),
        }
    }
    Ok(result)
}

fn parse_hex_escape(
    chars: &mut Peekable<Chars<'_>>,
    digits: usize,
) -> Result<char, FallbackReason> {
    let mut value = 0u32;
    for _ in 0..digits {
        let character = chars.next().ok_or(FallbackReason::UnsupportedSyntax)?;
        let digit = character
            .to_digit(16)
            .ok_or(FallbackReason::UnsupportedSyntax)?;
        value = (value << 4) | digit;
    }
    char::from_u32(value).ok_or(FallbackReason::UnsupportedSyntax)
}

/// Reject malformed or adversarially nested delimiters before any recursive
/// parsing or repeated outer-parenthesis scans begin.
fn validate_structure(source: &str) -> Result<(), FallbackReason> {
    let mut delimiters = Vec::new();
    let mut characters = crate::lexical::unquoted_chars(source);
    for (_, character) in characters.by_ref() {
        match character {
            '[' | '(' => {
                delimiters.push(character);
                if delimiters.len() > MAX_ANNOTATION_DEPTH {
                    return Err(FallbackReason::TooDeep);
                }
            }
            ']' | ')' => {
                let expected_open = if character == ']' { '[' } else { '(' };
                if delimiters.pop() != Some(expected_open) {
                    return Err(FallbackReason::UnsupportedSyntax);
                }
            }
            _ => {}
        }
    }
    if characters.unterminated() || !delimiters.is_empty() {
        return Err(FallbackReason::UnsupportedSyntax);
    }
    Ok(())
}

fn split_top_level(source: &str, separator: char) -> Result<Vec<&str>, FallbackReason> {
    let mut output = Vec::new();
    let mut delimiters = Vec::new();
    let mut start = 0usize;
    let mut characters = crate::lexical::unquoted_chars(source);
    for (index, character) in characters.by_ref() {
        match character {
            '[' | '(' => {
                delimiters.push(character);
                if delimiters.len() > MAX_ANNOTATION_DEPTH {
                    return Err(FallbackReason::TooDeep);
                }
            }
            ']' | ')' => {
                let expected_open = if character == ']' { '[' } else { '(' };
                if delimiters.pop() != Some(expected_open) {
                    return Err(FallbackReason::UnsupportedSyntax);
                }
            }
            value if value == separator && delimiters.is_empty() => {
                output.push(source[start..index].trim());
                start = index + character.len_utf8();
            }
            _ => {}
        }
    }
    if characters.unterminated() || !delimiters.is_empty() {
        return Err(FallbackReason::UnsupportedSyntax);
    }
    output.push(source[start..].trim());
    if output.iter().any(|part| part.is_empty())
        && !(separator == ',' && output.last() == Some(&""))
    {
        return Err(FallbackReason::UnsupportedSyntax);
    }
    if separator == ',' && output.last() == Some(&"") {
        output.pop();
    }
    Ok(output)
}

fn strip_outer_parens(mut source: &str) -> Result<&str, FallbackReason> {
    loop {
        if !source.starts_with('(') || !source.ends_with(')') {
            return Ok(source);
        }
        let parts = split_top_level(&source[1..source.len() - 1], '\0')?;
        if parts.len() != 1 {
            return Ok(source);
        }
        source = source[1..source.len() - 1].trim();
    }
}

fn canonical_key(branches: &[PlannedBranch]) -> String {
    use std::fmt::Write as _;

    let mut key = String::from("literal-union;");
    for branch in branches {
        match branch {
            PlannedBranch::Broad(scalar) => key.push_str(match scalar {
                ScalarType::Bool => "broad:bool;",
                ScalarType::Int => "broad:int;",
                ScalarType::Str => "broad:str;",
            }),
            PlannedBranch::Literals(values) => {
                key.push_str("literal:");
                for value in values {
                    match value {
                        ScalarValue::Bool(value) => {
                            key.push_str(if *value { "b1;" } else { "b0;" });
                        }
                        ScalarValue::Int(value) => {
                            write!(key, "i{value};").expect("writing to a String cannot fail");
                        }
                        ScalarValue::Str(value) => {
                            write!(key, "s{}:{value};", value.len())
                                .expect("writing to a String cannot fail");
                        }
                    }
                }
                key.push(';');
            }
        }
    }
    key
}

fn literal_parts(value: &ScalarValue) -> (TokenStream, TokenStream, TokenStream) {
    match value {
        ScalarValue::Bool(value) => (
            quote!(::core::primitive::bool),
            quote!(#value),
            quote!(::pyo3::types::PyBool),
        ),
        ScalarValue::Int(value) => (
            quote!(::core::primitive::i64),
            quote!(#value),
            quote!(::pyo3::types::PyInt),
        ),
        ScalarValue::Str(value) => (
            quote!(::std::string::String),
            quote!(#value),
            quote!(::pyo3::types::PyString),
        ),
    }
}

fn broad_parts(scalar: ScalarType) -> (Ident, TokenStream, TokenStream) {
    match scalar {
        ScalarType::Bool => (
            format_ident!("Bool"),
            quote!(::core::primitive::bool),
            quote!(::pyo3::types::PyBool),
        ),
        ScalarType::Int => (
            format_ident!("Int"),
            quote!(::core::primitive::i64),
            quote!(::pyo3::types::PyInt),
        ),
        ScalarType::Str => (
            format_ident!("Str"),
            quote!(::std::string::String),
            quote!(::pyo3::types::PyString),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proc_macro2::Span;

    #[test]
    fn triple_quoted_values_keep_internal_quotes_and_escapes() {
        assert_eq!(
            parse_python_string(r#""""a "Color" b""""#).unwrap(),
            r#"a "Color" b"#
        );
        assert_eq!(parse_python_string(r"'''it's\tx'''").unwrap(), "it's\tx");
        assert_eq!(
            parse_python_string("'''two\nlines'''").unwrap(),
            "two\nlines"
        );
        assert!(parse_python_string("'it's'").is_err());
        assert!(parse_python_string("'two\nlines'").is_err());
        assert!(parse_python_string("'''open'").is_err());

        let parsed = parse_static(r#"Literal["""a "Color" b""", '''it's''']"#).unwrap();
        let values = format!("{parsed:?}");
        assert!(
            values.contains(r#"a \"Color\" b"#) && values.contains("it's"),
            "{values}"
        );
    }

    #[test]
    fn canonicalizes_branch_order_and_duplicate_values() {
        let first = parse_static("Literal[1, True, 1] | str").unwrap();
        let second = parse_static("str | Literal[True, 1]").unwrap();
        assert_eq!(first, second);
        assert_eq!(first.branches.len(), 2);
        assert_eq!(first.canonical_key, second.canonical_key);
    }

    #[test]
    fn canonicalizes_python_38_future_annotation_argument_tuples() {
        let regular_literal = parse_static("Literal['red', 'blue']").unwrap();
        let future_literal = parse_static("Literal[('red', 'blue')]").unwrap();
        assert_eq!(future_literal, regular_literal);

        let regular_union = parse_static("Union[str, int]").unwrap();
        let future_union = parse_static("Union[(str, int)]").unwrap();
        assert_eq!(future_union, regular_union);
    }

    #[test]
    fn python_38_argument_tuple_respects_outer_trailing_separator() {
        let single_literal = parse_static("Literal['red']").unwrap();
        assert_eq!(parse_static("Literal[('red',)]").unwrap(), single_literal);

        let single_union = parse_static("Union[str]").unwrap();
        assert_eq!(parse_static("Union[(str,)]").unwrap(), single_union);

        assert_eq!(
            parse_static("Literal[('red', 'blue'),]"),
            Err(FallbackReason::UnsupportedSyntax)
        );
        assert_eq!(
            parse_static("Literal[('red',),]"),
            Err(FallbackReason::UnsupportedSyntax)
        );
    }

    #[test]
    fn future_argument_tuple_unwrap_does_not_flatten_nested_literal_values() {
        assert_eq!(
            parse_static("Literal[(('a', 'b'),)]"),
            Err(FallbackReason::UnsupportedSyntax)
        );
        assert_eq!(
            parse_static("Literal[('a', 'b'), 'c']"),
            Err(FallbackReason::UnsupportedSyntax)
        );
    }

    #[test]
    fn keeps_python_bool_and_integer_values_distinct() {
        let plan = parse_static("Literal[True, 1]").unwrap();
        assert_eq!(
            plan.branches,
            [PlannedBranch::Literals(vec![
                ScalarValue::Bool(true),
                ScalarValue::Int(1),
            ])]
        );
    }

    #[test]
    fn accepts_python_integer_bases_inside_signed_64_bit_range() {
        let plan = parse_static("Literal[-0x8000000000000000, 0b101, 0o10]").unwrap();
        assert_eq!(
            plan.branches,
            [PlannedBranch::Literals(vec![
                ScalarValue::Int(i64::MIN),
                ScalarValue::Int(5),
                ScalarValue::Int(8),
            ])]
        );
        assert_eq!(
            parse_static("Literal[0x8000000000000000]"),
            Err(FallbackReason::UnsupportedScalar)
        );
        assert_eq!(
            parse_static("Literal[01]"),
            Err(FallbackReason::UnsupportedSyntax)
        );
    }

    #[test]
    fn accepts_zero_only_decimal_integer_spellings() {
        let zero = parse_static("Literal[0]").unwrap();
        for annotation in [
            "Literal[0_0]",
            "Literal[00]",
            "Literal[-0_0]",
            "Literal[+0_0]",
            "Literal[0_0_0]",
        ] {
            assert_eq!(parse_static(annotation).unwrap(), zero, "{annotation}");
        }
        for annotation in ["Literal[01]", "Literal[0_1]", "Literal[0_0_1]"] {
            assert_eq!(
                parse_static(annotation),
                Err(FallbackReason::UnsupportedSyntax),
                "{annotation}"
            );
        }
    }

    #[test]
    fn rejects_overlapping_literal_and_broad_type() {
        assert_eq!(
            parse_static("Literal[1] | int"),
            Err(FallbackReason::Overlapping)
        );
        assert_eq!(
            parse_static("Literal[True] | bool"),
            Err(FallbackReason::Overlapping)
        );
        assert!(parse_static("Literal[True] | int").is_ok());
    }

    #[test]
    fn handles_python_unicode_and_hex_escapes_without_rust_parsing() {
        let plan = parse_static(r#"Literal['caf\u00e9', "\U0001f642", '\x41']"#).unwrap();
        assert_eq!(
            plan.branches,
            [PlannedBranch::Literals(vec![
                ScalarValue::Str("A".into()),
                ScalarValue::Str("café".into()),
                ScalarValue::Str("🙂".into()),
            ])]
        );
        assert_eq!(
            parse_static(r"Literal['\q']"),
            Err(FallbackReason::UnsupportedSyntax)
        );
    }

    #[test]
    fn canonicalizes_flattened_literal_branches_and_caps_distinct_values() {
        let split = parse_static(
            "Literal[1] | Literal[2] | Literal[3] | Literal[4] | Literal[5] | Literal[6] | Literal[7] | Literal[8] | Literal[9]",
        )
        .unwrap();
        let grouped = parse_static("Literal[1, 2, 3, 4, 5, 6, 7, 8, 9]").unwrap();
        assert_eq!(split, grouped);
        let values = (0..33)
            .map(|value| value.to_string())
            .collect::<Vec<_>>()
            .join(",");
        let exact_limit = (0..MAX_LITERAL_VALUES)
            .map(|value| value.to_string())
            .collect::<Vec<_>>()
            .join(",");
        assert!(parse_static(&format!("Literal[{exact_limit}]")).is_ok());
        assert_eq!(
            parse_static(&format!("Literal[{values}]")),
            Err(FallbackReason::TooManyLiteralValues)
        );
        let duplicates = vec!["1"; 40].join(",");
        assert!(parse_static(&format!("Literal[{duplicates}]")).is_ok());
    }

    #[test]
    fn rejects_deep_nesting_and_mismatched_delimiters_before_recursion() {
        let deeply_optional = format!("{}int{}", "Optional[".repeat(10_000), "]".repeat(10_000));
        assert_eq!(parse_static(&deeply_optional), Err(FallbackReason::TooDeep));

        let deeply_parenthesized = format!("{}int{}", "(".repeat(10_000), ")".repeat(10_000));
        assert_eq!(
            parse_static(&deeply_parenthesized),
            Err(FallbackReason::TooDeep)
        );
        assert_eq!(
            parse_static("Literal[(1]"),
            Err(FallbackReason::UnsupportedSyntax)
        );
        assert_eq!(
            parse_static("Literal[1) | int"),
            Err(FallbackReason::UnsupportedSyntax)
        );
    }

    #[test]
    fn emits_stable_variant_names_and_exact_type_guards() {
        let plan = parse_static("Literal[True, 1, 'x'] | int").unwrap_err();
        assert_eq!(plan, FallbackReason::Overlapping);
        let plan = parse_static("Literal[True, 1, 'x']").unwrap();
        let emitted = plan
            .emit(&Ident::new("Choice", Span::call_site()))
            .to_string();
        assert!(emitted.contains("Literal0"));
        assert!(emitted.contains("Literal1"));
        assert!(emitted.contains("Literal2"));
        assert!(emitted.contains("is_exact_instance_of"));
        assert!(emitted.contains("FromPyObject"));
        assert!(emitted.contains("IntoPyObject"));
    }

    #[test]
    fn reports_optional_syntax_for_existing_option_layer() {
        let optional = parse_static("typing.Optional[Literal[1]]").unwrap();
        assert!(optional.is_optional());
        assert_eq!(
            optional.branches,
            [PlannedBranch::Literals(vec![ScalarValue::Int(1)])]
        );

        let union = parse_static("Literal[1] | None").unwrap();
        assert!(union.is_optional());
        assert_eq!(union.canonical_key(), optional.canonical_key());
    }

    #[test]
    fn handles_qualified_alias_spellings_and_nested_optionals() {
        let alias = parse_static("typing_extensions.Union[typing.Literal['x'], bool]").unwrap();
        let nested = parse_static("Optional[Optional[Literal['x']]]").unwrap();
        assert!(nested.is_optional());
        assert_eq!(
            alias.branches,
            [
                PlannedBranch::Literals(vec![ScalarValue::Str("x".into())]),
                PlannedBranch::Broad(ScalarType::Bool),
            ]
        );
        assert!(parse_static("builtins.int | builtins.str").is_ok());
        assert_eq!(
            parse_static("shadow.int"),
            Err(FallbackReason::UnsupportedScalar)
        );
        assert_eq!(
            parse_static("shadow.Literal[1]"),
            Err(FallbackReason::UnsupportedScalar)
        );
    }
}
