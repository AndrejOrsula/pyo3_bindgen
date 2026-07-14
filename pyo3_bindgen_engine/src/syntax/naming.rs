use super::{Ident, Path};
use crate::{PyBindgenError, Result};
use rustc_hash::{FxHashMap as HashMap, FxHashSet as HashSet};
use unicode_normalization::UnicodeNormalization;

/// Canonical spelling rustc uses when comparing Unicode identifiers.
pub(crate) fn canonical_rust_name(name: &str) -> String {
    name.nfc().collect()
}

/// Rust item role used to select the stable fallback prefix for an invalid Python name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SymbolKind {
    Module,
    Class,
    Enum,
    Function,
    TypeVar,
}

impl SymbolKind {
    pub(crate) const fn is_value(self) -> bool {
        matches!(self, Self::Function)
    }
}

impl SymbolKind {
    const fn fallback_prefix(self) -> &'static str {
        match self {
            Self::Module => "m_",
            Self::Class => "s_",
            Self::Enum => "e_",
            Self::Function => "f_",
            Self::TypeVar => "t_",
        }
    }
}

/// Convert one Python identifier into the canonical Rust identifier for its role.
///
/// Definitions, references, and collision validation must all cross this seam so a
/// fallback rename cannot drift between them.
pub(crate) fn rust_ident(name: &Ident, kind: SymbolKind) -> Option<syn::Ident> {
    if let Ok(ident) = name.try_into() {
        return Some(ident);
    }

    let sanitized = name
        .as_py()
        .replace(|character: char| !character.is_alphanumeric(), "_");
    Ident::from_py(&format!("{}{sanitized}", kind.fallback_prefix()))
        .try_into()
        .ok()
}

/// Resolve a Python path to the path emitted in Rust.
///
/// Every prefix segment names a generated module; only the final segment uses the
/// caller-provided item kind. Keeping definition and reference lowering behind this
/// seam prevents a sanitized definition (for example, `pkg.Self` -> `pkg::s_Self`)
/// from being referenced under its raw, invalid Python spelling.
pub(crate) fn rust_path(path: &Path, final_kind: SymbolKind) -> Option<Path> {
    let final_index = path.len().checked_sub(1)?;
    let segments = path
        .iter()
        .enumerate()
        .map(|(index, segment)| {
            let kind = if index == final_index {
                final_kind
            } else {
                SymbolKind::Module
            };
            rust_ident(segment, kind).map(|ident| Ident::from_rs(&ident.to_string()))
        })
        .collect::<Option<Vec<_>>>()?;
    Some(Path::from(segments.as_slice()))
}

/// Inherent methods emitted on every generated class wrapper.
pub(crate) const INHERENT_CLASS_METHODS: [&str; 5] =
    ["as_any", "bind", "clone_ref", "from_py_any", "into_py_any"];

pub(crate) const PROVENANCE_VALUES: [&str; 3] = [
    "PYO3_BINDGEN_GENERATOR_VERSION",
    "PYO3_BINDGEN_MODULE_NAME",
    "PYO3_BINDGEN_INPUT_HASH",
];

pub(crate) const EMBED_SOURCE_FUNCTION: &str = "pyo3_embed_python_source_code";

pub(crate) fn conflicts_with_inherent_class_method(name: &Ident) -> bool {
    INHERENT_CLASS_METHODS.contains(&name.as_py())
}

/// Convert a Python enum member into the canonical UpperCamelCase Rust variant.
pub(crate) fn enum_variant_ident(python_name: &str) -> Option<Ident> {
    let mut rust_name = String::new();
    let mut uppercase_next = true;
    for character in python_name.chars() {
        if character.is_ascii_alphanumeric() {
            if rust_name.is_empty() && character.is_ascii_digit() {
                rust_name.push('V');
            }
            if uppercase_next {
                rust_name.push(character.to_ascii_uppercase());
                uppercase_next = false;
            } else {
                rust_name.push(character.to_ascii_lowercase());
            }
        } else {
            uppercase_next = true;
        }
    }

    if rust_name.is_empty() {
        return None;
    }

    let ident = Ident::from_py(&rust_name);
    syn::parse_str::<syn::Ident>(ident.as_rs()).ok()?;
    Some(ident)
}

/// Collision-checking symbol table for one Rust namespace.
#[derive(Debug)]
pub(crate) struct SymbolTable {
    namespace: &'static str,
    symbols: HashMap<String, String>,
}

impl SymbolTable {
    pub(crate) fn new(namespace: &'static str) -> Self {
        Self {
            namespace,
            symbols: HashMap::default(),
        }
    }

    pub(crate) fn register(&mut self, rust_name: &str, origin: impl Into<String>) -> Result<()> {
        let origin = origin.into();
        let canonical_name = canonical_rust_name(rust_name);
        if let Some(previous) = self.symbols.insert(canonical_name.clone(), origin.clone()) {
            return Err(PyBindgenError::CodegenError(format!(
                "Rust {} symbol collision '{canonical_name}' between '{previous}' and '{origin}'",
                self.namespace
            )));
        }
        Ok(())
    }
}

/// Per-Rust-namespace allocator for generated and aliased names.
///
/// Python-authored names are reserved up front. Synthetic names then receive the first
/// available deterministic suffix (`new`, `new1`, ...), and every allocation is retained
/// so later properties/methods cannot reuse it.
#[derive(Debug, Default)]
pub(crate) struct NameAllocator {
    occupied: HashSet<String>,
    generated: HashSet<String>,
    resolved: HashMap<String, syn::Ident>,
}

impl NameAllocator {
    pub(crate) fn from_python_names<'a>(
        names: impl IntoIterator<Item = &'a Ident>,
        kind: SymbolKind,
    ) -> Self {
        let mut allocator = Self::default();
        for name in names {
            if let Some(ident) = rust_ident(name, kind) {
                allocator.reserve(&ident.to_string());
            }
        }
        allocator
    }

    pub(crate) fn reserve_inherent_class_methods(&mut self) {
        for name in INHERENT_CLASS_METHODS {
            self.reserve_generated(name);
        }
    }

    pub(crate) fn reserve_generated_module_values(
        &mut self,
        provenance: bool,
        embedded_source: bool,
    ) {
        if provenance {
            for name in PROVENANCE_VALUES {
                self.reserve_generated(name);
            }
        }
        if embedded_source {
            self.reserve_generated(EMBED_SOURCE_FUNCTION);
        }
    }

    pub(crate) fn reserve_ident(&mut self, ident: &syn::Ident) {
        self.reserve(&ident.to_string());
    }

    fn reserve(&mut self, name: &str) {
        self.occupied.insert(canonical_rust_name(name));
    }

    fn reserve_generated(&mut self, name: &str) {
        self.reserve(name);
        self.generated.insert(canonical_rust_name(name));
    }

    pub(crate) fn is_generated(&self, name: &Ident) -> bool {
        self.generated.contains(&canonical_rust_name(name.as_rs()))
    }

    pub(crate) fn record_resolution(&mut self, python_name: &Ident, rust_ident: &syn::Ident) {
        self.resolved
            .insert(python_name.as_rs().to_owned(), rust_ident.clone());
    }

    pub(crate) fn resolved(&self, python_name: &Ident) -> Option<syn::Ident> {
        self.resolved.get(python_name.as_rs()).cloned()
    }

    pub(crate) fn validate_resolutions(&self) -> Result<()> {
        self.validate_resolutions_with(&[])
    }

    pub(crate) fn validate_resolutions_with(
        &self,
        additional: &[(syn::Ident, String)],
    ) -> Result<()> {
        let mut symbols = SymbolTable::new("value");
        let mut generated = self.generated.iter().collect::<Vec<_>>();
        generated.sort_unstable();
        for name in generated {
            symbols.register(name, "generated support")?;
        }

        let mut resolved = self.resolved.iter().collect::<Vec<_>>();
        resolved.sort_unstable_by_key(|(python_name, _)| *python_name);
        for (python_name, rust_ident) in resolved {
            symbols.register(&rust_ident.to_string(), python_name)?;
        }
        for (rust_ident, origin) in additional {
            symbols.register(&rust_ident.to_string(), origin)?;
        }
        Ok(())
    }

    pub(crate) fn claim(&mut self, ident: &syn::Ident) -> bool {
        self.occupied
            .insert(canonical_rust_name(&ident.to_string()))
    }

    pub(crate) fn allocate_prefixed(
        &mut self,
        prefix: &str,
        python_name: &Ident,
    ) -> Option<syn::Ident> {
        let ident = rust_ident(python_name, SymbolKind::Function)?;
        let fragment = ident.to_string();
        let fragment = fragment.strip_prefix("r#").unwrap_or(&fragment);
        Some(self.allocate(&format!("{prefix}{fragment}")))
    }

    pub(crate) fn allocate(&mut self, preferred: &str) -> syn::Ident {
        let mut suffix = 0usize;
        loop {
            let candidate = if suffix == 0 {
                preferred.to_owned()
            } else {
                format!("{preferred}{suffix}")
            };
            let ident: syn::Ident = Ident::from_py(&candidate)
                .try_into()
                .expect("internally generated Rust identifier must be valid");
            if self
                .occupied
                .insert(canonical_rust_name(&ident.to_string()))
            {
                return ident;
            }
            suffix += 1;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn allocation_reserves_python_names_and_prior_results() {
        let existing = [Ident::from_py("new"), Ident::from_py("new1")];
        let mut names = NameAllocator::from_python_names(existing.iter(), SymbolKind::Function);

        assert_eq!(names.allocate("new").to_string(), "new2");
        assert_eq!(names.allocate("new").to_string(), "new3");
    }

    #[test]
    fn emitted_name_reservations_use_unicode_nfc() {
        let mut symbols = SymbolTable::new("value");
        symbols.register("é", "precomposed").unwrap();
        let error = symbols
            .register("e\u{301}", "decomposed")
            .expect_err("rustc treats canonically equivalent identifiers as equal");
        assert!(error.to_string().contains("symbol collision 'é'"));

        let existing = [Ident::from_py("e\u{301}")];
        let mut names = NameAllocator::from_python_names(existing.iter(), SymbolKind::Function);
        assert_eq!(names.allocate("é").to_string(), "é1");
    }

    #[test]
    fn canonical_sanitization_depends_only_on_symbol_role() {
        let invalid = Ident::from_py("not-valid");

        assert_eq!(
            rust_ident(&invalid, SymbolKind::Module)
                .unwrap()
                .to_string(),
            "m_not_valid"
        );
        assert_eq!(
            rust_ident(&invalid, SymbolKind::Function)
                .unwrap()
                .to_string(),
            "f_not_valid"
        );
    }

    #[test]
    fn enum_variants_use_upper_camel_case() {
        assert_eq!(enum_variant_ident("RED").unwrap().as_rs(), "Red");
        assert_eq!(enum_variant_ident("rgb_array").unwrap().as_rs(), "RgbArray");
        assert_eq!(enum_variant_ident("2d").unwrap().as_rs(), "V2d");
    }
}
