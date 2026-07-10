use super::{Ident, ImportMode, Path};
use crate::{
    report::{EnumAliasReport, EnumReport, EnumVariantReport, GenerationDiagnostic},
    Config, Result,
};
use pyo3::prelude::*;
use rustc_hash::FxHashSet as HashSet;

/// Sanitize an enum name into a valid Rust `enum` identifier, mirroring the transform
/// applied at the definition site in [`PyEnum::generate`]. Returns [`None`] when even the
/// sanitized (`e_`-prefixed) form is not a valid identifier.
pub(crate) fn sanitized_enum_ident(name: &Ident) -> Option<syn::Ident> {
    if let Ok(ident) = name.try_into() {
        return Some(ident);
    }
    let new_name = Ident::from_py(&format!(
        "e_{}",
        name.as_py().replace(|c: char| !c.is_alphanumeric(), "_")
    ));
    new_name.try_into().ok()
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct PyEnum {
    pub name: Path,
    kind: PyEnumKind,
    variants: Vec<PyEnumVariant>,
    aliases: Vec<PyEnumAlias>,
    docstring: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum PyEnumKind {
    Enum,
    IntEnum,
    StrEnum,
}

impl PyEnumKind {
    /// Map a generic [`crate::schema::EnumKindIr`] to the internal kind.
    fn from_ir(kind: crate::schema::EnumKindIr) -> Self {
        use crate::schema::EnumKindIr;
        match kind {
            EnumKindIr::Enum => Self::Enum,
            EnumKindIr::IntEnum => Self::IntEnum,
            EnumKindIr::StrEnum => Self::StrEnum,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct PyEnumVariant {
    py_name: String,
    rust_ident: Ident,
    value_repr: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct PyEnumAlias {
    py_name: String,
    rust_ident: Ident,
    target_py_name: String,
    target_rust_ident: Ident,
    value_repr: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PyEnumParse {
    NotEnum,
    Unsupported,
    Supported,
}

impl PyEnum {
    pub fn classify(class: &pyo3::Bound<pyo3::types::PyType>) -> Result<PyEnumParse> {
        let py = class.py();
        let enum_module = py.import("enum")?;
        let enum_type = enum_module.getattr(pyo3::intern!(py, "Enum"))?;
        if !class.is_subclass(enum_type.as_any())? {
            return Ok(PyEnumParse::NotEnum);
        }

        for unsupported_kind in ["Flag", "IntFlag"] {
            if let Ok(flag_type) = enum_module.getattr(unsupported_kind) {
                if class.is_subclass(flag_type.as_any())? {
                    return Ok(PyEnumParse::Unsupported);
                }
            }
        }

        Ok(PyEnumParse::Supported)
    }

    pub fn parse(
        cfg: &Config,
        class: &pyo3::Bound<pyo3::types::PyType>,
        name: Path,
    ) -> Result<Self> {
        let py = class.py();
        let enum_module = py.import("enum")?;
        let kind = if let Ok(str_enum_type) = enum_module.getattr(pyo3::intern!(py, "StrEnum")) {
            if class.is_subclass(str_enum_type.as_any())? {
                PyEnumKind::StrEnum
            } else {
                Self::classify_int_enum(class, &enum_module)?
            }
        } else {
            Self::classify_int_enum(class, &enum_module)?
        };

        let member_items = class
            .getattr(pyo3::intern!(py, "__members__"))?
            .call_method0(pyo3::intern!(py, "items"))?;

        // Extract the raw (py_name, canonical_py_name, value_repr) triples, then run
        // the shared (pyo3-free) classification so the IR path stays byte-identical.
        let mut items = Vec::new();
        for item in member_items.try_iter()? {
            let item = item?;
            let item = item
                .cast_into::<pyo3::types::PyTuple>()
                .map_err(pyo3::PyErr::from)?;
            let py_name = item.get_item(0)?.extract::<String>()?;
            let member = item.get_item(1)?;
            let canonical_py_name = member
                .getattr(pyo3::intern!(py, "name"))?
                .extract::<String>()?;
            let value_repr = member
                .getattr(pyo3::intern!(py, "value"))?
                .repr()?
                .to_string();
            items.push((py_name, canonical_py_name, value_repr));
        }
        let (variants, aliases) = Self::classify_variants(&name, items)?;

        let docstring = if cfg.generate_docs {
            let docstring = class.getattr(pyo3::intern!(py, "__doc__"))?.to_string();
            if docstring.is_empty() || docstring == "None" {
                None
            } else {
                Some(docstring)
            }
        } else {
            None
        };

        Ok(Self {
            name,
            kind,
            variants,
            aliases,
            docstring,
        })
    }

    /// Construct a [`PyEnum`] from the generic IR with zero `pyo3` usage.
    ///
    /// Builds the same struct as [`Self::parse`] but from strings: no
    /// `py.import("enum")`, no `__members__`. Reuses the shared (pyo3-free)
    /// [`Self::classify_variants`] so output matches the live path. The reserved
    /// `is_flag`/`is_open` IR hooks are ignored in the current pass.
    pub fn from_ir(cfg: &Config, ir: &crate::schema::EnumIr) -> Result<Self> {
        let name = Path::from_py(&ir.name);
        let kind = PyEnumKind::from_ir(ir.kind);

        let items = ir
            .variants
            .iter()
            .map(|variant| {
                (
                    variant.py_name.clone(),
                    variant.py_name.clone(),
                    variant.value_repr.clone(),
                )
            })
            .chain(ir.aliases.iter().map(|alias| {
                (
                    alias.py_name.clone(),
                    alias.target_py_name.clone(),
                    alias.value_repr.clone(),
                )
            }))
            .collect::<Vec<_>>();
        let (variants, aliases) = Self::classify_variants(&name, items)?;

        let docstring = if cfg.generate_docs {
            ir.docstring.clone()
        } else {
            None
        };

        Ok(Self {
            name,
            kind,
            variants,
            aliases,
            docstring,
        })
    }

    /// Shared (pyo3-free) classification of raw `(py_name, canonical_py_name,
    /// value_repr)` triples into canonical variants and aliases, with the same
    /// ident sanitization and collision checks used by both [`Self::parse`] and
    /// [`Self::from_ir`].
    fn classify_variants(
        name: &Path,
        items: impl IntoIterator<Item = (String, String, String)>,
    ) -> Result<(Vec<PyEnumVariant>, Vec<PyEnumAlias>)> {
        let mut variants = Vec::new();
        let mut aliases = Vec::new();
        let mut canonical_variant_idents = HashSet::default();
        let mut used_rust_idents = HashSet::default();

        for (py_name, canonical_py_name, value_repr) in items {
            if py_name == canonical_py_name {
                let rust_ident = sanitize_variant_ident(&py_name).ok_or_else(|| {
                    crate::PyBindgenError::CodegenError(format!(
                        "Cannot generate Rust enum variant for Python member '{name}.{py_name}'"
                    ))
                })?;
                if !used_rust_idents.insert(rust_ident.clone()) {
                    return Err(crate::PyBindgenError::CodegenError(format!(
                        "Rust enum variant name collision while generating '{name}.{py_name}'"
                    )));
                }
                canonical_variant_idents.insert(rust_ident.clone());
                variants.push(PyEnumVariant {
                    py_name,
                    rust_ident,
                    value_repr,
                });
            } else {
                let rust_ident = sanitize_variant_ident(&py_name).ok_or_else(|| {
                    crate::PyBindgenError::CodegenError(format!(
                        "Cannot generate Rust enum alias for Python member '{name}.{py_name}'"
                    ))
                })?;
                let target_rust_ident =
                    sanitize_variant_ident(&canonical_py_name).ok_or_else(|| {
                        crate::PyBindgenError::CodegenError(format!(
                            "Cannot generate Rust enum alias target for Python member '{name}.{py_name}'"
                        ))
                    })?;
                if !used_rust_idents.insert(rust_ident.clone()) {
                    return Err(crate::PyBindgenError::CodegenError(format!(
                        "Rust enum alias name collision while generating '{name}.{py_name}'"
                    )));
                }
                aliases.push(PyEnumAlias {
                    py_name,
                    rust_ident,
                    target_py_name: canonical_py_name,
                    target_rust_ident,
                    value_repr,
                });
            }
        }

        if variants.is_empty() {
            return Err(crate::PyBindgenError::CodegenError(format!(
                "Cannot generate Rust enum for '{name}' because it has no members"
            )));
        }
        if aliases
            .iter()
            .any(|alias| !canonical_variant_idents.contains(&alias.target_rust_ident))
        {
            return Err(crate::PyBindgenError::CodegenError(format!(
                "Cannot generate Rust enum for '{name}' because one or more aliases target unsupported members"
            )));
        }

        Ok((variants, aliases))
    }

    pub fn generate(
        &self,
        cfg: &Config,
        import_mode: &ImportMode,
        diagnostics: &mut Vec<GenerationDiagnostic>,
    ) -> Result<proc_macro2::TokenStream> {
        let name = self.name.name();
        let enum_ident: syn::Ident = match sanitized_enum_ident(name) {
            Some(ident) => {
                if TryInto::<syn::Ident>::try_into(name).is_err() {
                    crate::report::warn(
                        diagnostics,
                        "enum_invalid_ident_renamed",
                        self.name.to_py(),
                        format!(
                            "Enum '{}' is an invalid Rust ident for an enum name. Renamed to '{ident}'.",
                            self.name,
                        ),
                    );
                }
                ident
            }
            None => {
                crate::report::warn(
                    diagnostics,
                    "enum_invalid_ident_skipped",
                    self.name.to_py(),
                    format!(
                        "Enum '{}' is an invalid Rust ident for an enum name. Renaming failed. Bindings will not be generated.",
                        self.name
                    ),
                );
                return Ok(proc_macro2::TokenStream::new());
            }
        };
        let object_name = self.name.to_py();
        let object_import = import_mode.resolve(&self.name);

        let mut output = proc_macro2::TokenStream::new();
        if cfg.generate_docs {
            let enum_doc = format!(" Python enum mirror for `{object_name}`.");
            output.extend(quote::quote! {
                #[doc = #enum_doc]
            });
            if let Some(mut docstring) = self.docstring.clone() {
                crate::utils::text::format_docstring(&mut docstring);
                output.extend(quote::quote! {
                    #[doc = #docstring]
                });
            }
        }

        let derive_ord = matches!(self.kind, PyEnumKind::IntEnum | PyEnumKind::StrEnum)
            .then(|| quote::quote! { PartialOrd, Ord, });
        let variant_defs = self.variants.iter().map(|variant| {
            let variant_ident: syn::Ident = (&variant.rust_ident).try_into()?;
            let py_name = &variant.py_name;
            let doc = format!(
                " Python enum member `{object_name}.{}` with value `{}`.",
                variant.py_name, variant.value_repr
            );
            // Only emit the alias when it differs from the variant identifier:
            // rustc rejects `#[doc(alias = X)]` when X equals the item's own name.
            let doc_alias = (py_name != &variant_ident.to_string())
                .then(|| quote::quote! { #[doc(alias = #py_name)] });
            Result::Ok(quote::quote! {
                #[doc = #doc]
                #doc_alias
                #variant_ident,
            })
        });
        let variant_defs = variant_defs.collect::<Result<proc_macro2::TokenStream>>()?;

        let alias_consts = self.aliases.iter().map(|alias| {
            let alias_ident: syn::Ident = (&alias.rust_ident).try_into()?;
            let target_ident: syn::Ident = (&alias.target_rust_ident).try_into()?;
            let py_name = &alias.py_name;
            let doc = format!(
                " Python enum alias `{object_name}.{}` for `{object_name}.{}` with value `{}`.",
                alias.py_name, alias.target_py_name, alias.value_repr
            );
            let doc_alias = (py_name != &alias_ident.to_string())
                .then(|| quote::quote! { #[doc(alias = #py_name)] });
            Result::Ok(quote::quote! {
                #[doc = #doc]
                #doc_alias
                pub const #alias_ident: Self = Self::#target_ident;
            })
        });
        let alias_consts = alias_consts.collect::<Result<proc_macro2::TokenStream>>()?;

        let name_match_arms = self.variants.iter().map(|variant| {
            let variant_ident: syn::Ident = (&variant.rust_ident).try_into()?;
            let py_name = &variant.py_name;
            Result::Ok(quote::quote! {
                Self::#variant_ident => #py_name,
            })
        });
        let name_match_arms = name_match_arms.collect::<Result<proc_macro2::TokenStream>>()?;

        let from_name_match_arms = self
            .variants
            .iter()
            .map(|variant| {
                let variant_ident: syn::Ident = (&variant.rust_ident).try_into()?;
                let py_name = &variant.py_name;
                Result::Ok(quote::quote! {
                    #py_name => ::std::result::Result::Ok(Self::#variant_ident),
                })
            })
            .chain(self.aliases.iter().map(|alias| {
                let target_ident: syn::Ident = (&alias.target_rust_ident).try_into()?;
                let py_name = &alias.py_name;
                Result::Ok(quote::quote! {
                    #py_name => ::std::result::Result::Ok(Self::#target_ident),
                })
            }));
        let from_name_match_arms =
            from_name_match_arms.collect::<Result<proc_macro2::TokenStream>>()?;

        output.extend(quote::quote! {
            #[derive(Debug, Clone, Copy, PartialEq, Eq, #derive_ord Hash)]
            pub enum #enum_ident {
                #variant_defs
            }

            #[automatically_derived]
            impl #enum_ident {
                #alias_consts

                pub fn as_py_name(self) -> &'static str {
                    match self {
                        #name_match_arms
                    }
                }

                pub fn from_py_name(name: &str) -> ::pyo3::PyResult<Self> {
                    match name {
                        #from_name_match_arms
                        _ => ::std::result::Result::Err(::pyo3::exceptions::PyValueError::new_err(
                            ::std::format!(
                                "unknown Python enum member '{}.{}'",
                                #object_name,
                                name
                            ),
                        )),
                    }
                }

                pub fn into_py_any<'py>(
                    self,
                    py: ::pyo3::marker::Python<'py>,
                ) -> ::pyo3::PyResult<::pyo3::Bound<'py, ::pyo3::types::PyAny>> {
                    // Real Python enum: return the member instance when the enum class is importable.
                    let instance: ::pyo3::PyResult<::pyo3::Bound<'py, ::pyo3::types::PyAny>> = (|| {
                        let enum_type = #object_import;
                        ::pyo3::types::PyAnyMethods::getattr(enum_type.as_any(), self.as_py_name())
                    })();
                    match instance {
                        ::std::result::Result::Ok(member) => ::std::result::Result::Ok(member),
                        // String-valued enum property (e.g. a runtime that exposes the bare member id).
                        ::std::result::Result::Err(_) => ::std::result::Result::Ok(
                            ::pyo3::types::PyString::new(py, self.as_py_name()).into_any(),
                        ),
                    }
                }
            }

            #[automatically_derived]
            impl<'py> ::pyo3::FromPyObject<'_, 'py> for #enum_ident {
                type Error = ::pyo3::PyErr;

                fn extract(
                    obj: ::pyo3::Borrowed<'_, 'py, ::pyo3::types::PyAny>,
                ) -> ::std::result::Result<Self, ::pyo3::PyErr> {
                    let py = obj.py();
                    // Python enum instance: prefer reading its `.name`. This maps a
                    // genuine member to the correct variant even for a `StrEnum` whose
                    // value differs from its name (extracting the value as a bare string
                    // first would otherwise select the wrong variant).
                    if let ::std::result::Result::Ok(name_attr) =
                        ::pyo3::types::PyAnyMethods::getattr(obj.as_any(), ::pyo3::intern!(py, "name"))
                    {
                        if let ::std::result::Result::Ok(member_name) =
                            ::pyo3::types::PyAnyMethods::extract::<::std::string::String>(&name_attr)
                        {
                            if let ::std::result::Result::Ok(value) = Self::from_py_name(&member_name) {
                                return ::std::result::Result::Ok(value);
                            }
                        }
                    }
                    // String-valued fallback: some runtimes expose the member as a bare `str`.
                    if let ::std::result::Result::Ok(name) =
                        ::pyo3::types::PyAnyMethods::extract::<::std::string::String>(obj.as_any())
                    {
                        if let ::std::result::Result::Ok(value) = Self::from_py_name(&name) {
                            return ::std::result::Result::Ok(value);
                        }
                    }
                    ::std::result::Result::Err(::pyo3::exceptions::PyTypeError::new_err(
                        ::std::format!(
                            "expected a member (or member name) of Python enum '{}'",
                            #object_name
                        ),
                    ))
                }
            }

            #[automatically_derived]
            impl<'py> ::pyo3::IntoPyObject<'py> for #enum_ident {
                type Target = ::pyo3::types::PyAny;
                type Output = ::pyo3::Bound<'py, ::pyo3::types::PyAny>;
                type Error = ::pyo3::PyErr;

                fn into_pyobject(
                    self,
                    py: ::pyo3::marker::Python<'py>,
                ) -> ::std::result::Result<::pyo3::Bound<'py, ::pyo3::types::PyAny>, ::pyo3::PyErr> {
                    self.into_py_any(py)
                }
            }

            #[automatically_derived]
            impl<'a, 'py> ::pyo3::IntoPyObject<'py> for &'a #enum_ident {
                type Target = ::pyo3::types::PyAny;
                type Output = ::pyo3::Bound<'py, ::pyo3::types::PyAny>;
                type Error = ::pyo3::PyErr;

                fn into_pyobject(
                    self,
                    py: ::pyo3::marker::Python<'py>,
                ) -> ::std::result::Result<::pyo3::Bound<'py, ::pyo3::types::PyAny>, ::pyo3::PyErr> {
                    (*self).into_py_any(py)
                }
            }
        });

        Ok(output)
    }

    pub(crate) fn report(&self) -> EnumReport {
        EnumReport {
            name: self.name.to_py(),
            kind: match self.kind {
                PyEnumKind::Enum => "Enum",
                PyEnumKind::IntEnum => "IntEnum",
                PyEnumKind::StrEnum => "StrEnum",
            }
            .to_owned(),
            variants: self
                .variants
                .iter()
                .map(|variant| EnumVariantReport {
                    python_name: variant.py_name.clone(),
                    rust_name: variant.rust_ident.as_rs().to_owned(),
                    value_repr: variant.value_repr.clone(),
                })
                .collect(),
            aliases: self
                .aliases
                .iter()
                .map(|alias| EnumAliasReport {
                    python_name: alias.py_name.clone(),
                    rust_name: alias.rust_ident.as_rs().to_owned(),
                    target_python_name: alias.target_py_name.clone(),
                    target_rust_name: alias.target_rust_ident.as_rs().to_owned(),
                    value_repr: alias.value_repr.clone(),
                })
                .collect(),
        }
    }

    fn classify_int_enum(
        class: &pyo3::Bound<pyo3::types::PyType>,
        enum_module: &pyo3::Bound<pyo3::types::PyModule>,
    ) -> Result<PyEnumKind> {
        let int_enum_type = enum_module.getattr(pyo3::intern!(class.py(), "IntEnum"))?;
        if class.is_subclass(int_enum_type.as_any())? {
            Ok(PyEnumKind::IntEnum)
        } else {
            Ok(PyEnumKind::Enum)
        }
    }
}

fn sanitize_variant_ident(py_name: &str) -> Option<Ident> {
    let mut rust_name = String::new();
    let mut uppercase_next = true;
    for c in py_name.chars() {
        if c.is_ascii_alphanumeric() {
            if rust_name.is_empty() && c.is_ascii_digit() {
                rust_name.push('V');
            }
            if uppercase_next {
                rust_name.push(c.to_ascii_uppercase());
                uppercase_next = false;
            } else {
                rust_name.push(c.to_ascii_lowercase());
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitize_variant_ident_upper_camel_cases_python_names() {
        assert_eq!(sanitize_variant_ident("RED").unwrap().as_rs(), "Red");
        assert_eq!(
            sanitize_variant_ident("rgb_array").unwrap().as_rs(),
            "RgbArray"
        );
        assert_eq!(sanitize_variant_ident("2d").unwrap().as_rs(), "V2d");
    }
}
