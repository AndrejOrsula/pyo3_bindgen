//! pyo3_bindgen as a Python extension module, for the browser playground.
//!
//! Pyodide runs CPython in the browser and loads this module from a wheel built
//! for `wasm32-unknown-emscripten`. Each call runs the same live generation as
//! the build-script API: it imports or executes the module in the running
//! interpreter and returns the formatted Rust source with its report.

use std::time::Duration;

use pyo3::exceptions::{PyRuntimeError, PyValueError};
use pyo3::prelude::*;
use pyo3::types::PyDict;
use pyo3_bindgen::analysis::{AnalysisOutputFailureKind, AnalysisOutputOptions};
use pyo3_bindgen::{
    Codegen, Config, GenerationBudget, GenerationOptions, GenerationReport, PyBindgenError,
};

/// The playground's resource policy. Peak RSS stays unbounded because the
/// engine cannot measure it in the browser; the report says so.
const MAX_OUTPUT_BYTES: usize = 16 * 1024 * 1024;
const MAX_WALL_TIME: Duration = Duration::from_secs(60);
/// The type-mapping explanations are dropped, not the bindings, beyond this size.
const MAX_ANALYSIS_BYTES: usize = 8 * 1024 * 1024;

/// The options the playground exposes, with the engine's defaults.
struct Options {
    config: Config,
    call_builders: bool,
    analysis: bool,
    max_output_bytes: usize,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            config: Config::default(),
            call_builders: false,
            analysis: false,
            max_output_bytes: MAX_OUTPUT_BYTES,
        }
    }
}

impl Options {
    /// Reads a dict of options; a missing key keeps its default.
    fn from_dict(dict: Option<&Bound<'_, PyDict>>) -> PyResult<Self> {
        let mut options = Self::default();
        let config = &mut options.config;
        for (key, value) in dict.into_iter().flat_map(PyDictMethods::iter) {
            let key: String = key.extract()?;
            match key.as_str() {
                "traverse_submodules" => config.traverse_submodules = value.extract()?,
                "include_private" => config.include_private = value.extract()?,
                "generate_dependencies" => config.generate_dependencies = value.extract()?,
                "strict_completeness" => config.strict_completeness = value.extract()?,
                "blocklist_names" => config.blocklist_names = value.extract()?,
                "generate_docs" => config.generate_docs = value.extract()?,
                "generate_classes" => config.generate_classes = value.extract()?,
                "generate_enums" => config.generate_enums = value.extract()?,
                "generate_functions" => config.generate_functions = value.extract()?,
                "generate_properties" => config.generate_properties = value.extract()?,
                "generate_type_vars" => config.generate_type_vars = value.extract()?,
                "generate_imports" => config.generate_imports = value.extract()?,
                "generate_preludes" => config.generate_preludes = value.extract()?,
                "generate_provenance" => config.generate_provenance = value.extract()?,
                "deduplicate_inherited_members" => {
                    config.deduplicate_inherited_members = value.extract()?;
                }
                "generate_inherent_forwarders" => {
                    config.generate_inherent_forwarders = value.extract()?;
                }
                "call_builders" => options.call_builders = value.extract()?,
                "analysis" => options.analysis = value.extract()?,
                "max_output_bytes" => options.max_output_bytes = value.extract()?,
                _ => return Err(PyValueError::new_err(format!("unknown option: {key}"))),
            }
        }
        Ok(options)
    }

    fn codegen(&self, analysis: bool) -> PyResult<Codegen> {
        if self.max_output_bytes == 0 || self.max_output_bytes > MAX_OUTPUT_BYTES {
            return Err(PyValueError::new_err(format!(
                "max_output_bytes must be between 1 and {MAX_OUTPUT_BYTES}"
            )));
        }
        let budget = GenerationBudget {
            max_output_bytes: self.max_output_bytes,
            max_wall_time: MAX_WALL_TIME,
            ..GenerationBudget::default()
        };
        let codegen = Codegen::new(self.config.clone())
            .with_budget(budget)
            .with_generation_options(
                GenerationOptions::new().with_call_builders(self.call_builders),
            );
        if analysis {
            codegen.with_analysis().map_err(error)
        } else {
            Ok(codegen)
        }
    }
}

/// Rust source, its generation report as JSON, and, when requested and within
/// its size limit, the type-mapping analysis as JSON.
type Generated = (String, String, Option<String>);

/// Generates bindings and optionally includes bounded type-mapping analysis.
fn generate(
    options: &Options,
    source: impl FnOnce(Codegen) -> Result<Codegen, PyBindgenError>,
) -> PyResult<Generated> {
    generate_with_analysis_limit(options, source, MAX_ANALYSIS_BYTES)
}

fn generate_with_analysis_limit(
    options: &Options,
    source: impl FnOnce(Codegen) -> Result<Codegen, PyBindgenError>,
    max_analysis_bytes: usize,
) -> PyResult<Generated> {
    let codegen = source(options.codegen(options.analysis)?).map_err(error)?;
    if options.analysis {
        let limit = AnalysisOutputOptions::default().with_max_bytes(max_analysis_bytes);
        match codegen.generate_artifact_with_analysis_output(limit) {
            Ok(output) => {
                let generated = output.analyzed().generated();
                let report = report_json(&generated.report)?;
                return Ok((
                    generated.artifact.as_ref().to_owned(),
                    report,
                    Some(output.sidecar().as_ref().to_owned()),
                ));
            }
            Err(failure) if failure.kind() == AnalysisOutputFailureKind::ByteLimit => {
                let generated = failure
                    .generated_artifact()
                    .expect("analysis byte-limit failures retain generated bindings");
                let report = report_json(&generated.report)?;
                return Ok((generated.artifact.as_ref().to_owned(), report, None));
            }
            Err(failure) => return Err(PyRuntimeError::new_err(failure.to_string())),
        }
    }
    let generated = codegen.generate_artifact_with_report().map_err(error)?;
    let report = report_json(&generated.report)?;
    Ok((generated.artifact.as_ref().to_owned(), report, None))
}

fn report_json(report: &GenerationReport) -> PyResult<String> {
    serde_json::to_string(report)
        .map_err(|e| PyRuntimeError::new_err(format!("cannot serialize the report: {e}")))
}

fn error(error: PyBindgenError) -> PyErr {
    PyRuntimeError::new_err(error.to_string())
}

/// Generates bindings for importable modules, such as `math` or an installed package.
#[pyfunction]
#[pyo3(signature = (modules, options = None))]
fn generate_modules(
    modules: Vec<String>,
    options: Option<&Bound<'_, PyDict>>,
) -> PyResult<Generated> {
    if modules.is_empty() {
        return Err(PyValueError::new_err("name at least one module"));
    }
    let options = Options::from_dict(options)?;
    let names: Vec<&str> = modules.iter().map(String::as_str).collect();
    generate(&options, |codegen| codegen.module_names(&names))
}

/// Generates bindings for a module given by its source code. The generated
/// `pyo3_embed_python_source_code` function carries the source into Rust.
#[pyfunction]
#[pyo3(signature = (source, module, options = None))]
fn generate_source(
    source: &str,
    module: &str,
    options: Option<&Bound<'_, PyDict>>,
) -> PyResult<Generated> {
    let options = Options::from_dict(options)?;
    generate(&options, |codegen| codegen.module_from_str(source, module))
}

/// The engine's defaults for every option that `generate_*` accepts, except
/// `max_output_bytes`, so that the page starts from them.
#[pyfunction]
fn default_options(py: Python<'_>) -> PyResult<Bound<'_, PyDict>> {
    let options = Options::default();
    let config = &options.config;
    let dict = PyDict::new(py);
    dict.set_item("traverse_submodules", config.traverse_submodules)?;
    dict.set_item("include_private", config.include_private)?;
    dict.set_item("generate_dependencies", config.generate_dependencies)?;
    dict.set_item("strict_completeness", config.strict_completeness)?;
    dict.set_item("blocklist_names", config.blocklist_names.clone())?;
    dict.set_item("generate_docs", config.generate_docs)?;
    dict.set_item("generate_classes", config.generate_classes)?;
    dict.set_item("generate_enums", config.generate_enums)?;
    dict.set_item("generate_functions", config.generate_functions)?;
    dict.set_item("generate_properties", config.generate_properties)?;
    dict.set_item("generate_type_vars", config.generate_type_vars)?;
    dict.set_item("generate_imports", config.generate_imports)?;
    dict.set_item("generate_preludes", config.generate_preludes)?;
    dict.set_item("generate_provenance", config.generate_provenance)?;
    dict.set_item(
        "deduplicate_inherited_members",
        config.deduplicate_inherited_members,
    )?;
    dict.set_item(
        "generate_inherent_forwarders",
        config.generate_inherent_forwarders,
    )?;
    dict.set_item("call_builders", options.call_builders)?;
    dict.set_item("analysis", options.analysis)?;
    Ok(dict)
}

#[pymodule]
fn pyo3_bindgen_playground(m: &Bound<'_, PyModule>) -> PyResult<()> {
    m.add_function(wrap_pyfunction!(default_options, m)?)?;
    m.add_function(wrap_pyfunction!(generate_modules, m)?)?;
    m.add_function(wrap_pyfunction!(generate_source, m)?)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn analysis_overflow_executes_pasted_source_once() {
        pyo3::Python::initialize();
        let counter_path = std::env::temp_dir().join(format!(
            "pyo3-bindgen-playground-source-exec-{}-{}.txt",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("system clock should be after the Unix epoch")
                .as_nanos(),
        ));
        let _ = std::fs::remove_file(&counter_path);
        let counter_literal = serde_json::to_string(&counter_path.to_string_lossy())
            .expect("temporary path should serialize as a Python string");

        let generated = generate_with_analysis_limit(
            &Options {
                analysis: true,
                ..Options::default()
            },
            |codegen| {
                codegen.module_from_str(
                    &format!(
                        "with open({counter_literal}, 'a', encoding='ascii') as counter_file: counter_file.write('x')\ndef value() -> int: return 1\n"
                    ),
                    "playground_overflow_regression",
                )
            },
            0,
        )
        .expect("generation should fall back when analysis exceeds its byte limit");

        assert!(generated.0.contains("pub fn value"));
        let report: serde_json::Value = serde_json::from_str(&generated.1)
            .expect("fallback should retain its generation report");
        assert_eq!(report["complete"], true);
        assert!(generated.2.is_none());
        let executions =
            std::fs::read(&counter_path).expect("source execution counter file should exist");
        std::fs::remove_file(&counter_path).expect("counter file should be removed");
        assert_eq!(executions, b"x");
    }
}
