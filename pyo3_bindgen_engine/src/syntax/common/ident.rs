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
        if syn::parse_str::<syn::Ident>(value).is_ok() {
            value.to_owned()
        } else {
            format!("r#{value}")
        }
    }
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
}
