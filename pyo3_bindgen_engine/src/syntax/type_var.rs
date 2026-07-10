use super::{Ident, Path};
use crate::{report::GenerationDiagnostic, Config, Result};

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct TypeVar {
    pub name: Path,
}

impl TypeVar {
    pub fn new(name: Path) -> Self {
        Self { name }
    }

    /// Construct a [`TypeVar`] from a generic IR name string with zero `pyo3` usage.
    pub fn from_ir(name: &str) -> Self {
        Self::new(Path::from_py(name))
    }

    pub fn generate(
        &self,
        _cfg: &Config,
        diagnostics: &mut Vec<GenerationDiagnostic>,
    ) -> Result<proc_macro2::TokenStream> {
        let typevar_ident: syn::Ident = {
            let name = self.name.name();
            if let Ok(ident) = name.try_into() {
                ident
            } else {
                // Sanitize the type variable name
                let new_name = Ident::from_py(&format!(
                    "t_{}",
                    name.as_py().replace(|c: char| !c.is_alphanumeric(), "_")
                ));
                if let Ok(sanitized_ident) = new_name.clone().try_into() {
                    crate::report::warn(
                        diagnostics,
                        "type_var_invalid_ident_renamed",
                        self.name.to_py(),
                        format!(
                            "Type variable '{}' is an invalid Rust ident for a type alias name. Renamed to '{}'.",
                            self.name,
                            self.name.parent().unwrap_or_default().join(&new_name.into())
                        ),
                    );
                    sanitized_ident
                } else {
                    crate::report::warn(
                        diagnostics,
                        "type_var_invalid_ident_skipped",
                        self.name.to_py(),
                        format!(
                            "Type variable '{}' is an invalid Rust ident for a type alias name. Renaming failed. Bindings will not be generated.",
                            self.name
                        ),
                    );
                    return Ok(proc_macro2::TokenStream::new());
                }
            }
        };
        Ok(quote::quote! {
            pub type #typevar_ident = ::pyo3::types::PyAny;
        })
    }
}
