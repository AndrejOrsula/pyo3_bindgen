//! The interpreter-token lifetime of generated callables.

use proc_macro2::{TokenStream, TokenTree};

/// The generic parameters and `Python` token lifetime of a generated callable.
///
/// The callable names `'py` only when a parameter type or its result type borrows
/// that lifetime; generated bodies never name it. Otherwise the token is
/// `Python<'_>`, which declares the same late-bound lifetime without a generic
/// parameter that rustc's `single_use_lifetimes` and Clippy's
/// `elidable_lifetime_names` would report in consumers.
pub(crate) struct PyLifetime {
    /// `<'py>`, or nothing when the lifetime is elided.
    pub(crate) generics: TokenStream,
    /// `'py`, or `'_` when the lifetime is elided.
    pub(crate) lifetime: TokenStream,
}

impl PyLifetime {
    /// Names `'py` when any of `uses` mentions it.
    #[must_use]
    pub(crate) fn for_uses<'a>(uses: impl IntoIterator<Item = &'a TokenStream>) -> Self {
        if uses.into_iter().any(mentions_py_lifetime) {
            Self {
                generics: quote::quote!(<'py>),
                lifetime: quote::quote!('py),
            }
        } else {
            Self {
                generics: TokenStream::new(),
                lifetime: quote::quote!('_),
            }
        }
    }
}

/// Whether `tokens` contain the lifetime `'py` at any nesting depth.
fn mentions_py_lifetime(tokens: &TokenStream) -> bool {
    let mut tokens = tokens.clone().into_iter().peekable();
    while let Some(token) = tokens.next() {
        match token {
            TokenTree::Group(group) if mentions_py_lifetime(&group.stream()) => return true,
            TokenTree::Punct(punct)
                if punct.as_char() == '\''
                    && matches!(tokens.peek(), Some(TokenTree::Ident(ident)) if ident == "py") =>
            {
                return true;
            }
            _ => {}
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_py_only_when_another_token_borrows_it() {
        let owned = quote::quote!(::pyo3::PyResult<::std::string::String>);
        let nested = quote::quote!(::std::vec::Vec<(::pyo3::Bound<'py, ::pyo3::PyAny>,)>);
        let other = quote::quote!(&'a ::core::primitive::str);
        let character = quote::quote!('p');

        let elided = PyLifetime::for_uses([&owned, &other, &character]);
        assert!(elided.generics.is_empty());
        assert_eq!(elided.lifetime.to_string(), quote::quote!('_).to_string());

        let named = PyLifetime::for_uses([&owned, &nested]);
        assert_eq!(named.generics.to_string(), quote::quote!(<'py>).to_string());
        assert_eq!(named.lifetime.to_string(), quote::quote!('py).to_string());
    }
}
