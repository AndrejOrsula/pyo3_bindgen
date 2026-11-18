//! Pure construction, formatting, and content access for generated artifacts.
//!
//! This module performs no filesystem or publication operations. The public artifact
//! types remain defined in the parent module so their existing identities and compatibility
//! re-exports do not change. Filesystem checks, replacement, and durability adapters live in the
//! private `write` implementation leaf.

use super::{RustArtifact, TextArtifact};
use crate::{PyBindgenResult, report};
use proc_macro2::TokenStream;

impl TextArtifact {
    /// Construct an artifact from UTF-8 text.
    #[must_use = "the artifact must be retained or published"]
    pub fn new(contents: impl Into<String>) -> Self {
        Self {
            contents: contents.into(),
        }
    }

    /// Return the artifact contents.
    #[must_use]
    pub fn contents(&self) -> &str {
        &self.contents
    }

    /// Return the artifact contents as bytes.
    #[must_use]
    pub fn bytes(&self) -> &[u8] {
        self.contents.as_bytes()
    }

    /// Return the artifact size in bytes.
    #[must_use]
    pub fn len(&self) -> usize {
        self.contents.len()
    }

    /// Return whether the artifact is empty.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.contents.is_empty()
    }

    /// Return the stable content hash used by generation reports.
    #[must_use]
    pub fn hash(&self) -> String {
        report::stable_hash(self.bytes())
    }
}

impl AsRef<str> for TextArtifact {
    fn as_ref(&self) -> &str {
        self.contents()
    }
}

impl RustArtifact {
    /// Parse and canonically format generated Rust tokens.
    ///
    /// Deliberately single-threaded, and it must stay that way. Sharding the crate across
    /// threads was measured and rejected on three independent grounds:
    /// 1. Real targets carry 4-10 top-level items with essentially all mass inside one
    ///    `pub mod`, so a depth-0 split is byte-identical but buys no parallelism at all.
    /// 2. `prettyplease`'s line breaking is depth-sensitive (margin 89, indent 4), so
    ///    formatting a *nested* item standalone and re-indenting it is **not**
    ///    byte-identical -- any signature whose rendered width lands in the band
    ///    `(89 - 4 * depth, 89]` wraps differently in place than it does in isolation.
    /// 3. `proc_macro2::TokenStream` and `syn`'s AST types are `!Send`, so every shard
    ///    boundary would additionally cost a full `String` round-trip.
    ///
    /// # Errors
    ///
    /// The error reports that the token stream cannot be parsed as a Rust item file.
    pub fn from_tokens(tokens: TokenStream) -> PyBindgenResult<Self> {
        let file = syn::parse2(tokens)?;
        let formatted = prettyplease::unparse(&file);
        let mut text = String::with_capacity(formatted.len());
        for line in formatted.split_inclusive('\n') {
            let trimmed = line.trim_start();
            if trimmed == "__pyo3_bindgen_internal_safety_comment_marker!();\n" {
                let indent = &line[..line.len() - trimmed.len()];
                text.push_str(indent);
                text.push_str("// SAFETY: both types are transparent wrappers around the same Py<PyAny>; the cast preserves layout and the borrow remains valid.\n");
            } else {
                text.push_str(line);
            }
        }
        Ok(Self {
            text: TextArtifact::new(text),
        })
    }

    /// Return the formatted Rust source.
    #[must_use]
    pub fn contents(&self) -> &str {
        self.text.contents()
    }

    /// Borrow the exact formatted bytes as text, without parsing or copying.
    #[must_use]
    pub const fn as_text(&self) -> &TextArtifact {
        &self.text
    }

    /// Return the formatted Rust source as bytes.
    #[must_use]
    pub fn bytes(&self) -> &[u8] {
        self.text.bytes()
    }

    /// Return the formatted source size in bytes.
    #[must_use]
    pub fn len(&self) -> usize {
        self.text.len()
    }

    /// Return whether the formatted source is empty.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.text.is_empty()
    }

    /// Return the stable hash of the formatted source.
    #[must_use]
    pub fn hash(&self) -> String {
        self.text.hash()
    }
}

impl AsRef<str> for RustArtifact {
    fn as_ref(&self) -> &str {
        self.contents()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_value_operations_are_filesystem_free() {
        let artifact = TextArtifact::new("héllo");

        assert_eq!(artifact.contents(), "héllo");
        assert_eq!(artifact.bytes(), "héllo".as_bytes());
        assert_eq!(artifact.len(), "héllo".len());
        assert!(!artifact.is_empty());
        assert_eq!(artifact.hash(), report::stable_hash(artifact.bytes()));
        assert_eq!(AsRef::<str>::as_ref(&artifact), "héllo");
    }

    #[test]
    fn rust_value_operations_preserve_canonical_format_and_hash() {
        let artifact = RustArtifact::from_tokens(quote::quote! {
            pub fn value() -> i32 { 1 }
        })
        .expect("valid Rust tokens must format");

        assert_eq!(artifact.contents(), "pub fn value() -> i32 {\n    1\n}\n");
        assert_eq!(artifact.bytes(), artifact.contents().as_bytes());
        assert_eq!(artifact.len(), artifact.contents().len());
        assert!(!artifact.is_empty());
        assert_eq!(artifact.hash(), report::stable_hash(artifact.bytes()));
        assert_eq!(AsRef::<str>::as_ref(&artifact), artifact.contents());
    }

    #[test]
    fn rust_value_construction_keeps_parse_errors() {
        let error = RustArtifact::from_tokens(quote::quote! { pub fn broken() -> })
            .expect_err("malformed tokens must remain a value-construction error");

        assert!(matches!(error, crate::PyBindgenError::SynError(_)));
    }

    #[test]
    fn safety_rationale_is_emitted_only_for_explicit_generator_marker() {
        let artifact = RustArtifact::from_tokens(quote::quote! {
            fn generated() {
                __pyo3_bindgen_internal_safety_comment_marker!();
                unsafe { generated_cast() };
            }
            fn unrelated() {
                unsafe { unrelated_cast() };
            }
        })
        .expect("valid Rust tokens must format");

        assert_eq!(artifact.contents().matches("// SAFETY:").count(), 1);
        assert!(artifact.contents().contains(
            "    // SAFETY: both types are transparent wrappers around the same Py<PyAny>; the cast preserves layout and the borrow remains valid.\n    unsafe { generated_cast() };"
        ), "unexpected formatted source: {}", artifact.contents());
        assert!(artifact.contents().contains("unsafe { unrelated_cast() };"));
        assert!(
            !artifact
                .contents()
                .contains("__pyo3_bindgen_internal_safety_comment_marker")
        );
    }

    #[test]
    fn empty_values_keep_empty_bytes_and_the_stable_empty_hash() {
        let text = TextArtifact::new("");
        let rust = RustArtifact::from_tokens(TokenStream::new())
            .expect("an empty token stream parses as an empty Rust file");
        for (contents, bytes, length, empty, hash) in [
            (
                text.contents(),
                text.bytes(),
                text.len(),
                text.is_empty(),
                text.hash(),
            ),
            (
                rust.contents(),
                rust.bytes(),
                rust.len(),
                rust.is_empty(),
                rust.hash(),
            ),
        ] {
            assert_eq!(contents, "");
            assert_eq!((bytes).len(), 0);
            assert_eq!(length, 0);
            assert!(empty);
            assert_eq!(hash, report::stable_hash(b""));
        }
    }
}
