#[derive(Debug, Clone)]
pub struct Ident {
    /// The Rust-side spelling: a valid Rust identifier (a `r#`-escaped raw
    /// identifier if the Python name collides with a Rust keyword) used for the
    /// actual generated token / binding name.
    rs: String,
    /// Overrides the Python-facing spelling (`as_py()`/`Display`) independently of
    /// `rs`, for the rare case where the two must diverge by more than a `r#`
    /// prefix -- e.g. a real Python parameter literally named `_` whose Rust
    /// binding must become a distinct synthetic identifier (`_arg0`) while calls
    /// back into Python must still use the real name `_`. `None` means `as_py()`
    /// is derived from `rs` as usual (the ordinary `r#`-prefix-stripping case).
    py_override: Option<String>,
}

impl Ident {
    pub fn from_rs(value: &str) -> Self {
        debug_assert!(!value.is_empty());
        Self {
            rs: value.to_owned(),
            py_override: None,
        }
    }

    pub fn from_py(value: &str) -> Self {
        debug_assert!(!value.is_empty());
        Self {
            rs: Self::py_to_rs(value),
            py_override: None,
        }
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

    /// Construct an identifier whose Rust-side spelling (`as_rs()`) and
    /// Python-side spelling (`as_py()`) are independent strings, unlike the
    /// ordinary `r#`-prefix divergence (where `as_py()` is always `as_rs()` with
    /// the prefix stripped). `rs_name` must already be a valid Rust identifier;
    /// `py_name` is the real Python name that call sites (e.g. a keyword-argument
    /// name) must keep using, even though it is not the identifier actually bound
    /// in the generated Rust code.
    pub(crate) fn with_rs_override(py_name: &str, rs_name: &str) -> Self {
        debug_assert!(!py_name.is_empty());
        debug_assert!(!rs_name.is_empty());
        Self {
            rs: rs_name.to_owned(),
            py_override: Some(py_name.to_owned()),
        }
    }

    pub fn into_rs(self) -> String {
        self.rs
    }

    pub fn as_rs(&self) -> &str {
        &self.rs
    }

    pub fn as_py(&self) -> &str {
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
        // skip the comparatively costly `syn::parse_str` token parse. This runs on a very
        // hot path -- once per attribute name and once per dotted-path segment, i.e. tens
        // of thousands of times for a large module. Every other shape (non-ASCII/unicode
        // identifiers, raw `r#...` names, empty or otherwise odd input) defers to `syn` so
        // the emitted spelling stays byte-for-byte identical to the parser's own verdict.
        // The `ident_fast_path_matches_syn_parse` test locks this equivalence.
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

    /// Whether this identifier's Rust spelling (`as_rs()`) is one that
    /// `syn::parse_str::<syn::Path>` is *guaranteed* to accept as a single path
    /// segment, decided cheaply without invoking the tokenizer.
    ///
    /// Deliberately CONSERVATIVE: a `false` verdict only means "cannot cheaply
    /// prove acceptance", never "syn would reject it" -- the caller must fall back
    /// to the real parser on `false`. Over-accepting, by contrast, is unsound (it
    /// would let an unparseable path skip the eager check and later panic in
    /// [`super::super::module::LocalType::rust_path`]), so the rules below are a
    /// verified strict subset of syn's behavior (`syn` 2.0, cross-checked by
    /// `is_syn_parseable_is_a_subset_of_syn_parse` in `path.rs`):
    ///
    /// * A raw ident `r#rest` parses iff `rest` is a plain ASCII identifier and is
    ///   not one of the four spellings Rust forbids after `r#` (`_`, `crate`,
    ///   `self`, `Self`, `super`).
    /// * A bare segment parses iff it is a plain ASCII identifier other than the
    ///   reserved wildcard `_` and is *not* a keyword -- EXCEPT the four path
    ///   keywords `super`/`self`/`Self`/`crate`, which `syn` does accept as path
    ///   segments (unlike strict keywords such as `fn`/`type`, which it rejects
    ///   bare and which therefore fall through to the eager parser). Weak keywords
    ///   (`union`/`macro_rules`) are not in [`is_rust_keyword`] and are accepted
    ///   here, matching `syn`.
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

/// Whether `value` is a plain ASCII identifier (`[A-Za-z_][A-Za-z0-9_]*`). Such a string
/// is a valid Rust identifier exactly when it is not a keyword and not the lone wildcard
/// `_`, so `py_to_rs` can resolve it without invoking `syn`. Any non-ASCII identifier (a
/// unicode `XID_Start`/`XID_Continue` name) returns `false` and is left to `syn`.
fn is_plain_ascii_ident(value: &str) -> bool {
    let mut chars = value.chars();
    match chars.next() {
        Some(first) if first == '_' || first.is_ascii_alphabetic() => {}
        _ => return false,
    }
    chars.all(|c| c == '_' || c.is_ascii_alphanumeric())
}

/// Whether `value` is a Rust keyword that must be `r#`-escaped to be used as a bare
/// identifier. Covers the strict and reserved keyword sets (including the 2018 additions
/// `async`/`await`/`dyn`/`try` and the edition-2024 reserved `gen`); weak keywords such as
/// `union` and `macro_rules` are *not* included because they are valid identifiers.
/// `gen` is escaped unconditionally (`r#gen` is valid in every edition) so generated code
/// compiles in an edition-2024 downstream crate, even if the resolved `syn` still accepts a
/// bare `gen`.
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
        syn::parse_str::<syn::Ident>(&value.into_rs())
    }
}

impl TryFrom<&Ident> for syn::Ident {
    type Error = syn::Error;
    fn try_from(value: &Ident) -> Result<Self, Self::Error> {
        syn::parse_str::<syn::Ident>(value.as_rs())
    }
}

// `Eq`/`Hash`/`Ord` are implemented manually (rather than derived) so that identity
// is defined solely by the Rust-side spelling (`rs`); a Python-name override is
// generation-time display metadata, not part of what makes two identifiers "the
// same" for collision-detection/fingerprinting purposes. This also matches the
// behavior of the previous single-`String`-field representation exactly.
impl std::cmp::PartialEq for Ident {
    fn eq(&self, other: &Self) -> bool {
        self.rs == other.rs
    }
}

impl std::cmp::Eq for Ident {}

impl std::hash::Hash for Ident {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.rs.hash(state);
    }
}

impl std::cmp::PartialOrd for Ident {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl std::cmp::Ord for Ident {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        // Compare the inner Rust string so that `Ord` agrees with the derived
        // `Eq`/`Hash` (std requires `cmp == Equal` iff `==`).
        self.rs.cmp(&other.rs)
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

impl serde::Serialize for Ident {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        // Matches the previous derived single-field-newtype output byte-for-byte:
        // just the Rust-side spelling. Any Python-name override is generation-time
        // metadata that must not perturb serialized IR / fingerprint output.
        serializer.serialize_str(&self.rs)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_from_rs() {
        let ident = Ident::from_rs("ident");
        assert_eq!(ident.as_rs(), "ident");
        assert_eq!(ident.as_py(), "ident");
        assert_eq!(ident.into_rs(), "ident");
    }

    #[test]
    fn test_from_py() {
        let ident = Ident::from_py("ident");
        assert_eq!(ident.as_rs(), "ident");
        assert_eq!(ident.as_py(), "ident");
    }

    #[test]
    fn test_from_py_keyword() {
        let ident = Ident::from_py("struct");
        assert_eq!(ident.as_rs(), "r#struct");
        assert_eq!(ident.as_py(), "struct");
    }

    #[test]
    fn live_empty_identifier_is_rejected() {
        let error = Ident::try_from_py("", || "empty live identifier".to_owned()).unwrap_err();
        assert!(error.to_string().contains("empty live identifier"));
    }

    #[test]
    fn test_into_syn() {
        let ident = Ident::from_rs("ident");
        let _syn_ident: syn::Ident = (&ident).try_into().unwrap();
        let _syn_ident: syn::Ident = ident.try_into().unwrap();
    }

    /// The whole point of `with_rs_override`: the Rust-side and Python-side
    /// spellings must be able to diverge completely (not just by a `r#` prefix),
    /// so a synthetic Rust binding name never leaks into a real Python call.
    #[test]
    fn test_with_rs_override_diverges_spellings() {
        let ident = Ident::with_rs_override("_", "_arg0");
        assert_eq!(ident.as_rs(), "_arg0");
        assert_eq!(ident.as_py(), "_");
        assert_eq!(ident.to_string(), "_");
    }

    /// The `is_plain_ascii_ident`/`is_rust_keyword` fast path in `py_to_rs` must produce
    /// exactly what the previous unconditional `syn::parse_str` implementation did, for
    /// every input shape -- otherwise the emitted Rust spelling would drift. Cross-check
    /// the two against `syn` directly over a corpus covering every keyword (strict,
    /// reserved, 2018), weak keywords `syn` *accepts*, the wildcard `_`, plain/uppercase/
    /// digit-bearing identifiers, unicode identifiers, and malformed input.
    #[test]
    fn ident_fast_path_matches_syn_parse() {
        fn reference(value: &str) -> String {
            if syn::parse_str::<syn::Ident>(value).is_ok() {
                value.to_owned()
            } else {
                format!("r#{value}")
            }
        }

        // Every strict + reserved keyword (incl. the 2018 additions) that `syn` rejects.
        let keywords = "as break const continue crate dyn else enum extern false fn for if impl in let loop match mod move mut pub ref return self Self static struct super trait true type unsafe use where while async await abstract become box do final macro override priv typeof unsized virtual yield try";
        // Weak keywords `syn` accepts, plus ordinary identifiers (casing/digits/underscores),
        // near-keywords, and unicode identifiers -- all whitespace-free.
        let identifiers = "union macro_rules raw dyn2 unions _ __ _x _0 x_ value Value VALUE v1 camelCase snake_case T a z9 asx fnn retur selfish Selff boxed café naïve Ελληνικά переменная 変数 αβγ 1abc 3 r#foo";
        // Malformed / non-identifier inputs that cannot be whitespace-separated.
        let non_identifiers = ["foo-bar", "foo.bar", "foo bar", "a+b"];

        for value in keywords
            .split_whitespace()
            .chain(identifiers.split_whitespace())
            .chain(non_identifiers)
        {
            assert_eq!(
                Ident::from_py(value).as_rs(),
                reference(value),
                "py_to_rs fast path diverged from syn for {value:?}",
            );
        }
    }

    #[test]
    fn gen_keyword_is_raw_escaped_for_edition_2024() {
        // `gen` is a reserved keyword in Rust 2024: a bare `gen` item fails to compile in a
        // 2024 downstream crate. `r#gen` is valid in every edition, so it is always escaped --
        // independently of whether the resolved `syn` yet treats `gen` as a keyword.
        assert_eq!(Ident::from_py("gen").as_rs(), "r#gen");
    }
}
