use super::Ident;
use itertools::Itertools;

#[derive(Debug, Default, Clone, PartialEq, Eq, Hash, serde::Serialize)]
pub struct Path {
    pub leading_colon: bool,
    segments: Vec<Ident>,
}

impl Path {
    pub fn from_rs(value: &str) -> Self {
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

    pub fn from_py(value: &str) -> Self {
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

    /// Parse an absolute live-module identity without lossy normalization.
    pub fn from_live_module(value: &str) -> crate::Result<Self> {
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

    pub fn into_rs(self) -> String {
        std::iter::repeat_n(String::new(), usize::from(self.leading_colon))
            .chain(self.segments.into_iter().map(Ident::into_rs))
            .collect_vec()
            .join("::")
    }

    pub fn to_rs(&self) -> String {
        std::iter::repeat_n("", usize::from(self.leading_colon))
            .chain(self.segments.iter().map(Ident::as_rs))
            .collect_vec()
            .join("::")
    }

    pub fn to_py(&self) -> String {
        self.segments
            .iter()
            // Synthetic relative-parent markers use the Rust spelling `super`.
            // A literal Python module segment named `super` is stored as
            // `r#super`, so it must remain visible in the Python path.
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

    pub fn join(&self, other: &Path) -> Self {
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

    pub fn concat(&self, other: &Path) -> Self {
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

    pub fn name(&self) -> &Ident {
        self.segments.last().unwrap()
    }

    pub fn root(&self) -> Option<Self> {
        if self.segments.is_empty() {
            None
        } else {
            Some(Self {
                leading_colon: self.leading_colon,
                segments: vec![self.segments[0].clone()],
            })
        }
    }

    pub fn parent(&self) -> Option<Self> {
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
    /// Use self if they start at the same point.
    /// Use super to go up the hierarchy.
    /// If they do not share any common prefix, use super until the nothing is reached
    pub fn relative_to(&self, target: &Path, fully_unambiguous: bool) -> Self {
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

        // Find the length of the common prefix
        let common_prefix_length = self
            .segments
            .iter()
            .zip(target.segments.iter())
            .take_while(|(a, b)| a == b)
            .count();

        // Determine the relative path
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
                _ => {
                    unreachable!()
                }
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
                _ => {
                    unreachable!()
                }
            }
        };

        if fully_unambiguous {
            // If the relative segment ends with "super", fully specify the path by adding another "super" and the name of the target
            if relative_segments.last().map(Ident::as_rs) == Some("super") {
                relative_segments.extend([Ident::from_rs("super"), target.name().clone()]);
            }
        }

        Path {
            leading_colon: false,
            segments: relative_segments,
        }
    }

    pub fn import_quote(&self, py: pyo3::Python) -> proc_macro2::TokenStream {
        // Find the last package and import it via py.import, then get the rest of the path via getattr()
        let mut package_path = self.root().unwrap_or_else(|| unreachable!());
        for i in (1..self.len()).rev() {
            let module_name = Self::from(&self[..i]);
            if py.import(module_name.to_py().as_str()).is_ok() {
                package_path = module_name;
                break;
            }
        }

        self.import_quote_with_package(&package_path)
    }

    /// `pyo3`-free counterpart to [`Self::import_quote`] for the external IR path.
    ///
    /// Instead of probing `py.import()` for the longest importable prefix, it picks
    /// the longest prefix present in the IR-known module set. The emitted token shape
    /// is identical to [`Self::import_quote`], so for an equivalent module set the
    /// output is byte-identical to the live path.
    pub fn import_quote_static(
        &self,
        known_modules: &rustc_hash::FxHashSet<Path>,
    ) -> proc_macro2::TokenStream {
        // Find the longest prefix that is a known module, then get the rest via getattr()
        let mut package_path = self.root().unwrap_or_else(|| unreachable!());
        for i in (1..self.len()).rev() {
            let module_name = Self::from(&self[..i]);
            if known_modules.contains(&module_name) {
                package_path = module_name;
                break;
            }
        }

        self.import_quote_with_package(&package_path)
    }

    /// Shared token emission for [`Self::import_quote`] / [`Self::import_quote_static`].
    fn import_quote_with_package(&self, package_path: &Path) -> proc_macro2::TokenStream {
        // Resolve the remaining path
        let remaining_path = self
            .strip_prefix(package_path.segments.as_slice())
            .unwrap_or_else(|| unreachable!());

        // Convert paths to strings
        let package_path = package_path.to_py();
        let remaining_path = remaining_path
            .iter()
            .map(|ident| ident.as_py().to_owned())
            .collect_vec();

        // Generate the import code
        remaining_path.into_iter().fold(
            quote::quote! { py.import(::pyo3::intern!(py, #package_path))? },
            |acc, ident| {
                quote::quote! { ::pyo3::types::PyAnyMethods::getattr(#acc.as_any(), ::pyo3::intern!(py, #ident))? }
            },
        )
    }
}

/// Selects how `import` code is resolved during generation.
///
/// [`ImportMode::Live`] reproduces the exact byte-identical behavior of the live
/// introspection path (probing `py.import()` at codegen time). [`ImportMode::Static`]
/// avoids interpreter execution by resolving the module/attribute seam purely from
/// the set of modules known to the IR.
pub enum ImportMode<'a> {
    /// Resolve imports by probing the live Python interpreter.
    Live,
    /// Resolve imports against a static set of known module paths (IR path).
    Static(&'a rustc_hash::FxHashSet<Path>),
}

impl ImportMode<'_> {
    /// Resolve the import token stream for `path` under this mode.
    pub fn resolve(&self, path: &Path) -> proc_macro2::TokenStream {
        match self {
            Self::Live => pyo3::Python::attach(|py| path.import_quote(py)),
            Self::Static(known_modules) => path.import_quote_static(known_modules),
        }
    }

    /// Whether this is the external-IR (`pyo3`-free) resolution mode. Gates the
    /// IR-only codegen branches (default-bodied trait methods reaching the handle via
    /// the synthetic root accessor, `#[repr(transparent)]` newtypes, etc.).
    pub fn is_static(&self) -> bool {
        matches!(self, Self::Static(_))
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
        // Compare the same fields as the derived `Eq`/`Hash` so that `Ord` stays
        // consistent (std requires `cmp == Equal` iff `==`). Ordering over `to_py()`
        // would strip `r#`, map `super` -> "", and ignore `leading_colon`, breaking
        // that invariant.
        (self.leading_colon, &self.segments).cmp(&(other.leading_colon, &other.segments))
    }
}

impl TryFrom<Path> for syn::Path {
    type Error = syn::Error;
    fn try_from(value: Path) -> Result<Self, Self::Error> {
        syn::parse_str::<syn::Path>(&value.into_rs())
    }
}

impl TryFrom<&Path> for syn::Path {
    type Error = syn::Error;
    fn try_from(value: &Path) -> Result<Self, Self::Error> {
        syn::parse_str::<syn::Path>(&value.to_rs())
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
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.to_py())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_from_rs() {
        let path = Path::from_rs("long::path::to");
        assert_eq!(path.to_rs(), "long::path::to");
        assert_eq!(path.to_py(), "long.path.to");
        assert_eq!(path.into_rs(), "long::path::to");
    }

    #[test]
    fn test_from_rs_leading_colon() {
        let path = Path::from_rs("::long::path::to");
        assert_eq!(path.to_rs(), "::long::path::to");
        assert_eq!(path.to_py(), "long.path.to");
    }

    #[test]
    fn test_from_py() {
        let path = Path::from_py("long.path.to");
        assert_eq!(path.to_py(), "long.path.to");
        assert_eq!(path.to_rs(), "long::path::to");
    }

    #[test]
    fn test_from_py_relative() {
        let path = Path::from_py("..long.path.to");
        assert_eq!(path.to_py(), "..long.path.to");
        assert_eq!(path.to_rs(), "super::super::long::path::to");
    }

    #[test]
    fn test_from_py_keyword() {
        let path = Path::from_py("mod.struct");
        assert_eq!(path.to_py(), "mod.struct");
        assert_eq!(path.to_rs(), "r#mod::r#struct");
    }

    #[test]
    fn live_module_literal_super_segments_roundtrip() {
        for module_name in ["super", "pkg.super"] {
            let path = Path::from_live_module(module_name).unwrap();
            assert_eq!(path.to_py(), module_name);
        }
    }

    #[test]
    fn test_name() {
        let path = Path::from_rs("long::path::to");
        assert_eq!(path.name().as_rs(), "to");
    }

    #[test]
    fn test_root() {
        let path = Path::from_rs("long::path::to");
        assert_eq!(path.root().unwrap().to_rs(), "long");
    }

    #[test]
    fn test_parent() {
        let path = Path::from_rs("long::path::to");
        assert_eq!(path.parent().unwrap().to_rs(), "long::path");
    }

    #[test]
    fn test_into_syn() {
        let path = Path::from_rs("long::path::to");
        let _syn_path: syn::Path = (&path).try_into().unwrap();
        let _syn_path: syn::Path = path.try_into().unwrap();
    }
}
