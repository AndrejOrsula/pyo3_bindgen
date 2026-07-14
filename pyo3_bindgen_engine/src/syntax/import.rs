use super::Path;
use crate::Result;

#[derive(Debug, Clone, PartialEq, Eq, Hash, serde::Serialize)]
pub struct Import {
    pub origin: Path,
    pub target: Path,
    pub import_type: ImportType,
}

impl Import {
    pub fn new(origin: Path, target: Path) -> Self {
        let import_type = ImportType::from_paths(&origin, &target);
        Self {
            origin,
            target,
            import_type,
        }
    }

    pub fn is_external(&self) -> bool {
        self.import_type == ImportType::ExternalImport
    }

    pub(crate) fn is_generated_reexport(&self) -> bool {
        self.import_type == ImportType::SubmoduleReexport && self.origin != self.target
    }

    pub fn generate(
        &self,
        owner_rust_path: &Path,
        emitted_origin: &Path,
        alias: &syn::Ident,
    ) -> Result<proc_macro2::TokenStream> {
        // For now, we only generate imports for submodule reexports
        if self.import_type != ImportType::SubmoduleReexport {
            return Ok(proc_macro2::TokenStream::new());
        }

        // Skip identity imports
        if self.origin == self.target {
            return Ok(proc_macro2::TokenStream::new());
        }

        // Determine the visibility of the import based on its type
        let visibility = match self.import_type {
            ImportType::ExternalImport | ImportType::PackageReexport => {
                proc_macro2::TokenStream::new()
            }
            ImportType::SubmoduleReexport => quote::quote! { pub },
        };

        // Generate the path to the target module
        let relative_path: std::result::Result<syn::Path, _> =
            owner_rust_path.relative_to(emitted_origin, true).try_into();
        if let Ok(relative_path) = relative_path {
            // Use alias for the target module if it has a different name than the last segment of its path
            let emitted_name: syn::Ident = emitted_origin.name().try_into()?;
            let maybe_alias = if emitted_name == *alias {
                proc_macro2::TokenStream::new()
            } else {
                quote::quote! { as #alias }
            };

            Ok(quote::quote! {
                #visibility use #relative_path #maybe_alias;
            })
        } else {
            Ok(proc_macro2::TokenStream::new())
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize)]
pub enum ImportType {
    ExternalImport,
    PackageReexport,
    SubmoduleReexport,
}

impl ImportType {
    fn from_paths(origin: &Path, target: &Path) -> Self {
        let is_package_reexport = target
            .root()
            .is_some_and(|root_module| origin.starts_with(&root_module));
        let is_submodule_reexport = is_package_reexport
            && target
                .parent()
                .is_some_and(|parent_module| origin.starts_with(&parent_module));
        match (is_package_reexport, is_submodule_reexport) {
            (false, false) => Self::ExternalImport,
            (true, false) => Self::PackageReexport,
            (true, true) => Self::SubmoduleReexport,
            _ => unreachable!(),
        }
    }
}
