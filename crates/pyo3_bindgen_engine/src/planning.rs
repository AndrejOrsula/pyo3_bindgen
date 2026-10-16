//! Private normalized-domain atoms shared by syntax planning and type lowering.
//!
//! This module owns the immutable name, path, annotation, and local-type values that cross
//! between the syntax and typing phases.  Python acquisition and token-producing operations
//! remain in their existing phase modules; this owner contains only the shared domain state
//! and the local lookup/planning invariants.

use itertools::Itertools;
use rustc_hash::FxHashMap as HashMap;
use std::{cell::RefCell, collections::BTreeSet, rc::Rc};

#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, serde::Serialize)]
pub(crate) struct Ident {
    /// The Rust-side spelling: a valid Rust identifier (a `r#`-escaped raw
    /// identifier if the Python name collides with a Rust keyword) used for the
    /// actual generated token / binding name.
    rs: String,
    /// Overrides the Python-facing spelling (`as_py()`/`Display`) independently of
    /// `rs`, for the rare case where the two must diverge by more than a
    /// `r#` prefix -- e.g. a real Python parameter literally named `_` whose Rust
    /// binding must become a distinct synthetic identifier (`_arg0`) while calls
    /// back into Python must still use the real name `_`. `None` means `as_py()`
    /// is derived from `rs` as usual (the ordinary `r#`-prefix-stripping case).
    py_override: Option<String>,
}

impl Ident {
    pub(crate) fn from_rs(value: &str) -> Self {
        debug_assert_ne!((value).len(), 0);
        Self {
            rs: value.to_owned(),
            py_override: None,
        }
    }

    pub(crate) fn from_py(value: &str) -> Self {
        debug_assert_ne!((value).len(), 0);
        let rs = Self::py_to_rs(value);
        let py_override = (Self::rs_as_py(&rs) != value).then(|| value.to_owned());
        Self { rs, py_override }
    }

    pub(crate) fn try_from_py(
        value: &str,
        empty_error: impl FnOnce() -> String,
    ) -> crate::Result<Self> {
        if value.is_empty() {
            Err(crate::PyBindgenError::CodegenError(empty_error()))
        } else {
            Ok(Self::from_py(value))
        }
    }

    /// Construct an identifier whose Rust-side spelling (`as_rs()`) and Python-side spelling
    /// (`as_py()`) are independent strings, unlike the ordinary `r#`-prefix divergence.
    pub(crate) fn with_rs_override(py_name: &str, rs_name: &str) -> Self {
        debug_assert_ne!((py_name).len(), 0);
        debug_assert_ne!((rs_name).len(), 0);
        Self {
            rs: rs_name.to_owned(),
            py_override: Some(py_name.to_owned()),
        }
    }

    pub(crate) fn into_rs(self) -> String {
        self.rs
    }

    pub(crate) fn as_rs(&self) -> &str {
        &self.rs
    }

    pub(crate) fn as_py(&self) -> &str {
        self.py_override
            .as_deref()
            .unwrap_or_else(|| Self::rs_as_py(&self.rs))
    }

    fn rs_as_py(value: &str) -> &str {
        value.strip_prefix("r#").unwrap_or(value)
    }

    fn py_to_rs(value: &str) -> String {
        // Fast path: a plain ASCII identifier that is neither a Rust keyword nor the
        // reserved wildcard `_` is accepted verbatim by `syn`, so decide it directly and
        // skip the comparatively costly `syn::parse_str` token parse.
        if is_plain_ascii_ident(value) {
            return if value == "_" || is_rust_keyword(value) {
                format!("r#{value}")
            } else {
                value.to_owned()
            };
        }
        if syn::parse_str::<syn::Ident>(value).is_ok() {
            value.to_owned()
        } else {
            format!("r#{value}")
        }
    }

    /// Build the `syn::Ident` this identifier denotes without running the tokenizer.
    ///
    /// `None` means the spelling is not one `syn::parse_str::<syn::Ident>` accepts (a
    /// keyword, `_`, or a non-ASCII spelling), so the caller must fall back to the parser
    /// and keep the existing error behaviour. Spans are irrelevant here: every consumer
    /// renders these idents, and rendering ignores span provenance.
    fn syn_ident_fast(&self) -> Option<syn::Ident> {
        let span = proc_macro2::Span::call_site();
        match self.rs.strip_prefix("r#") {
            Some(rest) => (is_plain_ascii_ident(rest)
                && !matches!(rest, "_" | "crate" | "self" | "Self" | "super"))
            .then(|| syn::Ident::new_raw(rest, span)),
            None => {
                (self.rs != "_" && is_plain_ascii_ident(&self.rs) && !is_rust_keyword(&self.rs))
                    .then(|| syn::Ident::new(&self.rs, span))
            }
        }
    }

    /// Build this identifier as one `syn` path segment without running the tokenizer.
    ///
    /// Only valid when [`Self::is_syn_parseable_segment`] holds, which is exactly the set
    /// `proc_macro2::Ident` accepts for the chosen (raw or plain) form. Unlike
    /// [`Self::syn_ident_fast`] a bare keyword is legal here, because `self`, `Self`,
    /// `crate`, and `super` are ordinary path segments.
    fn syn_segment_ident(&self) -> syn::Ident {
        let span = proc_macro2::Span::call_site();
        match self.rs.strip_prefix("r#") {
            Some(rest) => syn::Ident::new_raw(rest, span),
            None => syn::Ident::new(&self.rs, span),
        }
    }

    /// Whether this identifier's Rust spelling is guaranteed to parse as one `syn` path
    /// segment.  A `false` result is conservative and requires the caller to parse eagerly.
    pub(crate) fn is_syn_parseable_segment(&self) -> bool {
        match self.rs.strip_prefix("r#") {
            Some(rest) => {
                is_plain_ascii_ident(rest)
                    && !matches!(rest, "_" | "crate" | "self" | "Self" | "super")
            }
            None => {
                self.rs != "_"
                    && is_plain_ascii_ident(&self.rs)
                    && (!is_rust_keyword(&self.rs)
                        || matches!(self.rs.as_str(), "super" | "self" | "Self" | "crate"))
            }
        }
    }
}

fn is_plain_ascii_ident(value: &str) -> bool {
    let mut chars = value.chars();
    match chars.next() {
        Some(first) if first == '_' || first.is_ascii_alphabetic() => {}
        _ => return false,
    }
    chars.all(|c| c == '_' || c.is_ascii_alphanumeric())
}

fn is_rust_keyword(value: &str) -> bool {
    matches!(
        value,
        "as" | "break"
            | "const"
            | "continue"
            | "crate"
            | "dyn"
            | "else"
            | "enum"
            | "extern"
            | "false"
            | "fn"
            | "for"
            | "if"
            | "impl"
            | "in"
            | "let"
            | "loop"
            | "match"
            | "mod"
            | "move"
            | "mut"
            | "pub"
            | "ref"
            | "return"
            | "self"
            | "Self"
            | "static"
            | "struct"
            | "super"
            | "trait"
            | "true"
            | "type"
            | "unsafe"
            | "use"
            | "where"
            | "while"
            | "async"
            | "await"
            | "abstract"
            | "become"
            | "box"
            | "do"
            | "final"
            | "macro"
            | "override"
            | "priv"
            | "typeof"
            | "unsized"
            | "virtual"
            | "yield"
            | "try"
            | "gen"
    )
}

impl TryFrom<Ident> for syn::Ident {
    type Error = syn::Error;

    fn try_from(value: Ident) -> Result<Self, Self::Error> {
        match value.syn_ident_fast() {
            Some(ident) => Ok(ident),
            None => syn::parse_str::<syn::Ident>(&value.into_rs()),
        }
    }
}

impl TryFrom<&Ident> for syn::Ident {
    type Error = syn::Error;

    fn try_from(value: &Ident) -> Result<Self, Self::Error> {
        match value.syn_ident_fast() {
            Some(ident) => Ok(ident),
            None => syn::parse_str::<syn::Ident>(value.as_rs()),
        }
    }
}

impl std::ops::Deref for Ident {
    type Target = str;

    fn deref(&self) -> &Self::Target {
        &self.rs
    }
}

impl std::fmt::Display for Ident {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        write!(f, "{}", self.as_py())
    }
}

#[derive(Debug, Default, Clone, PartialEq, Eq, Hash, serde::Serialize)]
pub(crate) struct Path {
    pub(crate) leading_colon: bool,
    segments: Vec<Ident>,
}

impl Path {
    pub(crate) fn from_rs(value: &str) -> Self {
        if value.is_empty() {
            return Self::default();
        }
        debug_assert!(!value.contains('.'), "Invalid Rust path: {value}");
        Self {
            leading_colon: value.starts_with("::"),
            segments: value
                .split("::")
                .filter(|s| !s.is_empty())
                .map(Ident::from_rs)
                .collect(),
        }
    }

    pub(crate) fn from_py(value: &str) -> Self {
        if value.is_empty() {
            return Self::default();
        }
        debug_assert!(!value.contains("::"), "Invalid Python path: {value}");
        Self {
            leading_colon: false,
            segments: std::iter::repeat_n(
                Ident::from_rs("super"),
                value.chars().take_while(|&c| c == '.').count(),
            )
            .chain(
                value
                    .split('.')
                    .filter(|s| !s.is_empty())
                    .map(Ident::from_py),
            )
            .collect_vec(),
        }
    }

    pub(crate) fn from_live_module(value: &str) -> crate::Result<Self> {
        if let Some(offset) = value.find('\0') {
            return Err(crate::PyBindgenError::CodegenError(format!(
                "Python module name contains a NUL byte at offset {offset}"
            )));
        }
        if value.contains("::") || value.split('.').any(str::is_empty) {
            return Err(crate::PyBindgenError::CodegenError(format!(
                "invalid live module path '{value}'"
            )));
        }
        let path = Self::from_py(value);
        if path.is_empty() || path.to_py() != value {
            Err(crate::PyBindgenError::CodegenError(format!(
                "invalid live module path '{value}'"
            )))
        } else {
            Ok(path)
        }
    }

    /// Optional object metadata may be absent, but a present path must be canonical.
    pub(crate) fn from_live_metadata(value: &str) -> crate::Result<Self> {
        if value.is_empty() {
            Ok(Self::default())
        } else {
            Self::from_live_module(value)
        }
    }

    pub(crate) fn into_rs(self) -> String {
        std::iter::repeat_n(String::new(), usize::from(self.leading_colon))
            .chain(self.segments.into_iter().map(Ident::into_rs))
            .collect_vec()
            .join("::")
    }

    pub(crate) fn to_rs(&self) -> String {
        std::iter::repeat_n("", usize::from(self.leading_colon))
            .chain(self.segments.iter().map(Ident::as_rs))
            .collect_vec()
            .join("::")
    }

    /// Build this path as a `syn::Path` without running the tokenizer.
    ///
    /// `None` falls back to the parser, so an unrepresentable path keeps its current
    /// error. Every accepted segment is one `proc_macro2::Ident` accepts, which
    /// [`Ident::is_syn_parseable_segment`] already guarantees is a strict subset of what
    /// `syn` parses.
    fn syn_path_fast(&self) -> Option<syn::Path> {
        if !self.is_syn_parseable() {
            return None;
        }
        let segments = self
            .segments
            .iter()
            .map(|segment| syn::PathSegment::from(segment.syn_segment_ident()))
            .collect();
        Some(syn::Path {
            leading_colon: self.leading_colon.then(<syn::Token![::]>::default),
            segments,
        })
    }

    /// Whether [`Self::to_rs`] is guaranteed to be accepted by `syn::Path` without invoking
    /// the tokenizer.  A `false` result requires the caller to parse eagerly.
    pub(crate) fn is_syn_parseable(&self) -> bool {
        !self.segments.is_empty() && self.segments.iter().all(Ident::is_syn_parseable_segment)
    }

    pub(crate) fn to_py(&self) -> String {
        self.segments
            .iter()
            .map(|ident| {
                if ident.as_rs() == "super" {
                    ""
                } else {
                    ident.as_py()
                }
            })
            .collect_vec()
            .join(".")
    }

    pub(crate) fn join(&self, other: &Path) -> Self {
        assert!(
            !other.leading_colon,
            "Leading colon is not allowed in the second path when joining"
        );
        Self {
            leading_colon: self.leading_colon,
            segments: self
                .segments
                .iter()
                .cloned()
                .chain(other.iter().cloned())
                .collect(),
        }
    }

    pub(crate) fn concat(&self, other: &Path) -> Self {
        assert!(
            !other.leading_colon,
            "Leading colon is not allowed in the second path when concatenating"
        );
        Self {
            leading_colon: self.leading_colon,
            segments: self
                .segments
                .iter()
                .chain(&other.segments)
                .cloned()
                .collect(),
        }
    }

    pub(crate) fn name(&self) -> &Ident {
        self.segments.last().unwrap()
    }

    pub(crate) fn root(&self) -> Option<Self> {
        if self.segments.is_empty() {
            None
        } else {
            Some(Self {
                leading_colon: self.leading_colon,
                segments: vec![self.segments[0].clone()],
            })
        }
    }

    pub(crate) fn parent(&self) -> Option<Self> {
        if self.segments.len() > 1 {
            Some(Self {
                leading_colon: self.leading_colon,
                segments: self.segments[..self.segments.len() - 1].to_vec(),
            })
        } else {
            None
        }
    }

    /// Define a fully qualified path from self to target.
    pub(crate) fn relative_to(&self, target: &Path, fully_unambiguous: bool) -> Self {
        if self == target {
            return if fully_unambiguous {
                Path {
                    leading_colon: false,
                    segments: vec![Ident::from_rs("super"), target.name().clone()],
                }
            } else {
                Path {
                    leading_colon: false,
                    segments: vec![Ident::from_rs("self")],
                }
            };
        }

        let common_prefix_length = self
            .segments
            .iter()
            .zip(target.segments.iter())
            .take_while(|(a, b)| a == b)
            .count();

        let mut relative_segments = if fully_unambiguous {
            match common_prefix_length {
                n if n < self.segments.len() => {
                    std::iter::repeat_n(Ident::from_rs("super"), self.segments.len() - n)
                        .chain(target.segments.iter().skip(n).cloned())
                        .collect_vec()
                }
                n if n == self.segments.len() => std::iter::once(Ident::from_rs("self"))
                    .chain(target.segments.iter().skip(n).cloned())
                    .collect_vec(),
                _ => unreachable!(),
            }
        } else {
            match common_prefix_length {
                n if n < self.segments.len() => {
                    std::iter::repeat_n(Ident::from_rs("super"), self.segments.len() - n)
                        .chain(target.segments.iter().skip(n).cloned())
                        .collect_vec()
                }
                n if n == self.segments.len() => {
                    target.segments.iter().skip(n).cloned().collect_vec()
                }
                _ => unreachable!(),
            }
        };

        if fully_unambiguous && relative_segments.last().map(Ident::as_rs) == Some("super") {
            relative_segments.extend([Ident::from_rs("super"), target.name().clone()]);
        }

        Path {
            leading_colon: false,
            segments: relative_segments,
        }
    }
}

impl From<Ident> for Path {
    fn from(ident: Ident) -> Self {
        Self {
            leading_colon: false,
            segments: vec![ident],
        }
    }
}

impl From<&[Ident]> for Path {
    fn from(segments: &[Ident]) -> Self {
        Self {
            leading_colon: false,
            segments: segments.to_owned(),
        }
    }
}

impl std::cmp::PartialOrd for Path {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl std::cmp::Ord for Path {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        (self.leading_colon, &self.segments).cmp(&(other.leading_colon, &other.segments))
    }
}

impl TryFrom<Path> for syn::Path {
    type Error = syn::Error;

    fn try_from(value: Path) -> Result<Self, Self::Error> {
        match value.syn_path_fast() {
            Some(path) => Ok(path),
            None => syn::parse_str::<syn::Path>(&value.into_rs()),
        }
    }
}

impl TryFrom<&Path> for syn::Path {
    type Error = syn::Error;

    fn try_from(value: &Path) -> Result<Self, Self::Error> {
        match value.syn_path_fast() {
            Some(path) => Ok(path),
            None => syn::parse_str::<syn::Path>(&value.to_rs()),
        }
    }
}

impl std::ops::Deref for Path {
    type Target = [Ident];

    fn deref(&self) -> &Self::Target {
        &self.segments
    }
}

impl std::ops::DerefMut for Path {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.segments
    }
}

impl std::fmt::Display for Path {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        write!(f, "{}", self.to_py())
    }
}

/// Precomputed live-interpreter import resolution consumed by token emission.
///
/// Acquisition records the longest importable module prefix for every Python object path.
/// Emission only performs this immutable lookup; it never attaches to Python or probes imports.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct ImportPrefixes {
    by_path: HashMap<Path, Path>,
}

impl ImportPrefixes {
    pub(crate) fn new(entries: impl IntoIterator<Item = (Path, Path)>) -> crate::Result<Self> {
        let mut by_path = HashMap::default();
        for (path, package) in entries {
            if path.is_empty() || package.is_empty() || !path.starts_with(&package) {
                return Err(crate::PyBindgenError::CodegenError(format!(
                    "invalid import prefix '{}' for object path '{}'",
                    package, path
                )));
            }
            if let Some(previous) = by_path.insert(path.clone(), package.clone()) {
                if previous != package {
                    return Err(crate::PyBindgenError::CodegenError(format!(
                        "conflicting import prefixes '{}' and '{}' for object path '{}'",
                        previous, package, path
                    )));
                }
            }
        }
        Ok(Self { by_path })
    }

    pub(crate) fn package_for(&self, path: &Path) -> crate::Result<&Path> {
        self.by_path.get(path).ok_or_else(|| {
            crate::PyBindgenError::CodegenError(format!(
                "normalized plan has no live import prefix for object path '{path}'"
            ))
        })
    }
}

/// Enum that maps Python types to Rust types.
#[derive(Debug, Clone, PartialEq, Eq, Hash, serde::Serialize)]
pub(crate) enum Type {
    PyAny,
    Other(String),
    Unknown,

    // Primitives
    PyBool,
    PyByteArray,
    PyBytes,
    PyFloat,
    PyInt,
    PyString,

    // Enums
    Optional(Box<Type>),
    Union(Vec<Type>),
    PyNone,

    // Collections
    Collection(Box<Type>),
    FixedArray(Box<Type>, Vec<usize>),
    PyDict {
        key_type: Box<Type>,
        value_type: Box<Type>,
    },
    PyFrozenSet(Box<Type>),
    PyList(Box<Type>),
    PySet(Box<Type>),
    PyTuple(Vec<Type>),

    // Additional types - std
    IpV4Addr,
    IpV6Addr,
    Path,
    PySlice,

    // Additional types - num-complex
    PyComplex,

    // Additional types - datetime
    #[cfg(not(Py_LIMITED_API))]
    PyDate,
    #[cfg(not(Py_LIMITED_API))]
    PyDateTime,
    PyDelta,
    #[cfg(not(Py_LIMITED_API))]
    PyTime,
    #[cfg(not(Py_LIMITED_API))]
    PyTzInfo,

    // Python-specific types
    PyCapsule,
    PyCFunction,
    #[cfg(not(Py_LIMITED_API))]
    PyCode,
    PyEllipsis,
    #[cfg(all(not(Py_LIMITED_API), not(any(PyPy, GraalPy))))]
    PyFrame,
    PyFunction {
        param_types: Vec<Type>,
        return_annotation: Box<Type>,
    },
    PyModule,
    #[cfg(not(PyPy))]
    PySuper,
    PyTraceback,
    #[allow(clippy::enum_variant_names)]
    PyType,
}

impl Type {
    /// Iteratively count type nodes and maximum annotation depth.
    pub(crate) fn resource_shape(&self) -> (usize, usize) {
        let mut nodes = 0;
        let mut max_depth = 0;
        let mut pending = vec![(self, 1usize)];
        while let Some((current, depth)) = pending.pop() {
            nodes += 1;
            max_depth = max_depth.max(depth);
            match current {
                Self::Optional(inner)
                | Self::Collection(inner)
                | Self::PyFrozenSet(inner)
                | Self::PyList(inner)
                | Self::PySet(inner) => pending.push((inner, depth + 1)),
                Self::FixedArray(inner, dimensions) => {
                    nodes += dimensions.len();
                    pending.push((inner, depth + 1));
                }
                Self::Union(types) | Self::PyTuple(types) => {
                    pending.extend(types.iter().map(|item| (item, depth + 1)));
                }
                Self::PyDict {
                    key_type,
                    value_type,
                } => {
                    pending.push((key_type, depth + 1));
                    pending.push((value_type, depth + 1));
                }
                Self::PyFunction {
                    param_types,
                    return_annotation,
                } => {
                    pending.extend(param_types.iter().map(|item| (item, depth + 1)));
                    pending.push((return_annotation, depth + 1));
                }
                _ => {}
            }
        }
        (nodes, max_depth)
    }

    pub(crate) fn mentions_collection(&self) -> bool {
        match self {
            Self::Collection(..) => true,
            Self::Optional(inner)
            | Self::PyList(inner)
            | Self::PySet(inner)
            | Self::PyFrozenSet(inner)
            | Self::FixedArray(inner, _) => inner.mentions_collection(),
            Self::Union(types) | Self::PyTuple(types) => {
                types.iter().any(Self::mentions_collection)
            }
            Self::PyDict {
                key_type,
                value_type,
            } => key_type.mentions_collection() || value_type.mentions_collection(),
            Self::PyFunction {
                param_types,
                return_annotation,
            } => {
                return_annotation.mentions_collection()
                    || param_types.iter().any(Self::mentions_collection)
            }
            _ => false,
        }
    }

    pub(crate) fn is_hashable(&self) -> bool {
        matches!(
            self,
            Self::PyBool
                | Self::PyBytes
                | Self::IpV4Addr
                | Self::IpV6Addr
                | Self::Path
                | Self::PyInt
                | Self::PyString
        )
    }
}

/// One generated lookup address and its canonical Python definition. Re-export aliases
/// retain the definition identity while carrying their existing lookup spelling/Rust path.
#[derive(Clone)]
pub(crate) struct TypeBinding {
    pub(crate) python_path: Path,
    pub(crate) definition: std::rc::Rc<Path>,
    pub(crate) rust_path: Path,
}

impl TypeBinding {
    pub(crate) fn definition(python_path: Path, rust_path: Path) -> Self {
        Self {
            definition: std::rc::Rc::new(python_path.clone()),
            python_path,
            rust_path,
        }
    }
}

/// One local Python type resolved to its internal path representation, alongside a lazily
/// materialized Rust syntax path.
#[derive(Clone)]
pub(crate) struct LocalType {
    pub(crate) path: Path,
    /// Generated support is deliberately outside the Python definition namespace.
    pub(crate) definition: Option<std::rc::Rc<Path>>,
    /// Exact generated re-export used by this Rust path, if it goes through an alias.
    pub(crate) via_export: Option<std::rc::Rc<Path>>,
    rust_path: std::cell::OnceCell<syn::Path>,
    pub(crate) is_enum: bool,
}

impl LocalType {
    /// Validate the emitted path at construction while deferring the common successful parse.
    pub(crate) fn try_from_path(
        path: Path,
        is_enum: bool,
    ) -> std::result::Result<Self, syn::Error> {
        let rust_path = if path.is_syn_parseable() {
            std::cell::OnceCell::new()
        } else {
            let parsed: syn::Path = (&path).try_into()?;
            std::cell::OnceCell::from(parsed)
        };
        Ok(Self {
            path,
            definition: None,
            via_export: None,
            rust_path,
            is_enum,
        })
    }

    pub(crate) fn with_definition(mut self, definition: std::rc::Rc<Path>) -> Self {
        self.definition = Some(definition);
        self
    }

    pub(crate) fn with_export(mut self, export: std::rc::Rc<Path>) -> Self {
        self.via_export = Some(export);
        self
    }

    pub(crate) fn rust_path(&self) -> &syn::Path {
        self.rust_path.get_or_init(|| {
            (&self.path)
                .try_into()
                .unwrap_or_else(|_| unreachable!("validated by Path::is_syn_parseable"))
        })
    }
}

/// Configuration availability of one complete source-namespace type header.
///
/// This is kept separate from whether a candidate emits a Rust path.  Selection can therefore
/// retain the original local identity when a disabled or unsupported header has to lower to a
/// dynamic handle.
#[allow(dead_code)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum KnownTypeAvailability {
    Enabled,
    Disabled,
    Unsupported,
}

/// The candidate policy applied after the original namespace lookup is frozen.
#[allow(dead_code)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SelectedTypePolicy {
    Include,
    Dynamic,
}

/// Complete source identity plus the optional emitted Rust path for one Python type lookup.
#[derive(Clone)]
pub(crate) struct KnownType {
    pub(crate) definition: Rc<Path>,
    pub(crate) via_export: Option<Rc<Path>>,
    pub(crate) is_enum: bool,
    pub(crate) emitted: Option<LocalType>,
    pub(crate) availability: KnownTypeAvailability,
}

impl KnownType {
    #[cfg(test)]
    pub(crate) fn new(
        definition: Rc<Path>,
        via_export: Option<Rc<Path>>,
        is_enum: bool,
        emitted: Option<LocalType>,
        availability: KnownTypeAvailability,
    ) -> Self {
        Self {
            definition,
            via_export,
            is_enum,
            emitted,
            availability,
        }
    }
}

/// Result of the frozen complete-namespace classification used by both lowering passes.
#[derive(Clone)]
pub(crate) enum KnownTypeResolution {
    Local(Rc<KnownType>),
    External,
    Unresolved,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct OriginalLookupKey {
    lookup_scope: Option<Path>,
    declaring_class: Option<Path>,
    spelling: String,
    base: String,
}

struct SelectionContext {
    known_local: Rc<HashMap<Path, KnownType>>,
    known_global: Rc<HashMap<Path, KnownType>>,
    policy: SelectedTypePolicy,
    retained: Rc<BTreeSet<Path>>,
    original_memo: RefCell<HashMap<OriginalLookupKey, KnownTypeResolution>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum SelectionView {
    #[default]
    Selected,
    Original,
}

#[derive(Clone, Default)]
pub(crate) struct LocalTypes {
    local_by_python_path: std::rc::Rc<HashMap<Path, LocalType>>,
    global_by_python_path: std::rc::Rc<HashMap<Path, LocalType>>,
    lookup_scope: Option<Path>,
    declaring_class: Option<Path>,
    annotation_scope: Option<std::rc::Rc<Path>>,
    /// Stable module identity used by emission caches. `scoped_to` changes annotation and lookup
    /// scope while preserving this original emitting module.
    emission_scope: Option<std::rc::Rc<Path>>,
    collection_wrapper: Option<std::rc::Rc<LocalType>>,
    nested_module_depth: usize,
    selection: Option<Rc<SelectionContext>>,
    selection_view: SelectionView,
    enum_alias_identity: bool,
    #[cfg(feature = "numpy")]
    typed_numpy: bool,
    literal_union_helpers: Option<std::rc::Rc<crate::typing::literal_union::HelperRegistry>>,
}

impl LocalTypes {
    /// Rebase module-local type references for code emitted inside a nested wrapper module.
    pub(crate) fn in_nested_module(&self, depth: usize, current_type: &Path) -> Self {
        let mut prefix = Path::default();
        for _ in 0..depth {
            prefix = prefix.concat(&Path::from_rs("super"));
        }
        let rebase = |types: &HashMap<Path, LocalType>| {
            types
                .iter()
                .map(|(python_path, local_type)| {
                    let mut local_type = local_type.clone();
                    if local_type
                        .path
                        .first()
                        .is_none_or(|segment| segment.as_rs() != "crate")
                    {
                        local_type.path = prefix.concat(&local_type.path);
                        local_type.rust_path = std::cell::OnceCell::new();
                    }
                    (python_path.clone(), local_type)
                })
                .collect::<HashMap<_, _>>()
        };
        let global_by_python_path = rebase(&self.global_by_python_path);
        let mut local_by_python_path = rebase(&self.local_by_python_path);
        let local_name = Path::from(current_type.name().clone());
        if let std::collections::hash_map::Entry::Vacant(entry) =
            local_by_python_path.entry(local_name)
        {
            if let Some(local_type) = global_by_python_path.get(current_type) {
                entry.insert(local_type.clone());
            }
        }
        let collection_wrapper = self.collection_wrapper.as_ref().map(|wrapper| {
            let mut wrapper = (**wrapper).clone();
            if wrapper
                .path
                .first()
                .is_none_or(|segment| segment.as_rs() != "crate")
            {
                wrapper.path = prefix.concat(&wrapper.path);
                wrapper.rust_path = std::cell::OnceCell::new();
            }
            std::rc::Rc::new(wrapper)
        });
        Self {
            local_by_python_path: std::rc::Rc::new(local_by_python_path),
            global_by_python_path: std::rc::Rc::new(global_by_python_path),
            collection_wrapper,
            nested_module_depth: depth,
            ..self.clone()
        }
    }

    pub(crate) fn from_maps(
        local_by_python_path: std::rc::Rc<HashMap<Path, LocalType>>,
        global_by_python_path: std::rc::Rc<HashMap<Path, LocalType>>,
        collection_wrapper: Option<std::rc::Rc<LocalType>>,
    ) -> Self {
        Self {
            local_by_python_path,
            global_by_python_path,
            lookup_scope: None,
            declaring_class: None,
            annotation_scope: None,
            emission_scope: None,
            collection_wrapper,
            nested_module_depth: 0,
            selection: None,
            selection_view: SelectionView::Selected,
            enum_alias_identity: false,
            #[cfg(feature = "numpy")]
            typed_numpy: false,
            literal_union_helpers: None,
        }
    }

    pub(crate) fn with_literal_union_helpers(
        mut self,
        registry: Option<std::rc::Rc<crate::typing::literal_union::HelperRegistry>>,
    ) -> Self {
        self.literal_union_helpers = registry;
        self
    }

    pub(crate) fn literal_union_helper(
        &self,
        plan: crate::typing::literal_union::Plan,
    ) -> Option<syn::Path> {
        self.literal_union_helpers.as_ref().map(|registry| {
            let mut path = Path::default();
            for _ in 0..self.nested_module_depth {
                path = path.concat(&Path::from_rs("super"));
            }
            path = path.concat(&Path::from_rs(&registry.ident_for(plan).to_string()));
            (&path).try_into().expect("generated helper path is valid")
        })
    }

    pub(crate) fn literal_unions_enabled(&self) -> bool {
        self.literal_union_helpers.is_some()
    }

    pub(crate) fn literal_union_helpers(
        &self,
    ) -> Vec<(syn::Ident, crate::typing::literal_union::Plan)> {
        self.literal_union_helpers
            .as_ref()
            .map_or_else(Vec::new, |registry| registry.helpers())
    }

    pub(crate) fn with_enum_alias_identity(mut self, enabled: bool) -> Self {
        self.enum_alias_identity = enabled;
        self
    }

    pub(crate) const fn enum_alias_identity(&self) -> bool {
        self.enum_alias_identity
    }

    pub(crate) fn bound_lookup_path(&self, path: &Path) -> Path {
        if let Some(scope) = &self.lookup_scope {
            let scoped = scope.concat(path);
            let owner_alias = self
                .declaring_class
                .as_ref()
                .filter(|owner| path == &Path::from(owner.name().clone()))
                .cloned();
            let owner_child = self
                .declaring_class
                .as_ref()
                .filter(|_| path.len() == 1)
                .map(|owner| owner.concat(path));
            let candidates = [
                Some(scoped.clone()),
                Some(path.clone()),
                owner_alias,
                owner_child,
            ];

            if let Some(selection) = &self.selection {
                if let Some(candidate) = candidates
                    .iter()
                    .flatten()
                    .find(|candidate| selection.known_global.contains_key(*candidate))
                {
                    return candidate.clone();
                }
            }
            if let Some(candidate) = candidates
                .iter()
                .flatten()
                .find(|candidate| self.global_by_python_path.contains_key(*candidate))
            {
                return candidate.clone();
            }
            // Preserve the historical spelling for callers without a retained lookup map.
            return scoped;
        }
        match (&self.annotation_scope, path.parent()) {
            (Some(scope), None) => scope.concat(path),
            _ => path.clone(),
        }
    }

    pub(crate) fn with_typed_numpy(self, enabled: bool) -> Self {
        #[cfg(feature = "numpy")]
        {
            let mut this = self;
            this.typed_numpy = enabled;
            this
        }
        #[cfg(not(feature = "numpy"))]
        {
            let _ = enabled;
            self
        }
    }

    #[cfg(feature = "numpy")]
    pub(crate) const fn typed_numpy(&self) -> bool {
        self.typed_numpy
    }

    #[cfg(not(feature = "numpy"))]
    pub(crate) const fn typed_numpy(&self) -> bool {
        false
    }

    /// Record this module's annotation scope without changing its local lookup rules.
    pub(crate) fn in_module(mut self, module: Path) -> Self {
        let module = std::rc::Rc::new(module);
        self.annotation_scope = Some(std::rc::Rc::clone(&module));
        self.emission_scope = Some(module);
        self
    }

    pub(crate) fn annotation_scope(&self) -> Option<std::rc::Rc<Path>> {
        self.annotation_scope.clone()
    }

    pub(crate) fn has_original_lookup_for(&self, scope: &Path) -> bool {
        self.lookup_scope.is_none() && self.annotation_scope.as_deref() == Some(scope)
    }

    /// Stable cache identity for the emitting module and its current lookup scope.
    pub(crate) fn namespace_key(&self) -> (Option<Path>, Option<Path>, Option<Path>) {
        (
            self.emission_scope.as_deref().cloned(),
            self.lookup_scope.clone(),
            self.declaring_class.clone(),
        )
    }

    /// Add complete source headers used to freeze original type identity before candidate
    /// availability is applied. The ordinary maps/get path remains unchanged when absent.
    pub(crate) fn with_selection(
        mut self,
        known_local: HashMap<Path, KnownType>,
        known_global: HashMap<Path, KnownType>,
        policy: SelectedTypePolicy,
        retained: std::rc::Rc<BTreeSet<Path>>,
    ) -> Self {
        self.selection = Some(Rc::new(SelectionContext {
            known_local: Rc::new(known_local),
            known_global: Rc::new(known_global),
            policy,
            retained,
            original_memo: RefCell::new(HashMap::default()),
        }));
        self.selection_view = SelectionView::Selected;
        self
    }

    pub(crate) fn has_selection(&self) -> bool {
        self.selection.is_some()
    }

    /// Clone this namespace view for the original lowering pass. It shares the selection context
    /// and memo, so the selected pass cannot rebind an omitted name or reclassify an external one.
    pub(crate) fn original_view(&self) -> Self {
        let mut original = self.clone_view();
        original.selection_view = SelectionView::Original;
        original
    }

    fn clone_view(&self) -> Self {
        Self {
            local_by_python_path: std::rc::Rc::clone(&self.local_by_python_path),
            global_by_python_path: std::rc::Rc::clone(&self.global_by_python_path),
            lookup_scope: self.lookup_scope.clone(),
            declaring_class: self.declaring_class.clone(),
            annotation_scope: self.annotation_scope.clone(),
            emission_scope: self.emission_scope.clone(),
            collection_wrapper: self.collection_wrapper.clone(),
            nested_module_depth: self.nested_module_depth,
            selection: self.selection.clone(),
            selection_view: self.selection_view,
            enum_alias_identity: self.enum_alias_identity,
            #[cfg(feature = "numpy")]
            typed_numpy: self.typed_numpy,
            literal_union_helpers: self.literal_union_helpers.clone(),
        }
    }

    pub(crate) fn get(&self, path: &Path) -> Option<&LocalType> {
        if let Some(scope) = &self.lookup_scope {
            let scoped_path = scope.concat(path);
            self.global_by_python_path
                .get(&scoped_path)
                .or_else(|| self.global_by_python_path.get(path))
                .or_else(|| {
                    self.declaring_class
                        .as_ref()
                        .filter(|owner| path == &Path::from(owner.name().clone()))
                        .and_then(|owner| self.global_by_python_path.get(owner))
                })
                .or_else(|| {
                    self.declaring_class
                        .as_ref()
                        .filter(|_| path.len() == 1)
                        .and_then(|owner| self.global_by_python_path.get(&owner.concat(path)))
                })
        } else {
            self.local_by_python_path
                .get(path)
                .or_else(|| self.global_by_python_path.get(path))
                .or_else(|| {
                    self.declaring_class
                        .as_ref()
                        .filter(|owner| path == &Path::from(owner.name().clone()))
                        .and_then(|owner| self.global_by_python_path.get(owner))
                })
                .or_else(|| {
                    self.declaring_class
                        .as_ref()
                        .filter(|_| path.len() == 1)
                        .and_then(|owner| self.global_by_python_path.get(&owner.concat(path)))
                })
        }
    }

    pub(crate) fn collection_wrapper(&self) -> Option<&LocalType> {
        self.collection_wrapper.as_deref()
    }

    /// Freeze the complete original lookup classification for one annotation spelling. The
    /// cache is shared by `original_view` and the selected view across recursive/container
    /// lowering and later passes on the same namespace context.
    pub(crate) fn classify_original(
        &self,
        path: &Path,
        spelling: &str,
        base: &str,
        external: impl FnOnce() -> bool,
    ) -> Option<KnownTypeResolution> {
        let selection = self.selection.as_ref()?;
        let key = OriginalLookupKey {
            lookup_scope: self.lookup_scope.clone(),
            declaring_class: self.declaring_class.clone(),
            spelling: spelling.to_owned(),
            base: base.to_owned(),
        };
        if let Some(classification) = selection.original_memo.borrow().get(&key) {
            return Some(classification.clone());
        }
        let classification = if let Some(scope) = &self.lookup_scope {
            selection
                .known_global
                .get(&scope.concat(path))
                .or_else(|| selection.known_global.get(path))
                .or_else(|| {
                    self.declaring_class
                        .as_ref()
                        .filter(|owner| path == &Path::from(owner.name().clone()))
                        .and_then(|owner| selection.known_global.get(owner))
                })
                .or_else(|| {
                    self.declaring_class
                        .as_ref()
                        .filter(|_| path.len() == 1)
                        .and_then(|owner| selection.known_global.get(&owner.concat(path)))
                })
                .map(|known| KnownTypeResolution::Local(Rc::new(known.clone())))
        } else {
            selection
                .known_local
                .get(path)
                .or_else(|| selection.known_global.get(path))
                .or_else(|| {
                    self.declaring_class
                        .as_ref()
                        .filter(|owner| path == &Path::from(owner.name().clone()))
                        .and_then(|owner| selection.known_global.get(owner))
                })
                .or_else(|| {
                    self.declaring_class
                        .as_ref()
                        .filter(|_| path.len() == 1)
                        .and_then(|owner| selection.known_global.get(&owner.concat(path)))
                })
                .map(|known| KnownTypeResolution::Local(Rc::new(known.clone())))
        }
        .unwrap_or_else(|| {
            // External adapters are part of the frozen classification too. The caller supplies
            // the feature-specific result while the complete local maps remain owned here.
            if external() {
                KnownTypeResolution::External
            } else {
                KnownTypeResolution::Unresolved
            }
        });
        selection
            .original_memo
            .borrow_mut()
            .insert(key, classification.clone());
        Some(classification)
    }

    pub(crate) fn selected_local<'a>(&self, known: &'a KnownType) -> Option<&'a LocalType> {
        let selection = self.selection.as_ref()?;
        match self.selection_view {
            SelectionView::Original => known.emitted.as_ref(),
            SelectionView::Selected => {
                let enabled = known.availability == KnownTypeAvailability::Enabled;
                let retained = selection.policy == SelectedTypePolicy::Include
                    || selection.retained.contains(known.definition.as_ref());
                if enabled && retained {
                    known.emitted.as_ref()
                } else {
                    None
                }
            }
        }
    }

    /// Return a selected type path finalized for the current Rust emission module.
    /// `KnownType` records are planned at the real Python module scope, while nested
    /// class members are emitted below companion namespaces. Keep the source identity
    /// and selection decision unchanged, but rebase relative Rust paths at use time.
    pub(crate) fn selected_local_for_emission<'a>(
        &self,
        known: &'a KnownType,
    ) -> Option<std::borrow::Cow<'a, LocalType>> {
        let local_type = self.selected_local(known)?;
        if self.nested_module_depth == 0
            || local_type
                .path
                .first()
                .is_some_and(|segment| segment.as_rs() == "crate")
        {
            // Preserve the planned type's lazy syntax cache when no rebasing is needed.
            return Some(std::borrow::Cow::Borrowed(local_type));
        }
        let mut local_type = local_type.clone();
        let mut prefix = Path::default();
        for _ in 0..self.nested_module_depth {
            prefix = prefix.concat(&Path::from_rs("super"));
        }
        local_type.path = prefix.concat(&local_type.path);
        local_type.rust_path = std::cell::OnceCell::new();
        Some(std::borrow::Cow::Owned(local_type))
    }

    pub(crate) fn selected_is_enum(&self, known: &KnownType) -> bool {
        self.selected_local(known)
            .is_some_and(|local| local.is_enum && known.is_enum)
    }

    pub(crate) fn is_original_view(&self) -> bool {
        self.selection.is_some() && self.selection_view == SelectionView::Original
    }

    pub(crate) fn original_is_enum(&self, known: &KnownType) -> bool {
        self.is_original_view() && known.is_enum
    }

    /// View this module's emitted Rust paths through another Python module's annotation
    /// namespace.
    pub(crate) fn scoped_to(&self, scope: Path) -> Self {
        Self {
            local_by_python_path: std::rc::Rc::clone(&self.local_by_python_path),
            global_by_python_path: std::rc::Rc::clone(&self.global_by_python_path),
            annotation_scope: Some(std::rc::Rc::new(scope.clone())),
            lookup_scope: Some(scope),
            declaring_class: None,
            emission_scope: self.emission_scope.clone(),
            collection_wrapper: self.collection_wrapper.clone(),
            nested_module_depth: self.nested_module_depth,
            selection: self.selection.clone(),
            selection_view: self.selection_view,
            enum_alias_identity: self.enum_alias_identity,
            #[cfg(feature = "numpy")]
            typed_numpy: self.typed_numpy,
            literal_union_helpers: self.literal_union_helpers.clone(),
        }
    }

    /// Scope inherited annotations to their trusted source and retain only that
    /// declaration's exact short self alias.
    pub(crate) fn scoped_to_declaration(&self, scope: Path, owner: Path) -> Self {
        let mut scoped = self.scoped_to(scope);
        scoped.declaring_class = Some(owner);
        scoped
    }

    /// Attach one validated declaration identity without changing local lookup rules.
    pub(crate) fn with_declaring_class(&self, owner: Path) -> Self {
        let mut view = self.clone_view();
        view.declaring_class = Some(owner);
        view
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use quote::ToTokens;

    #[test]
    fn path_domain_interface_roundtrips_python_and_rust_names() {
        let path = Path::from_py("pkg.mod.Widget");
        assert_eq!(path.to_py(), "pkg.mod.Widget");
        assert_eq!(path.to_rs(), "pkg::r#mod::Widget");
        assert_eq!(Path::from_rs(&path.to_rs()), path);
    }

    #[test]
    fn import_prefixes_are_total_and_reject_conflicting_facts() {
        let object = Path::from_py("pkg.mod.Widget");
        let prefixes = ImportPrefixes::new([(object.clone(), Path::from_py("pkg.mod"))]).unwrap();
        assert_eq!(prefixes.package_for(&object).unwrap().to_py(), "pkg.mod");
        assert!(
            prefixes
                .package_for(&Path::from_py("pkg.mod.Other"))
                .unwrap_err()
                .to_string()
                .contains("no live import prefix")
        );

        let error = ImportPrefixes::new([
            (object.clone(), Path::from_py("pkg")),
            (object, Path::from_py("pkg.mod")),
        ])
        .unwrap_err();
        assert!(error.to_string().contains("conflicting import prefixes"));
    }

    #[test]
    fn type_domain_interface_preserves_recursive_collection_planning() {
        let annotation = Type::Optional(Box::new(Type::PyList(Box::new(Type::Collection(
            Box::new(Type::Unknown),
        )))));
        assert!(annotation.mentions_collection());
        assert!(!Type::PyList(Box::new(Type::Unknown)).mentions_collection());
    }

    #[test]
    fn local_lookup_interface_scopes_global_paths_and_materializes_rust_paths() {
        let mut local = HashMap::default();
        local.insert(
            Path::from_py("Widget"),
            LocalType::try_from_path(Path::from_rs("self::Widget"), false).unwrap(),
        );
        let mut global = HashMap::default();
        global.insert(
            Path::from_py("pkg.Widget"),
            LocalType::try_from_path(Path::from_rs("self::pkg::Widget"), true).unwrap(),
        );
        let local_types =
            LocalTypes::from_maps(std::rc::Rc::new(local), std::rc::Rc::new(global), None);

        assert_eq!(
            local_types
                .get(&Path::from_py("Widget"))
                .unwrap()
                .path
                .to_rs(),
            "self::Widget"
        );
        let scoped = local_types.scoped_to(Path::from_py("pkg"));
        let resolved = scoped.get(&Path::from_py("Widget")).unwrap();
        assert!(resolved.is_enum);
        assert_eq!(
            resolved.rust_path().to_token_stream().to_string(),
            "self :: pkg :: Widget"
        );

        let emitting = local_types.clone().in_module(Path::from_py("root"));
        assert_eq!(
            emitting.namespace_key(),
            (Some(Path::from_py("root")), None, None)
        );
        assert_eq!(
            emitting.scoped_to(Path::from_py("pkg")).namespace_key(),
            (
                Some(Path::from_py("root")),
                Some(Path::from_py("pkg")),
                None
            )
        );
    }

    #[test]
    fn bound_lookup_path_qualifies_local_names_but_preserves_qualified_paths() {
        let local_types = LocalTypes::from_maps(
            std::rc::Rc::new(HashMap::default()),
            std::rc::Rc::new(HashMap::default()),
            None,
        )
        .in_module(Path::from_py("enum_analysis_runtime"));

        assert_eq!(
            local_types
                .bound_lookup_path(&Path::from_py("PublicMode"))
                .to_py(),
            "enum_analysis_runtime.PublicMode"
        );
        assert_eq!(
            local_types
                .bound_lookup_path(&Path::from_py("enum_analysis_owner.Mode"))
                .to_py(),
            "enum_analysis_owner.Mode"
        );
        assert_eq!(
            local_types
                .scoped_to(Path::from_py("enum_analysis_runtime"))
                .bound_lookup_path(&Path::from_py("PublicMode"))
                .to_py(),
            "enum_analysis_runtime.PublicMode"
        );
    }

    #[test]
    fn scoped_bound_lookup_matches_original_type_resolution_precedence() {
        let mut global = HashMap::default();
        for (python_path, rust_path) in [
            ("enum_analysis_runtime.PublicMode", "runtime_alias"),
            ("enum_analysis_runtime.Mode", "scoped_mode"),
            ("Mode", "global_mode"),
            ("enum_analysis_runtime.Outer.Mode", "scoped_nested_mode"),
            ("Outer.Mode", "global_nested_mode"),
            ("enum_analysis_owner.Mode", "canonical_mode"),
            ("pkg.Outer", "declaring_outer"),
            ("pkg.Outer.Inner", "declaring_inner"),
        ] {
            global.insert(
                Path::from_py(python_path),
                LocalType::try_from_path(Path::from_rs(rust_path), true).unwrap(),
            );
        }
        let types = LocalTypes::from_maps(Rc::new(HashMap::default()), Rc::new(global), None)
            .in_module(Path::from_py("emitting"))
            .scoped_to(Path::from_py("enum_analysis_runtime"));

        assert_eq!(
            types
                .bound_lookup_path(&Path::from_py("PublicMode"))
                .to_py(),
            "enum_analysis_runtime.PublicMode",
            "unqualified aliases resolve in the retained annotation module"
        );
        assert_eq!(
            types.bound_lookup_path(&Path::from_py("Mode")).to_py(),
            "enum_analysis_runtime.Mode",
            "a scoped match wins when the same unqualified spelling exists globally"
        );
        assert_eq!(
            types
                .bound_lookup_path(&Path::from_py("Outer.Mode"))
                .to_py(),
            "enum_analysis_runtime.Outer.Mode",
            "dotted names can still resolve relative to the annotation module"
        );
        assert_eq!(
            types
                .bound_lookup_path(&Path::from_py("enum_analysis_owner.Mode"))
                .to_py(),
            "enum_analysis_owner.Mode",
            "an exact global address is preserved when no scoped address matches"
        );

        let declaration = types.scoped_to_declaration(
            Path::from_py("enum_analysis_runtime"),
            Path::from_py("pkg.Outer"),
        );
        assert_eq!(
            declaration
                .bound_lookup_path(&Path::from_py("Outer"))
                .to_py(),
            "pkg.Outer",
            "a verified declaring class can bind its own short alias"
        );
        assert_eq!(
            declaration
                .bound_lookup_path(&Path::from_py("Inner"))
                .to_py(),
            "pkg.Outer.Inner",
            "a verified declaring class can bind its direct child alias"
        );
    }

    #[test]
    fn scoped_bound_lookup_uses_frozen_selection_addresses() {
        let known_type = |definition: &str, rust_path: &str| {
            KnownType::new(
                Rc::new(Path::from_py(definition)),
                None,
                true,
                Some(LocalType::try_from_path(Path::from_rs(rust_path), true).unwrap()),
                KnownTypeAvailability::Enabled,
            )
        };
        let mut known_global = HashMap::default();
        known_global.insert(
            Path::from_py("enum_analysis_runtime.Mode"),
            known_type("enum_analysis_owner.ScopedMode", "scoped_mode"),
        );
        known_global.insert(
            Path::from_py("Mode"),
            known_type("enum_analysis_owner.GlobalMode", "global_mode"),
        );
        let types = LocalTypes::default()
            .with_selection(
                HashMap::default(),
                known_global,
                SelectedTypePolicy::Include,
                Rc::new(BTreeSet::new()),
            )
            .in_module(Path::from_py("emitting"))
            .scoped_to(Path::from_py("enum_analysis_runtime"));

        assert_eq!(
            types.bound_lookup_path(&Path::from_py("Mode")).to_py(),
            "enum_analysis_runtime.Mode",
            "enum references follow the frozen original scoped match"
        );

        let mut exact_original = HashMap::default();
        exact_original.insert(
            Path::from_py("Mode"),
            known_type("enum_analysis_owner.Mode", "original_global_mode"),
        );
        let mut conflicting_active = HashMap::default();
        conflicting_active.insert(
            Path::from_py("enum_analysis_runtime.Mode"),
            LocalType::try_from_path(Path::from_rs("active_scoped_mode"), true).unwrap(),
        );
        let original_precedence = LocalTypes::from_maps(
            Rc::new(HashMap::default()),
            Rc::new(conflicting_active),
            None,
        )
        .with_selection(
            HashMap::default(),
            exact_original,
            SelectedTypePolicy::Include,
            Rc::new(BTreeSet::new()),
        )
        .in_module(Path::from_py("emitting"))
        .scoped_to(Path::from_py("enum_analysis_runtime"));
        assert_eq!(
            original_precedence
                .bound_lookup_path(&Path::from_py("Mode"))
                .to_py(),
            "Mode",
            "an original exact-global match wins over an active scoped match"
        );
    }

    #[test]
    fn scoped_bound_lookup_falls_back_to_active_types_without_original_candidate() {
        let mut active_global = HashMap::default();
        for python_path in [
            "enum_analysis_owner.Mode",
            "enum_analysis_runtime.Outer.Mode",
        ] {
            active_global.insert(
                Path::from_py(python_path),
                LocalType::try_from_path(Path::from_rs("active_enum"), true).unwrap(),
            );
        }
        let types =
            LocalTypes::from_maps(Rc::new(HashMap::default()), Rc::new(active_global), None)
                .with_selection(
                    HashMap::default(),
                    HashMap::default(),
                    SelectedTypePolicy::Include,
                    Rc::new(BTreeSet::new()),
                )
                .in_module(Path::from_py("emitting"))
                .scoped_to(Path::from_py("enum_analysis_runtime"));

        assert_eq!(
            types
                .bound_lookup_path(&Path::from_py("enum_analysis_owner.Mode"))
                .to_py(),
            "enum_analysis_owner.Mode",
            "an active exact-global match survives an empty frozen selection map"
        );
        assert_eq!(
            types
                .bound_lookup_path(&Path::from_py("Outer.Mode"))
                .to_py(),
            "enum_analysis_runtime.Outer.Mode",
            "an active relative dotted match is retained"
        );
    }

    #[test]
    fn selected_known_type_path_rebases_inside_nested_emission_scope() {
        let known = KnownType::new(
            Rc::new(Path::from_py("mixed_family_owner.Mode")),
            None,
            true,
            Some(
                LocalType::try_from_path(Path::from_rs("super::mixed_family_owner::Mode"), true)
                    .unwrap(),
            ),
            KnownTypeAvailability::Enabled,
        );
        let types = LocalTypes::default().with_selection(
            HashMap::default(),
            HashMap::default(),
            SelectedTypePolicy::Include,
            Rc::new(BTreeSet::new()),
        );
        let nested = types.in_nested_module(3, &Path::from_py("mixed_family_runtime.Outer.Inner"));

        assert_eq!(
            types
                .selected_local_for_emission(&known)
                .unwrap()
                .path
                .to_rs(),
            "super::mixed_family_owner::Mode"
        );
        assert_eq!(
            nested
                .selected_local_for_emission(&known)
                .unwrap()
                .path
                .to_rs(),
            "super::super::super::super::mixed_family_owner::Mode"
        );
    }
}
