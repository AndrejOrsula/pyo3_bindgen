use pyo3::types::PyAnyMethods;
use serde::{Deserialize, Serialize};
use std::{hash::Hasher, path::Path};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GenerationReport {
    pub generator: GeneratorMetadata,
    pub python: Option<PythonMetadata>,
    pub modules: Vec<ModuleReport>,
    pub diagnostics: Vec<GenerationDiagnostic>,
    pub outputs: Vec<OutputMetadata>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GeneratorMetadata {
    pub name: String,
    pub version: String,
    pub pyo3_version: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PythonMetadata {
    pub implementation: String,
    pub version: String,
    pub executable: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModuleReport {
    pub name: String,
    pub input_kind: String,
    pub input_hash: String,
    pub source_hash: Option<String>,
    /// Enum details for mirrors actually emitted into the Rust artifact.
    pub enums: Vec<EnumReport>,
    /// Items actually emitted after configuration, validation, renaming, and skips.
    pub counts: GeneratedCounts,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EnumReport {
    pub name: String,
    pub kind: String,
    pub variants: Vec<EnumVariantReport>,
    pub aliases: Vec<EnumAliasReport>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EnumVariantReport {
    pub python_name: String,
    pub rust_name: String,
    pub value_repr: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EnumAliasReport {
    pub python_name: String,
    pub rust_name: String,
    pub target_python_name: String,
    pub target_rust_name: String,
    pub value_repr: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GeneratedCounts {
    pub imports: usize,
    pub submodules: usize,
    pub enums: usize,
    pub classes: usize,
    pub type_vars: usize,
    pub functions: usize,
    pub properties: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct GenerationDiagnostic {
    pub severity: DiagnosticSeverity,
    pub code: String,
    pub path: Option<String>,
    pub message: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DiagnosticSeverity {
    Info,
    Warning,
    Error,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OutputMetadata {
    pub kind: String,
    /// Human-readable OS path. This is display-only and may be lossy when the
    /// underlying path is not valid Unicode.
    pub path: Option<String>,
    pub hash: String,
    pub bytes: usize,
}

impl OutputMetadata {
    /// Describe an output from the exact bytes delivered to its consumer.
    #[must_use]
    pub fn from_bytes(kind: impl Into<String>, path: Option<String>, bytes: &[u8]) -> Self {
        Self {
            kind: kind.into(),
            path,
            hash: stable_hash(bytes),
            bytes: bytes.len(),
        }
    }

    /// Describe an output from a [`std::fmt::Display`] value without ever materializing
    /// its rendering.
    ///
    /// Exactly equivalent to `Self::from_bytes(kind, path, value.to_string().as_bytes())`
    /// -- same hash, same byte count -- but it streams the rendering through the hasher
    /// instead of buffering it. On multi-megabyte token streams that removes the single
    /// largest transient allocation in the generation pipeline.
    #[must_use]
    pub(crate) fn from_display(
        kind: impl Into<String>,
        path: Option<String>,
        value: &impl std::fmt::Display,
    ) -> Self {
        let (hash, bytes) = stable_hash_display(value);
        Self {
            kind: kind.into(),
            path,
            hash,
            bytes,
        }
    }

    /// Describe a path-backed output without using its display form for I/O.
    #[must_use]
    pub fn from_path_bytes(kind: impl Into<String>, path: Option<&Path>, bytes: &[u8]) -> Self {
        Self::from_bytes(kind, path.map(|path| path.display().to_string()), bytes)
    }
}

impl GenerationReport {
    /// An report describing no generation at all, used to carry a standalone failure.
    ///
    /// Its `python` field is always `None`: nothing was introspected, so there is no
    /// interpreter to describe. This also keeps the constructor callable before (or
    /// entirely without) interpreter initialization, which the external-IR failure
    /// paths rely on.
    #[must_use]
    pub fn empty() -> Self {
        Self::new_with_python(Vec::new(), Vec::new(), Vec::new(), None)
    }

    pub(crate) fn new(
        modules: Vec<ModuleReport>,
        diagnostics: Vec<GenerationDiagnostic>,
        outputs: Vec<OutputMetadata>,
    ) -> Self {
        Self::new_with_python(modules, diagnostics, outputs, python_metadata())
    }

    /// Like [`Self::new`] but with an explicit `python` field. The external-IR path
    /// passes `None` so it never attaches to a Python interpreter.
    pub(crate) fn new_with_python(
        modules: Vec<ModuleReport>,
        diagnostics: Vec<GenerationDiagnostic>,
        outputs: Vec<OutputMetadata>,
        python: Option<PythonMetadata>,
    ) -> Self {
        Self {
            generator: GeneratorMetadata {
                name: "pyo3_bindgen".to_owned(),
                version: env!("CARGO_PKG_VERSION").to_owned(),
                pyo3_version: option_env!("PYO3_BINDGEN_PYO3_VERSION")
                    .map(std::borrow::ToOwned::to_owned),
            },
            python,
            modules,
            diagnostics,
            outputs,
        }
    }

    #[must_use]
    pub fn warning_count(&self) -> usize {
        self.diagnostics
            .iter()
            .filter(|diagnostic| diagnostic.severity == DiagnosticSeverity::Warning)
            .count()
    }

    #[must_use]
    pub fn error_count(&self) -> usize {
        self.diagnostics
            .iter()
            .filter(|diagnostic| diagnostic.severity == DiagnosticSeverity::Error)
            .count()
    }

    pub fn push_error(
        &mut self,
        code: impl Into<String>,
        path: Option<String>,
        message: impl Into<String>,
    ) {
        self.diagnostics.push(GenerationDiagnostic {
            severity: DiagnosticSeverity::Error,
            code: code.into(),
            path,
            message: message.into(),
        });
    }
}

impl GenerationDiagnostic {
    pub(crate) fn info(
        code: impl Into<String>,
        path: impl Into<String>,
        message: impl Into<String>,
    ) -> Self {
        Self {
            severity: DiagnosticSeverity::Info,
            code: code.into(),
            path: Some(path.into()),
            message: message.into(),
        }
    }

    pub(crate) fn warning(
        code: impl Into<String>,
        path: impl Into<String>,
        message: impl Into<String>,
    ) -> Self {
        Self {
            severity: DiagnosticSeverity::Warning,
            code: code.into(),
            path: Some(path.into()),
            message: message.into(),
        }
    }
}

pub(crate) fn warn(
    diagnostics: &mut Vec<GenerationDiagnostic>,
    code: impl Into<String>,
    path: impl Into<String>,
    message: impl Into<String>,
) {
    diagnostics.push(GenerationDiagnostic::warning(code, path, message));
}

/// Emit only the warnings belonging to the generation result selected for delivery.
///
/// Live inheritance generation can speculatively build both deduplicated and flat
/// candidates. Printing while either candidate is built duplicates shared warnings and
/// leaks diagnostics from a candidate that is later discarded, so collection and emission
/// are deliberately separate.
pub(crate) fn emit_warnings(report: &GenerationReport) {
    for diagnostic in &report.diagnostics {
        if diagnostic.severity == DiagnosticSeverity::Warning {
            tracing::warn!(
                code = %diagnostic.code,
                path = ?diagnostic.path,
                message = %diagnostic.message,
                "generation diagnostic"
            );
        }
    }
}

#[must_use]
pub fn stable_hash(input: impl AsRef<[u8]>) -> String {
    let mut hasher = StableFnv1a64::default();
    hasher.write(input.as_ref());
    format!("fnv1a64:{:016x}", hasher.finish())
}

/// Stream a [`std::fmt::Display`] rendering into the stable hash without materializing it,
/// returning `(hash, rendered byte length)`.
///
/// Bit-for-bit equivalent to the pair
/// `(stable_hash(value.to_string().as_bytes()), value.to_string().len())`: [`ToString`] is
/// itself defined as `write!(buf, "{value}")`, so the sink below observes the exact same
/// `&str` fragments, in the same order, that would have been concatenated into the
/// intermediate `String`. Fragment *boundaries* are irrelevant because FNV-1a is a
/// byte-at-a-time state machine, so `hasher.write` is associative over any splitting of
/// the same byte sequence.
///
/// `format_args!("{value}")` carries no width, precision or fill, exactly as `to_string()`
/// does not, so even a `Display` impl that consulted [`std::fmt::Formatter`] options would
/// see the same (empty) ones on both paths. `proc_macro2`'s `Display for TokenStream`
/// reads none of them regardless -- it writes tokens straight through. The equivalence is
/// pinned against a silent upstream rendering change by
/// `token_stream_output_hash_matches_materialized_rendering` in `tests/bindgen.rs`.
fn stable_hash_display(value: &impl std::fmt::Display) -> (String, usize) {
    /// A `fmt::Write` sink that hashes and counts, but never stores.
    struct Sink {
        hasher: StableFnv1a64,
        len: usize,
    }

    impl std::fmt::Write for Sink {
        fn write_str(&mut self, s: &str) -> std::fmt::Result {
            self.hasher.write(s.as_bytes());
            self.len += s.len();
            Ok(())
        }
    }

    let mut sink = Sink {
        hasher: StableFnv1a64::default(),
        len: 0,
    };
    // `Sink::write_str` is infallible, so the only way this can fail is a `Display` impl
    // that returns `Err` on its own -- in which case the caller would have observed a
    // panic from `to_string()` instead. Nothing in this crate's hashed values does so.
    let _ = std::fmt::Write::write_fmt(&mut sink, format_args!("{value}"));
    (format!("fnv1a64:{:016x}", sink.hasher.finish()), sink.len)
}

struct StableFnv1a64(u64);

impl Default for StableFnv1a64 {
    fn default() -> Self {
        Self(0xcbf29ce484222325)
    }
}

impl Hasher for StableFnv1a64 {
    fn finish(&self) -> u64 {
        self.0
    }

    fn write(&mut self, bytes: &[u8]) {
        for byte in bytes {
            self.0 ^= u64::from(*byte);
            self.0 = self.0.wrapping_mul(0x100000001b3);
        }
    }

    fn write_u8(&mut self, value: u8) {
        self.write(&value.to_le_bytes());
    }

    fn write_u16(&mut self, value: u16) {
        self.write(&value.to_le_bytes());
    }

    fn write_u32(&mut self, value: u32) {
        self.write(&value.to_le_bytes());
    }

    fn write_u64(&mut self, value: u64) {
        self.write(&value.to_le_bytes());
    }

    fn write_u128(&mut self, value: u128) {
        self.write(&value.to_le_bytes());
    }

    fn write_usize(&mut self, value: usize) {
        self.write_u64(value as u64);
    }

    fn write_i8(&mut self, value: i8) {
        self.write(&value.to_le_bytes());
    }

    fn write_i16(&mut self, value: i16) {
        self.write(&value.to_le_bytes());
    }

    fn write_i32(&mut self, value: i32) {
        self.write(&value.to_le_bytes());
    }

    fn write_i64(&mut self, value: i64) {
        self.write(&value.to_le_bytes());
    }

    fn write_i128(&mut self, value: i128) {
        self.write(&value.to_le_bytes());
    }

    fn write_isize(&mut self, value: isize) {
        self.write_i64(value as i64);
    }
}

fn python_metadata() -> Option<PythonMetadata> {
    pyo3::Python::attach(|py| {
        let sys = py.import(pyo3::intern!(py, "sys")).ok()?;
        let platform = py.import(pyo3::intern!(py, "platform")).ok()?;
        Some(PythonMetadata {
            implementation: platform
                .call_method0(pyo3::intern!(py, "python_implementation"))
                .ok()?
                .extract()
                .ok()?,
            version: sys
                .getattr(pyo3::intern!(py, "version"))
                .ok()?
                .extract()
                .ok()?,
            executable: sys
                .getattr(pyo3::intern!(py, "executable"))
                .ok()
                .and_then(|value| value.extract::<String>().ok()),
        })
    })
}

#[cfg(test)]
mod tests {
    use super::{stable_hash, stable_hash_display, OutputMetadata};

    /// A token stream exercising the rendering features that could plausibly make the
    /// streamed and materialized paths disagree: joint punctuation (which suppresses the
    /// separating space), nested groups of every delimiter, raw identifiers, non-ASCII
    /// and escaped string literals, doc comments, and lifetimes.
    fn adversarial_tokens() -> proc_macro2::TokenStream {
        quote::quote! {
            #[doc = " A docstring with \"quotes\", a backslash \\ and non-ASCII: αβγ 🦀."]
            pub struct r#struct<'a, T: ?Sized + 'a> {
                pub r#type: &'a T,
                pub tuple: (u8, [i64; 4], { }),
            }

            impl<'a, T: ?Sized + 'a> r#struct<'a, T> {
                pub fn shifts(x: i32) -> i32 {
                    let y = x << 2 >> 1;
                    let z = if y >= 0 && y != 1 { y..=3 } else { 0..=0 };
                    let _ = ::core::option::Option::<u8>::None;
                    z.start() + y - -1
                }
            }
        }
    }

    #[test]
    fn stable_hash_display_matches_materialized_rendering() {
        let tokens = adversarial_tokens();
        let rendered = tokens.to_string();
        // A trivial stream would not distinguish the two paths.
        assert!(rendered.len() > 200);

        let (hash, bytes) = stable_hash_display(&tokens);
        assert_eq!(hash, stable_hash(rendered.as_bytes()));
        assert_eq!(bytes, rendered.len());
    }

    #[test]
    fn from_display_matches_from_bytes() {
        let tokens = adversarial_tokens();
        let rendered = tokens.to_string();

        assert_eq!(
            OutputMetadata::from_display("token_stream", None, &tokens),
            OutputMetadata::from_bytes("token_stream", None, rendered.as_bytes())
        );
    }

    #[test]
    fn stable_hash_display_matches_on_empty_and_single_token_streams() {
        for tokens in [
            proc_macro2::TokenStream::new(),
            quote::quote!(x),
            quote::quote!(""),
        ] {
            let rendered = tokens.to_string();
            assert_eq!(
                stable_hash_display(&tokens),
                (stable_hash(rendered.as_bytes()), rendered.len()),
                "streamed hash diverged for `{rendered}`"
            );
        }
    }
}
