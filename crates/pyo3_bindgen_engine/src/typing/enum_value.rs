//! Emit checked Rust value wrappers for validated rich enum metadata.
//!
//! This leaf does not allocate names or choose fallback policy. Callers pass
//! the final Rust identifiers and a resolver path for class-backed families.

use crate::enum_metadata::{
    EnumFamily, EnumStorage, EnumValue, EnumValueEntry, FlagBoundary, MetadataSupport,
};
use proc_macro2::{Ident, TokenStream};
use quote::quote;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum EnumValueEmitError {
    UnsupportedBoundary,
    AllocationMismatch,
    MissingClassPath,
    UnexpectedClassPath,
    InvalidClassPath,
    InvalidValueDomain,
}

/// Python resolver components supplied by the core name/path planner.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PythonClassPath {
    pub(crate) module: String,
    pub(crate) attributes: Vec<String>,
}

#[derive(Debug, Clone)]
pub(crate) struct AllocatedEnumMember {
    pub(crate) python_name: String,
    pub(crate) rust_ident: Ident,
}

#[must_use = "enum value emission contains generated tokens"]
#[derive(Debug, Clone)]
pub(crate) struct EnumValueEmission {
    pub(crate) tokens: TokenStream,
}

/// Emit one validated enum value wrapper using caller-allocated Rust names.
pub(crate) fn emit(
    entry: &EnumValueEntry,
    type_ident: &Ident,
    allocated_members: &[AllocatedEnumMember],
    class_path: Option<&PythonClassPath>,
) -> Result<EnumValueEmission, EnumValueEmitError> {
    if entry.support == MetadataSupport::UnsupportedBoundary {
        return Err(EnumValueEmitError::UnsupportedBoundary);
    }
    if entry.members.len() != allocated_members.len() {
        return Err(EnumValueEmitError::AllocationMismatch);
    }
    let canonical_members = check_member_allocations(entry, allocated_members)?;
    let member_idents = allocated_members
        .iter()
        .map(|member| member.rust_ident.clone())
        .collect::<Vec<_>>();

    let tokens = match (&entry.family, entry.storage, class_path) {
        (EnumFamily::FlagBits { boundary, .. }, EnumStorage::U64, Some(class_path)) => {
            if matches!(boundary, FlagBoundary::Conform | FlagBoundary::Eject) {
                return Err(EnumValueEmitError::UnsupportedBoundary);
            }
            check_class_path(class_path)?;
            emit_numeric(
                entry,
                type_ident,
                &member_idents,
                &canonical_members,
                class_path,
                Scalar::U64,
                true,
                *boundary,
            )?
        }
        (EnumFamily::OpenInteger, EnumStorage::I64, Some(class_path)) => {
            check_class_path(class_path)?;
            emit_numeric(
                entry,
                type_ident,
                &member_idents,
                &canonical_members,
                class_path,
                Scalar::I64,
                false,
                FlagBoundary::Strict,
            )?
        }
        (EnumFamily::OpenInteger, EnumStorage::U64, Some(class_path)) => {
            check_class_path(class_path)?;
            emit_numeric(
                entry,
                type_ident,
                &member_idents,
                &canonical_members,
                class_path,
                Scalar::U64,
                false,
                FlagBoundary::Strict,
            )?
        }
        (EnumFamily::OpenString, EnumStorage::String, None) => {
            emit_string(entry, type_ident, &member_idents, &canonical_members)?
        }
        (EnumFamily::FlagBits { .. } | EnumFamily::OpenInteger, _, None) => {
            return Err(EnumValueEmitError::MissingClassPath);
        }
        (EnumFamily::OpenString, EnumStorage::String, Some(_)) => {
            return Err(EnumValueEmitError::UnexpectedClassPath);
        }
        _ => return Err(EnumValueEmitError::InvalidValueDomain),
    };

    Ok(EnumValueEmission { tokens })
}

#[derive(Clone, Copy)]
enum Scalar {
    I64,
    U64,
}

impl Scalar {
    fn rust_type(self) -> TokenStream {
        match self {
            Self::I64 => quote!(::core::primitive::i64),
            Self::U64 => quote!(::core::primitive::u64),
        }
    }

    fn value(self, value: &EnumValue) -> Result<TokenStream, EnumValueEmitError> {
        let EnumValue::Integer {
            negative,
            magnitude,
        } = value
        else {
            return Err(EnumValueEmitError::InvalidValueDomain);
        };
        match self {
            Self::U64 if !negative => Ok(quote!(#magnitude)),
            Self::I64 => {
                let signed = if *negative {
                    if *magnitude == (i64::MAX as u64) + 1 {
                        i64::MIN
                    } else {
                        -i64::try_from(*magnitude)
                            .map_err(|_| EnumValueEmitError::InvalidValueDomain)?
                    }
                } else {
                    i64::try_from(*magnitude).map_err(|_| EnumValueEmitError::InvalidValueDomain)?
                };
                Ok(quote!(#signed))
            }
            Self::U64 => Err(EnumValueEmitError::InvalidValueDomain),
        }
    }
}

fn check_member_allocations(
    entry: &EnumValueEntry,
    allocated: &[AllocatedEnumMember],
) -> Result<BTreeMap<String, Ident>, EnumValueEmitError> {
    let reserved = match &entry.family {
        EnumFamily::FlagBits { .. } | EnumFamily::OpenInteger => {
            ["from_value", "value", "from_py", "into_py"].as_slice()
        }
        EnumFamily::OpenString => {
            ["from_value", "value", "into_value", "from_py", "into_py"].as_slice()
        }
    };
    let mut names = reserved
        .iter()
        .map(|name| (*name).to_owned())
        .collect::<BTreeSet<_>>();
    for (member, allocation) in entry.members.iter().zip(allocated) {
        if member.name != allocation.python_name {
            return Err(EnumValueEmitError::AllocationMismatch);
        }
        if !names.insert(normalize_ident(&allocation.rust_ident)) {
            return Err(EnumValueEmitError::AllocationMismatch);
        }
    }
    let mut canonical_members = BTreeMap::new();
    for (member, allocation) in entry.members.iter().zip(allocated) {
        if let Some(target) = &member.alias_of {
            if !canonical_members.contains_key(target.as_str()) {
                return Err(EnumValueEmitError::AllocationMismatch);
            }
        } else if canonical_members
            .insert(member.name.clone(), allocation.rust_ident.clone())
            .is_some()
        {
            return Err(EnumValueEmitError::AllocationMismatch);
        }
    }
    for member in &entry.members {
        if member.alias_of.is_none() {
            let _ = match entry.storage {
                EnumStorage::U64 => Scalar::U64.value(&member.value)?,
                EnumStorage::I64 => Scalar::I64.value(&member.value)?,
                EnumStorage::String => match &member.value {
                    EnumValue::String(value) => quote!(#value),
                    EnumValue::Integer { .. } => {
                        return Err(EnumValueEmitError::InvalidValueDomain);
                    }
                },
            };
        }
    }
    Ok(canonical_members)
}

fn normalize_ident(ident: &Ident) -> String {
    let rendered = ident.to_string();
    if let Some(stripped) = rendered.strip_prefix("r#") {
        stripped.to_owned()
    } else {
        rendered
    }
}

fn check_class_path(path: &PythonClassPath) -> Result<(), EnumValueEmitError> {
    if path.module.is_empty()
        || path.module.contains('\0')
        || path.module.split('.').any(str::is_empty)
        || path.attributes.is_empty()
        || path.attributes.iter().any(|attribute| {
            attribute.is_empty() || attribute.contains('\0') || attribute.contains('.')
        })
    {
        return Err(EnumValueEmitError::InvalidClassPath);
    }
    Ok(())
}

fn class_expression(path: &PythonClassPath) -> TokenStream {
    let module = &path.module;
    let attrs = &path.attributes;
    quote! {
        {
            let mut __pyo3_bindgen_class: ::pyo3::Bound<'_, ::pyo3::types::PyAny> =
                py.import(#module)?.into_any();
            #( __pyo3_bindgen_class = ::pyo3::types::PyAnyMethods::getattr(&__pyo3_bindgen_class, #attrs)?; )*
            __pyo3_bindgen_class
        }
    }
}

// Keep independently validated enum emission inputs explicit at this boundary.
#[expect(clippy::too_many_arguments)]
fn emit_numeric(
    entry: &EnumValueEntry,
    type_ident: &Ident,
    member_idents: &[Ident],
    canonical_members: &BTreeMap<String, Ident>,
    class_path: &PythonClassPath,
    scalar: Scalar,
    is_flag: bool,
    boundary: FlagBoundary,
) -> Result<TokenStream, EnumValueEmitError> {
    if matches!(boundary, FlagBoundary::Conform | FlagBoundary::Eject) {
        return Err(EnumValueEmitError::UnsupportedBoundary);
    }
    let scalar_ty = scalar.rust_type();
    let class = class_expression(class_path);
    let mut constants = TokenStream::new();
    for (member, ident) in entry.members.iter().zip(member_idents) {
        if let Some(target) = &member.alias_of {
            let target_ident = canonical_members
                .get(target)
                .ok_or(EnumValueEmitError::AllocationMismatch)?;
            constants.extend(quote! { pub const #ident: Self = Self::#target_ident; });
        } else {
            let value = scalar.value(&member.value)?;
            constants.extend(quote! { pub const #ident: Self = Self(#value); });
        }
    }

    let bit_ops = if is_flag {
        quote! {
            impl ::core::ops::BitOr for #type_ident { type Output = Self; fn bitor(self, rhs: Self) -> Self { Self(self.0 | rhs.0) } }
            impl ::core::ops::BitAnd for #type_ident { type Output = Self; fn bitand(self, rhs: Self) -> Self { Self(self.0 & rhs.0) } }
            impl ::core::ops::BitXor for #type_ident { type Output = Self; fn bitxor(self, rhs: Self) -> Self { Self(self.0 ^ rhs.0) } }
            impl ::core::ops::BitOrAssign for #type_ident { fn bitor_assign(&mut self, rhs: Self) { self.0 |= rhs.0; } }
            impl ::core::ops::BitAndAssign for #type_ident { fn bitand_assign(&mut self, rhs: Self) { self.0 &= rhs.0; } }
            impl ::core::ops::BitXorAssign for #type_ident { fn bitxor_assign(&mut self, rhs: Self) { self.0 ^= rhs.0; } }
        }
    } else {
        TokenStream::new()
    };

    Ok(quote! {
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
        pub struct #type_ident(#scalar_ty);

        impl #type_ident {
            #constants
            pub const fn from_value(value: #scalar_ty) -> Self { Self(value) }
            pub const fn value(self) -> #scalar_ty { self.0 }

            pub fn from_py(value: &::pyo3::Bound<'_, ::pyo3::types::PyAny>) -> ::pyo3::PyResult<Self> {
                let py = value.py();
                let expected_type = #class;
                if !::pyo3::types::PyAnyMethods::is_instance(value, &expected_type)? {
                    return ::core::result::Result::Err(::pyo3::exceptions::PyTypeError::new_err("unexpected Python enum class"));
                }
                let raw = ::pyo3::types::PyAnyMethods::getattr(value, ::pyo3::intern!(py, "value"))?;
                if !::pyo3::types::PyAnyMethods::is_exact_instance_of::<::pyo3::types::PyInt>(&raw) {
                    return ::core::result::Result::Err(::pyo3::exceptions::PyTypeError::new_err("Python enum value is not an exact int"));
                }
                ::core::result::Result::Ok(Self(::pyo3::types::PyAnyMethods::extract::<#scalar_ty>(&raw)?))
            }

            pub fn into_py<'py>(self, py: ::pyo3::Python<'py>) -> ::pyo3::PyResult<::pyo3::Bound<'py, ::pyo3::types::PyAny>> {
                let enum_type = #class;
                let py_value = ::pyo3::types::PyAnyMethods::call1(&enum_type, (self.0,))?;
                if !::pyo3::types::PyAnyMethods::is_instance(&py_value, &enum_type)? {
                    return ::core::result::Result::Err(::pyo3::exceptions::PyTypeError::new_err("Python enum constructor returned a different type"));
                }
                let raw = ::pyo3::types::PyAnyMethods::getattr(&py_value, ::pyo3::intern!(py, "value"))?;
                if !::pyo3::types::PyAnyMethods::is_exact_instance_of::<::pyo3::types::PyInt>(&raw) {
                    return ::core::result::Result::Err(::pyo3::exceptions::PyTypeError::new_err("Python enum value is not an exact int"));
                }
                let checked = ::pyo3::types::PyAnyMethods::extract::<#scalar_ty>(&raw)?;
                if checked != self.0 {
                    return ::core::result::Result::Err(::pyo3::exceptions::PyTypeError::new_err("Python enum constructor changed the value"));
                }
                ::core::result::Result::Ok(py_value)
            }
        }

        #bit_ops

        impl<'py> ::pyo3::FromPyObject<'_, 'py> for #type_ident {
            type Error = ::pyo3::PyErr;
            fn extract(obj: ::pyo3::Borrowed<'_, 'py, ::pyo3::types::PyAny>) -> ::pyo3::PyResult<Self> {
                Self::from_py(obj.as_any())
            }
        }

        impl<'py> ::pyo3::IntoPyObject<'py> for #type_ident {
            type Target = ::pyo3::types::PyAny;
            type Output = ::pyo3::Bound<'py, ::pyo3::types::PyAny>;
            type Error = ::pyo3::PyErr;
            fn into_pyobject(self, py: ::pyo3::Python<'py>) -> ::pyo3::PyResult<Self::Output> { self.into_py(py) }
        }

        impl<'a, 'py> ::pyo3::IntoPyObject<'py> for &'a #type_ident {
            type Target = ::pyo3::types::PyAny;
            type Output = ::pyo3::Bound<'py, ::pyo3::types::PyAny>;
            type Error = ::pyo3::PyErr;
            fn into_pyobject(self, py: ::pyo3::Python<'py>) -> ::pyo3::PyResult<Self::Output> { (*self).into_py(py) }
        }
    })
}

fn emit_string(
    entry: &EnumValueEntry,
    type_ident: &Ident,
    member_idents: &[Ident],
    canonical_members: &BTreeMap<String, Ident>,
) -> Result<TokenStream, EnumValueEmitError> {
    let mut constants = TokenStream::new();
    for (member, ident) in entry.members.iter().zip(member_idents) {
        if let Some(target) = &member.alias_of {
            let target_ident = canonical_members
                .get(target)
                .ok_or(EnumValueEmitError::AllocationMismatch)?;
            constants.extend(quote! { pub const #ident: Self = Self::#target_ident; });
        } else if let EnumValue::String(value) = &member.value {
            constants.extend(
                quote! { pub const #ident: Self = Self(::std::borrow::Cow::Borrowed(#value)); },
            );
        } else {
            return Err(EnumValueEmitError::InvalidValueDomain);
        }
    }
    Ok(quote! {
        #[derive(Clone, Debug, PartialEq, Eq, Hash)]
        pub struct #type_ident(::std::borrow::Cow<'static, ::core::primitive::str>);

        impl #type_ident {
            #constants
            pub fn from_value(value: ::std::string::String) -> Self { Self(::std::borrow::Cow::Owned(value)) }
            pub fn value(&self) -> &::core::primitive::str { self.0.as_ref() }
            pub fn into_value(self) -> ::std::string::String { self.0.into_owned() }
            pub fn from_py(value: &::pyo3::Bound<'_, ::pyo3::types::PyAny>) -> ::pyo3::PyResult<Self> {
                ::core::result::Result::Ok(Self::from_value(::pyo3::types::PyAnyMethods::extract::<::std::string::String>(value)?))
            }
            pub fn into_py<'py>(self, py: ::pyo3::Python<'py>) -> ::pyo3::PyResult<::pyo3::Bound<'py, ::pyo3::types::PyAny>> {
                ::core::result::Result::Ok(::pyo3::types::PyString::new(py, self.0.as_ref()).into_any())
            }
        }

        impl<'py> ::pyo3::FromPyObject<'_, 'py> for #type_ident {
            type Error = ::pyo3::PyErr;
            fn extract(obj: ::pyo3::Borrowed<'_, 'py, ::pyo3::types::PyAny>) -> ::pyo3::PyResult<Self> {
                Self::from_py(obj.as_any())
            }
        }
        impl<'py> ::pyo3::IntoPyObject<'py> for #type_ident {
            type Target = ::pyo3::types::PyAny;
            type Output = ::pyo3::Bound<'py, ::pyo3::types::PyAny>;
            type Error = ::pyo3::PyErr;
            fn into_pyobject(self, py: ::pyo3::Python<'py>) -> ::pyo3::PyResult<Self::Output> { self.into_py(py) }
        }
        impl<'a, 'py> ::pyo3::IntoPyObject<'py> for &'a #type_ident {
            type Target = ::pyo3::types::PyAny;
            type Output = ::pyo3::Bound<'py, ::pyo3::types::PyAny>;
            type Error = ::pyo3::PyErr;
            fn into_pyobject(self, py: ::pyo3::Python<'py>) -> ::pyo3::PyResult<Self::Output> {
                ::core::result::Result::Ok(::pyo3::types::PyString::new(py, self.0.as_ref()).into_any())
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use proc_macro2::Span;

    #[test]
    fn raw_member_ident_collides_with_its_normalized_spelling() {
        let entry = EnumValueEntry {
            path: "fixture.Mode".to_owned(),
            family: EnumFamily::OpenInteger,
            storage: EnumStorage::I64,
            members: vec![
                crate::enum_metadata::EnumMember {
                    name: "FIRST".to_owned(),
                    value: EnumValue::Integer {
                        negative: false,
                        magnitude: 1,
                    },
                    alias_of: None,
                },
                crate::enum_metadata::EnumMember {
                    name: "SECOND".to_owned(),
                    value: EnumValue::Integer {
                        negative: false,
                        magnitude: 2,
                    },
                    alias_of: None,
                },
            ],
            support: MetadataSupport::Supported,
        };
        let allocated = [
            AllocatedEnumMember {
                python_name: "FIRST".to_owned(),
                rust_ident: Ident::new("foo", Span::call_site()),
            },
            AllocatedEnumMember {
                python_name: "SECOND".to_owned(),
                rust_ident: syn::parse_str("r#foo").expect("valid raw identifier for foo"),
            },
        ];

        assert_eq!(
            check_member_allocations(&entry, &allocated),
            Err(EnumValueEmitError::AllocationMismatch)
        );
    }
}
