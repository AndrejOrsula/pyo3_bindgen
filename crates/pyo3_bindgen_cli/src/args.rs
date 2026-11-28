use clap::Parser;
use clap::builder::TypedValueParser;
use clap::error::ErrorKind;
use pyo3_bindgen::selection::{ReferencedTypes, SelectionOptions};
use pyo3_bindgen::{GenerationOptions, analysis};
use std::ffi::OsStr;
use std::path::PathBuf;

pub(crate) const DEFAULT_MAX_IR_BYTES: usize = 64 * 1024 * 1024;

/// Process-level CLI arguments layered over the reusable generation arguments.
#[doc(hidden)]
#[derive(Debug, Parser)]
#[command(
    author,
    version,
    about = "Generate Rust bindings for Python modules",
    before_help = "Example:\n  pyo3_bindgen -m math --root math.sqrt -o bindings.rs\n\nLive mode runs Python. Use trusted modules only. `--ir` runs no Python."
)]
pub struct CliArgs {
    #[command(flatten)]
    args: Args,
    #[arg(long, default_value_t = DEFAULT_MAX_IR_BYTES, help_heading = "Input")]
    /// Maximum external-IR bytes.
    max_ir_bytes: usize,
    #[arg(long, conflicts_with = "ir", help_heading = "Validation")]
    /// Fail on incomplete live submodule or dependency discovery.
    strict_completeness: bool,
    #[arg(long, conflicts_with = "check", help_heading = "Output")]
    /// Sync without replacing identical Rust output.
    write_if_changed: bool,
    #[arg(long, help_heading = "Generation")]
    /// Generate typed builders. Omitted arguments use Python defaults.
    call_builders: bool,
    #[arg(long, help_heading = "Generation")]
    /// Map explicit Python `None` annotations to checked Rust `()`.
    explicit_none: bool,
    #[cfg(feature = "numpy")]
    #[arg(long, help_heading = "Generation")]
    /// Map supported `NumPy` dtypes and fixed-rank annotations.
    typed_numpy: bool,
    #[arg(long, help_heading = "Generation")]
    /// Map supported finite `Literal` and scalar unions.
    literal_unions: bool,
    #[arg(long, help_heading = "Generation")]
    /// Give retained correlated overloads separate Rust names.
    overloads: bool,
    #[arg(long, help_heading = "Generation")]
    /// Generate typed `Task` helpers for retained awaits. Requires a running event loop.
    async_adapters: bool,
    #[arg(long, help_heading = "Generation")]
    /// Map retained `Flag` enum values.
    flag_enum_values: bool,
    #[arg(long, help_heading = "Generation")]
    /// Map open integer enums. External IR also supports open string enums.
    ///
    /// Live `StrEnum` keeps class identity and uses the ordinary fallback.
    open_enum_values: bool,
    #[arg(long, help_heading = "Generation")]
    /// Resolve imported enum aliases to the enums they name.
    enum_alias_identity: bool,
    #[arg(long, help_heading = "Generation")]
    /// Emit nested classes under their defining Python classes.
    nested_classes: bool,
    #[arg(long, action = clap::ArgAction::Append, help_heading = "Selection")]
    /// Select by exact Python path after loading the source. Repeat for each root.
    root: Vec<String>,
    #[arg(long, requires = "root", value_enum, help_heading = "Selection")]
    /// Include local referenced types (default). `dynamic` uses Python objects and reports each fallback.
    referenced_types: Option<ReferencedTypeArg>,
    #[command(flatten)]
    analysis: AnalysisArgs,
}

impl CliArgs {
    pub(crate) fn into_parts(self) -> CliParts {
        CliParts {
            args: self.args,
            max_ir_bytes: self.max_ir_bytes,
            strict_completeness: self.strict_completeness,
            write_if_changed: self.write_if_changed,
            analysis: self.analysis,
            generation_options: GenerationOptions::new()
                .with_call_builders(self.call_builders)
                .with_explicit_none(self.explicit_none)
                .with_typed_numpy({
                    #[cfg(feature = "numpy")]
                    {
                        self.typed_numpy
                    }
                    #[cfg(not(feature = "numpy"))]
                    {
                        false
                    }
                })
                .with_literal_unions(self.literal_unions)
                .with_overloads(self.overloads)
                .with_async_adapters(self.async_adapters)
                .with_flag_enum_values(self.flag_enum_values)
                .with_open_enum_values(self.open_enum_values)
                .with_enum_alias_identity(self.enum_alias_identity)
                .with_nested_classes(self.nested_classes),
            selection: (!self.root.is_empty()).then(|| {
                SelectionOptions::new(self.root).with_referenced_types(
                    match self.referenced_types.unwrap_or(ReferencedTypeArg::Include) {
                        ReferencedTypeArg::Include => ReferencedTypes::Include,
                        ReferencedTypeArg::Dynamic => ReferencedTypes::Dynamic,
                    },
                )
            }),
        }
    }
}

pub(crate) struct CliParts {
    pub(crate) args: Args,
    pub(crate) max_ir_bytes: usize,
    pub(crate) strict_completeness: bool,
    pub(crate) write_if_changed: bool,
    pub(crate) analysis: AnalysisArgs,
    pub(crate) generation_options: GenerationOptions,
    pub(crate) selection: Option<SelectionOptions>,
}

#[derive(Debug, Clone, Copy, clap::ValueEnum)]
enum ReferencedTypeArg {
    Include,
    Dynamic,
}

/// Process-only controls; reusable `Args` struct literals remain compatible.
#[derive(Debug, Default, clap::Args)]
pub(crate) struct AnalysisArgs {
    #[arg(long, requires = "root", value_parser = crate::args::FilePath, help_heading = "Analysis")]
    /// Write a semantic manifest. Can be combined with `--analysis`.
    pub(crate) semantic_manifest: Option<PathBuf>,
    #[arg(long, value_parser = crate::args::FilePath, help_heading = "Analysis")]
    /// Write type analysis as JSON. Stdout stays Rust.
    pub(crate) analysis: Option<PathBuf>,
    #[arg(long, requires = "analysis", help_heading = "Analysis")]
    /// Maximum file bytes, including final newline [default: 67108864]
    pub(crate) max_analysis_bytes: Option<usize>,
    #[arg(long, help_heading = "Validation")]
    /// Maximum fallback positions. Zero allows none.
    pub(crate) precision_budget: Option<usize>,
    #[arg(long, requires = "precision_budget", help_heading = "Validation")]
    /// Stable reason codes. Repeat to replace the defaults.
    pub(crate) precision_reason: Vec<String>,
    #[arg(long, requires = "precision_budget", help_heading = "Validation")]
    /// Match canonical symbols, `prefix.*` descendants, or `*` for all. Each pattern must match a symbol.
    pub(crate) precision_symbol: Vec<String>,
}

impl AnalysisArgs {
    pub(crate) fn enabled(&self) -> bool {
        self.analysis.is_some()
            || self.precision_budget.is_some()
            || self.semantic_manifest.is_some()
    }

    pub(crate) fn policy(
        &self,
        literal_unions: bool,
    ) -> Result<Option<analysis::PrecisionPolicy>, crate::CliOperationFailure> {
        use crate::{CliOperationCode, CliOperationFailure};
        use pyo3_bindgen::analysis::{PrecisionPolicy, Reason};
        let invalid =
            |message| CliOperationFailure::new(CliOperationCode::InvalidPrecisionPolicy, message);
        let Some(maximum) = self.precision_budget else {
            return Ok(None);
        };
        let mut policy = PrecisionPolicy::new(maximum);
        if !self.precision_reason.is_empty() {
            // The engine owns the eligible fallback set and stable spellings.
            let eligible = PrecisionPolicy::new(0);
            let mut reasons = Vec::with_capacity(self.precision_reason.len());
            for code in &self.precision_reason {
                let reason = eligible
                    .reasons()
                    .iter()
                    .copied()
                    .chain([Reason::ExplicitAny])
                    .find(|reason| reason.code() == code)
                    .ok_or_else(|| invalid(format!("invalid precision reason: {code:?}")))?;
                if !literal_unions
                    && matches!(
                        reason,
                        Reason::LiteralUnionAmbiguous
                            | Reason::LiteralUnionLimit
                            | Reason::LiteralUnionUnsupported
                    )
                {
                    return Err(invalid(format!(
                        "precision reason {code:?} requires --literal-unions"
                    )));
                }
                reasons.push(reason);
            }
            policy = policy
                .with_reasons(reasons)
                .map_err(|error| invalid(error.to_string()))?;
        }
        if !self.precision_symbol.is_empty() {
            policy = policy
                .with_symbols(self.precision_symbol.clone())
                .map_err(|error| invalid(error.to_string()))?;
        }
        Ok(Some(policy))
    }
}

/// Arguments for the CLI tool.
#[derive(Debug, Parser)]
#[command(author, version, about)]
pub struct Args {
    #[arg(short='m', long="module-name", required_unless_present="ir", num_args=1.., help_heading = "Input")]
    /// Python modules to generate.
    pub module_names: Vec<String>,
    #[arg(long, conflicts_with = "module_names", value_parser = crate::args::FilePath, help_heading = "Input")]
    /// Generate from a JSON `SchemaIr` file without Python.
    pub ir: Option<PathBuf>,
    #[arg(short, long, conflicts_with = "output_dir", value_parser = crate::args::FilePath, help_heading = "Output")]
    /// Write bindings here [default: STDOUT]
    pub output: Option<PathBuf>,
    #[arg(long, conflicts_with = "output", value_parser = crate::args::FilePath, help_heading = "Output")]
    /// Write `bindings.rs` here.
    pub output_dir: Option<PathBuf>,
    #[arg(long, value_parser = crate::args::FilePath, help_heading = "Output")]
    /// Write a JSON report.
    pub report: Option<PathBuf>,
    #[arg(long, help_heading = "Validation")]
    /// Fail if the existing file differs.
    pub check: bool,
    #[arg(long, help_heading = "Validation")]
    /// Fail on any generation warning.
    pub deny_warnings: bool,
    #[arg(long, help_heading = "Validation")]
    /// Fail if warnings exceed this budget.
    pub warning_budget: Option<usize>,
    #[arg(long, conflicts_with = "ir", help_heading = "Selection")]
    /// Include private Python attributes.
    pub include_private: bool,
    #[arg(long = "no-traverse-submodules", help_heading = "Selection")]
    /// Skip recursive submodule inspection.
    pub no_traverse_submodules: bool,
    #[arg(
        long = "blocklist-name",
        conflicts_with = "ir",
        help_heading = "Selection"
    )]
    /// Replace blocked attribute names. Repeat to add names.
    pub blocklist_names: Vec<String>,
    #[arg(
        long = "no-deduplicate-inherited-members",
        conflicts_with = "ir",
        help_heading = "Generation"
    )]
    /// Redeclare inherited members in each subclass. External IR stays deduplicated.
    pub no_deduplicate_inherited_members: bool,
    #[arg(long = "no-inherent-forwarders", help_heading = "Generation")]
    /// Omit inherent `pub fn` forwarders on deduplicated newtypes. Import `*Methods` and call `obj.name(py)`.
    /// Smaller output for wide hierarchies.
    pub no_inherent_forwarders: bool,
    #[arg(
        long = "lenient-ir",
        conflicts_with = "module_names",
        help_heading = "Generation"
    )]
    /// Accept external flag/open enums without `plain_mirror`. Their semantics are lost.
    pub lenient_ir: bool,
    #[arg(
        long = "enum-class-fallback",
        conflicts_with = "module_names",
        help_heading = "Generation"
    )]
    /// Wrap external enums with invalid or colliding names, dangling aliases, or no members.
    /// References use newtypes. `set[E]` uses `Bound<PySet>`.
    pub enum_class_fallback: bool,
    #[arg(
        long = "enum-string-backed",
        conflicts_with = "module_names",
        help_heading = "Generation"
    )]
    /// Use string-backed external mirror enums. Values round-trip without a Python class.
    pub enum_string_backed: bool,
}

/// Parses a file-path argument. The CLI has no stdin or stdout alias, so a literal `-` is
/// rejected instead of naming a file called `-`.
#[derive(Clone, Copy, Debug)]
pub(crate) struct FilePath;

impl TypedValueParser for FilePath {
    type Value = PathBuf;

    fn parse_ref(
        &self,
        cmd: &clap::Command,
        arg: Option<&clap::Arg>,
        value: &OsStr,
    ) -> Result<Self::Value, clap::Error> {
        if value == OsStr::new("-") {
            let name = arg.map_or_else(|| "a path argument".to_owned(), ToString::to_string);
            return Err(clap::Error::raw(
                ErrorKind::InvalidValue,
                format!("the path '-' is not supported for {name}; name a file instead\n"),
            )
            .with_cmd(cmd));
        }
        Ok(PathBuf::from(value))
    }
}

impl Args {
    pub(crate) fn output_target(&self) -> Result<Option<PathBuf>, String> {
        match (&self.output, &self.output_dir) {
            (Some(output), None) => Ok(Some(output.clone())),
            (None, Some(output_dir)) => Ok(Some(output_dir.join("bindings.rs"))),
            (None, None) => Ok(None),
            (Some(_), Some(_)) => {
                Err("--output and --output-dir cannot be used together".to_owned())
            }
        }
    }
    pub(crate) fn config(&self) -> pyo3_bindgen::Config {
        let mut cfg = pyo3_bindgen::Config::default();
        if self.include_private {
            cfg.include_private = true;
        }
        if self.no_traverse_submodules {
            cfg.traverse_submodules = false;
        }
        if !self.blocklist_names.is_empty() {
            cfg.blocklist_names.clone_from(&self.blocklist_names);
        }
        if self.no_deduplicate_inherited_members {
            cfg.deduplicate_inherited_members = false;
        }
        if self.no_inherent_forwarders {
            cfg.generate_inherent_forwarders = false;
        }
        if self.lenient_ir {
            cfg.lenient_external_ir = true;
        }
        if self.enum_class_fallback {
            cfg.enum_ir_class_fallback = true;
        }
        if self.enum_string_backed {
            cfg.enum_ir_string_backed = true;
        }
        cfg
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn external_ir_byte_limit_has_conservative_default_and_override() {
        let default = CliArgs::try_parse_from(["pyo3_bindgen", "--ir", "schema.json"])
            .expect("default external IR arguments parse");
        assert_eq!(default.max_ir_bytes, DEFAULT_MAX_IR_BYTES);

        let explicit = CliArgs::try_parse_from([
            "pyo3_bindgen",
            "--ir",
            "schema.json",
            "--max-ir-bytes",
            "4096",
        ])
        .expect("external IR byte limit arguments parse");
        assert_eq!(explicit.max_ir_bytes, 4096);
    }

    #[test]
    fn strict_completeness_is_private_live_cli_policy() {
        let default = CliArgs::try_parse_from(["pyo3_bindgen", "--module-name", "math"])
            .expect("default live arguments parse");
        assert!(!default.strict_completeness);

        let strict = CliArgs::try_parse_from([
            "pyo3_bindgen",
            "--module-name",
            "math",
            "--strict-completeness",
        ])
        .expect("strict live arguments parse");
        assert!(strict.strict_completeness);

        assert!(
            CliArgs::try_parse_from([
                "pyo3_bindgen",
                "--ir",
                "schema.json",
                "--strict-completeness",
            ])
            .is_err()
        );
    }

    #[test]
    fn explicit_none_is_a_private_process_opt_in() {
        let default = CliArgs::try_parse_from(["pyo3_bindgen", "--ir", "schema.json"])
            .expect("default external IR arguments parse");
        assert!(!default.explicit_none);

        let explicit =
            CliArgs::try_parse_from(["pyo3_bindgen", "--ir", "schema.json", "--explicit-none"])
                .expect("explicit None policy parses for external IR");
        assert!(explicit.explicit_none);
    }

    #[test]
    fn typed_numpy_is_a_private_process_opt_in() {
        let default = CliArgs::try_parse_from(["pyo3_bindgen", "--ir", "schema.json"])
            .expect("default external IR arguments parse");
        #[cfg(feature = "numpy")]
        {
            assert!(!default.typed_numpy);
            let explicit =
                CliArgs::try_parse_from(["pyo3_bindgen", "--ir", "schema.json", "--typed-numpy"])
                    .expect("typed NumPy policy parses for external IR");
            assert!(explicit.typed_numpy);
        }
        #[cfg(not(feature = "numpy"))]
        {
            let _ = default;
            assert!(
                CliArgs::try_parse_from(["pyo3_bindgen", "--ir", "schema.json", "--typed-numpy",])
                    .is_err()
            );
        }
    }

    #[test]
    fn help_lists_supported_type_options() {
        let help = CliArgs::try_parse_from(["pyo3_bindgen", "--help"])
            .unwrap_err()
            .to_string();
        for flag in [
            "--literal-unions",
            "--overloads",
            "--async-adapters",
            "--flag-enum-values",
            "--open-enum-values",
            "--enum-alias-identity",
            "--nested-classes",
        ] {
            assert!(help.contains(flag), "missing {flag} in {help}");
        }
        assert_eq!(help.contains("--typed-numpy"), cfg!(feature = "numpy"));
    }

    #[test]
    fn literal_unions_is_a_private_process_opt_in() {
        let default = CliArgs::try_parse_from(["pyo3_bindgen", "--ir", "schema.json"])
            .expect("default external IR arguments parse");
        assert!(!default.literal_unions);

        let explicit =
            CliArgs::try_parse_from(["pyo3_bindgen", "--ir", "schema.json", "--literal-unions"])
                .expect("literal union policy parses for external IR");
        assert!(explicit.literal_unions);
    }

    #[test]
    fn overloads_is_a_private_process_opt_in() {
        let default = CliArgs::try_parse_from(["pyo3_bindgen", "--ir", "schema.json"])
            .expect("default external IR arguments parse");
        assert!(!default.overloads);

        let explicit =
            CliArgs::try_parse_from(["pyo3_bindgen", "--ir", "schema.json", "--overloads"])
                .expect("overload policy parses for external IR");
        assert!(explicit.overloads);
    }

    #[test]
    fn async_adapters_is_a_private_process_opt_in() {
        let default = CliArgs::try_parse_from(["pyo3_bindgen", "--ir", "schema.json"])
            .expect("default external IR arguments parse");
        assert!(!default.async_adapters);

        let explicit =
            CliArgs::try_parse_from(["pyo3_bindgen", "--ir", "schema.json", "--async-adapters"])
                .expect("async adapter policy parses for external IR");
        assert!(explicit.async_adapters);
        let parts = explicit.into_parts();
        assert!(parts.generation_options.async_adapters());
    }

    #[test]
    fn enum_value_families_are_private_process_opt_ins() {
        let defaults = CliArgs::try_parse_from(["pyo3_bindgen", "--ir", "schema.json"])
            .expect("default external IR arguments parse");
        let defaults = defaults.into_parts();
        assert!(!defaults.generation_options.flag_enum_values());
        assert!(!defaults.generation_options.open_enum_values());
        assert!(!defaults.generation_options.enum_alias_identity());

        let explicit = CliArgs::try_parse_from([
            "pyo3_bindgen",
            "--ir",
            "schema.json",
            "--flag-enum-values",
            "--open-enum-values",
            "--enum-alias-identity",
        ])
        .expect("enum value policies parse for external IR");
        let explicit = explicit.into_parts();
        assert!(explicit.generation_options.flag_enum_values());
        assert!(explicit.generation_options.open_enum_values());
        assert!(explicit.generation_options.enum_alias_identity());

        for (flag, expected) in [
            ("--flag-enum-values", (true, false, false)),
            ("--open-enum-values", (false, true, false)),
            ("--enum-alias-identity", (false, false, true)),
        ] {
            let parsed = CliArgs::try_parse_from(["pyo3_bindgen", "--ir", "schema.json", flag])
                .expect("enum policy can be enabled independently");
            let options = parsed.into_parts().generation_options;
            assert_eq!(
                (
                    options.flag_enum_values(),
                    options.open_enum_values(),
                    options.enum_alias_identity(),
                ),
                expected,
                "{flag} must not enable another enum policy",
            );
        }
    }

    #[test]
    fn nested_classes_is_a_private_process_opt_in() {
        let default = CliArgs::try_parse_from(["pyo3_bindgen", "--ir", "schema.json"])
            .expect("default external IR arguments parse");
        assert!(!default.nested_classes);

        let explicit =
            CliArgs::try_parse_from(["pyo3_bindgen", "--ir", "schema.json", "--nested-classes"])
                .expect("nested-class policy parses for external IR");
        assert!(explicit.nested_classes);
        assert!(
            CliArgs::try_parse_from([
                "pyo3_bindgen",
                "--module-name",
                "sample",
                "--nested-classes",
            ])
            .is_ok()
        );
    }

    #[test]
    fn reusable_args_struct_literal_keeps_its_existing_public_shape() {
        let args = Args {
            module_names: vec!["math".to_owned()],
            ir: None,
            output: None,
            output_dir: None,
            report: None,
            check: false,
            deny_warnings: false,
            warning_budget: None,
            include_private: false,
            no_traverse_submodules: false,
            blocklist_names: Vec::new(),
            no_deduplicate_inherited_members: false,
            no_inherent_forwarders: false,
            lenient_ir: false,
            enum_class_fallback: false,
            enum_string_backed: false,
        };

        assert_eq!(args.module_names, ["math"]);
    }
}
