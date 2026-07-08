use pyo3::types::PyAnyMethods;
use serde::{Deserialize, Serialize};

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
    pub enums: Vec<EnumReport>,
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
    pub path: Option<String>,
    pub hash: String,
    pub bytes: usize,
}

impl GenerationReport {
    #[must_use]
    pub fn empty() -> Self {
        Self::new(Vec::new(), Vec::new(), Vec::new())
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
    let diagnostic = GenerationDiagnostic::warning(code, path, message);
    eprintln!("WARN: {}", diagnostic.message);
    diagnostics.push(diagnostic);
}

#[must_use]
pub fn stable_hash(input: impl AsRef<[u8]>) -> String {
    const FNV_OFFSET: u64 = 0xcbf29ce484222325;
    const FNV_PRIME: u64 = 0x100000001b3;

    let mut hash = FNV_OFFSET;
    for byte in input.as_ref() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(FNV_PRIME);
    }
    format!("fnv1a64:{hash:016x}")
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
