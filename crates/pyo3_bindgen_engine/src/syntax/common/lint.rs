//! The lint levels of generated items.

use proc_macro2::TokenStream;

/// Allows every lint that generated items could trigger in a consumer crate.
///
/// Generated bindings must not impose the consumer's lint policy: Python spellings are
/// preserved, many Python items lack docstrings, docstring text is not Markdown, and
/// generated paths are fully qualified. Each top-level module carries this allowance,
/// as does each generation-global support item emitted beside those modules.
#[must_use]
pub(crate) fn lint_allowance() -> TokenStream {
    quote::quote! {
        #[allow(
            clippy::all,
            clippy::nursery,
            clippy::pedantic,
            clippy::restriction,
            missing_docs,
            non_camel_case_types,
            non_snake_case,
            non_upper_case_globals,
            rustdoc::all,
            unused
        )]
    }
}
