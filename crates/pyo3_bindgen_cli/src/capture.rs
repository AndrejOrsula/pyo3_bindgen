//! Process capture and exact text delivery, separate from Rust generation policy.

use clap::{Parser, error::ErrorKind};
use pyo3_bindgen::{
    ArtifactStatus, Codegen, Config, GenerationOptions,
    capture::{CaptureFailure, CaptureOptions},
    publication::{ExitClass, OperationCode, OperationFailure, Outcome, Request, Session},
};
use std::{collections::BTreeMap, ffi::OsString, io::Write, path::PathBuf};

#[derive(Debug, Parser)]
#[command(
    name = "pyo3_bindgen capture",
    version,
    about = "Capture trusted Python modules as a portable external-IR envelope",
    after_help = "Imports and introspection execute Python code. Use only trusted modules and environments. Replay the saved envelope with pyo3_bindgen --ir FILE."
)]
struct CaptureArgs {
    /// Trusted Python modules to import and capture (at most 256)
    #[arg(short = 'm', long = "module-name", required = true, num_args = 1.., value_parser = module_name)]
    module_names: Vec<String>,
    /// Write the capture envelope to this file [default: STDOUT]
    #[arg(short, long)]
    output: Option<PathBuf>,
    /// Require the output file to contain exactly the captured bytes, without replacement
    #[arg(long, requires = "output", conflicts_with = "write_if_changed")]
    check: bool,
    /// Synchronize byte-identical file contents without replacing them
    #[arg(long, requires = "output", conflicts_with = "check")]
    write_if_changed: bool,
    /// Accept a validated subset with explicit source uncertainty and representation losses
    #[arg(long)]
    allow_partial: bool,
    /// Inclusive envelope-byte limit, including its final newline
    #[arg(long, default_value_t = CaptureOptions::default().max_bytes())]
    max_capture_bytes: usize,
    /// Explicit distribution name whose optional version should be recorded; repeat as needed
    #[arg(long = "distribution")]
    distributions: Vec<String>,
    /// Explicit caller provenance as KEY=VALUE; repeat with distinct keys
    #[arg(long, value_name = "KEY=VALUE")]
    provenance: Vec<String>,
    /// Include private Python attributes during acquisition
    #[arg(long)]
    include_private: bool,
    /// Do not recursively acquire submodules
    #[arg(long)]
    no_traverse_submodules: bool,
    /// Replace the default blocked attribute names; repeat as needed
    #[arg(long = "blocklist-name")]
    blocklist_names: Vec<String>,
    /// Attempt the existing one-pass dependency acquisition
    #[arg(long)]
    generate_dependencies: bool,
    /// Omit Python docstrings from the captured schema
    #[arg(long)]
    no_docstrings: bool,
    /// Retain supported typed NumPy annotation facts during acquisition
    #[arg(long)]
    typed_numpy: bool,
    /// Retain bounded Literal and scalar-union facts during acquisition
    #[arg(long)]
    literal_unions: bool,
    /// Retain supported overload signatures during acquisition
    #[arg(long)]
    overloads: bool,
    /// Retain supported awaited-return metadata during acquisition
    #[arg(long)]
    async_adapters: bool,
    /// Retain supported flag enum values during acquisition
    #[arg(long)]
    flag_enum_values: bool,
    /// Retain supported open integer enum values during live acquisition.
    ///
    /// Open string enum mappings are selected only during external-IR generation.
    #[arg(long)]
    open_enum_values: bool,
    /// Retain canonical identity for imported enum aliases during acquisition
    #[arg(long)]
    enum_alias_identity: bool,
    /// Retain nested class ownership metadata during acquisition
    #[arg(long)]
    nested_classes: bool,
}

fn module_name(value: &str) -> Result<String, String> {
    if value.is_empty() || value.len() > 4096 {
        return Err("a module name must contain 1–4096 UTF-8 bytes".to_owned());
    }
    Ok(value.to_owned())
}

impl CaptureArgs {
    fn options(&self) -> Result<CaptureOptions, String> {
        if self.module_names.len() > 256 {
            return Err("capture accepts at most 256 module names".to_owned());
        }
        if self.provenance.len() > 256 {
            return Err("capture accepts at most 256 provenance entries".to_owned());
        }
        let mut provenance = BTreeMap::new();
        for entry in &self.provenance {
            let (key, value) = entry
                .split_once('=')
                .ok_or_else(|| "capture provenance must use KEY=VALUE".to_owned())?;
            if provenance
                .insert(key.to_owned(), value.to_owned())
                .is_some()
            {
                return Err("capture provenance keys must be distinct".to_owned());
            }
        }
        CaptureOptions::default()
            .with_allow_partial(self.allow_partial)
            .with_max_bytes(self.max_capture_bytes)
            .with_distributions(self.distributions.iter().map(String::as_str))
            .and_then(|options| options.with_provenance(provenance))
            .map_err(|error| error.to_string())
    }

    fn config(&self) -> Config {
        let mut config = Config::builder()
            .include_private(self.include_private)
            .traverse_submodules(!self.no_traverse_submodules)
            .generate_dependencies(self.generate_dependencies)
            .generate_docs(!self.no_docstrings)
            .build();
        if !self.blocklist_names.is_empty() {
            config.blocklist_names.clone_from(&self.blocklist_names);
        }
        config
    }
}

enum CaptureRun {
    Delivery(Outcome),
    BeforeDelivery { code: &'static str, message: String },
}

impl From<Outcome> for CaptureRun {
    fn from(delivery: Outcome) -> Self {
        Self::Delivery(delivery)
    }
}

impl CaptureRun {
    fn failure(session: Session, code: &'static str, message: String) -> Self {
        drop(session);
        Self::BeforeDelivery { code, message }
    }

    fn code(&self) -> &'static str {
        match self {
            Self::Delivery(outcome) => outcome
                .failure()
                .map_or("ok", |failure| failure.primary.code.as_str()),
            Self::BeforeDelivery { code, .. } => code,
        }
    }

    fn exit_class(&self) -> ExitClass {
        match self {
            Self::Delivery(outcome) => outcome.exit_class(),
            Self::BeforeDelivery { .. } => ExitClass::Failure,
        }
    }

    fn message(&self) -> Option<&str> {
        match self {
            Self::Delivery(outcome) => outcome
                .failure()
                .map(|failure| failure.primary.message.as_str()),
            Self::BeforeDelivery { message, .. } => Some(message),
        }
    }

    fn related(&self) -> &[OperationFailure] {
        match self {
            Self::Delivery(outcome) => outcome
                .failure()
                .map_or(&[], |failure| failure.related.as_slice()),
            Self::BeforeDelivery { .. } => &[],
        }
    }
}

fn failure_message(failure: &CaptureFailure) -> String {
    let mut message = failure.to_string();
    if let Some(assessment) = failure.assessment() {
        use std::fmt::Write as _;
        // Formatting into a String has no I/O failure; keep the original failure if it ever fails.
        let _ = write!(
            message,
            " (source_complete={}, representation_complete={}, discovery_observations={}, representation_losses={})",
            assessment.discovery().complete(),
            assessment.representation_complete(),
            assessment.discovery().observations().len(),
            assessment.losses().len()
        );
    }
    if failure.code() == "capture_incomplete" {
        message
            .push_str(". Use --allow-partial to retain the supported schema and its assessment.");
    }
    message
}

fn run_inner<W: Write>(
    args: &CaptureArgs,
    options: CaptureOptions,
    writer: &mut W,
    span: &tracing::Span,
) -> CaptureRun {
    if !pyo3_bindgen::environment::build_info()
        .python()
        .initialization_supported()
    {
        return CaptureRun::BeforeDelivery {
            code: "capture_failed",
            message: "this interpreter build does not support trusted process initialization"
                .to_owned(),
        };
    }
    let mut session = match Request::new(None, args.output.clone(), None, args.check)
        .with_write_if_changed(args.write_if_changed)
        .start()
    {
        Ok(session) => session,
        Err(outcome) => return outcome.into(),
    };
    let mut codegen = match Codegen::new(args.config())
        .with_generation_options(
            GenerationOptions::new()
                .with_typed_numpy(args.typed_numpy)
                .with_literal_unions(args.literal_unions)
                .with_overloads(args.overloads)
                .with_async_adapters(args.async_adapters)
                .with_flag_enum_values(args.flag_enum_values)
                .with_open_enum_values(args.open_enum_values)
                .with_enum_alias_identity(args.enum_alias_identity)
                .with_nested_classes(args.nested_classes),
        )
        .with_capture(options)
    {
        Ok(codegen) => codegen,
        Err(error) => return CaptureRun::failure(session, "capture_failed", error.to_string()),
    };
    for module in &args.module_names {
        codegen = match codegen.module_name(module) {
            Ok(codegen) => codegen,
            Err(error) => {
                return CaptureRun::failure(session, "module_parse_failed", error.to_string());
            }
        };
    }
    let captured = match codegen.capture() {
        Ok(captured) => captured,
        Err(failure) => {
            return CaptureRun::failure(session, failure.code(), failure_message(&failure));
        }
    };
    span.record("capture_sha256", captured.raw_sha256());
    let artifact = captured.artifact();
    let failure = if args.check {
        match session.check_text_output(artifact, true) {
            Ok(ArtifactStatus::Current) => None,
            Ok(ArtifactStatus::Drifted) => Some(OperationFailure::new(
                OperationCode::OutputCheckFailed,
                "capture output differs from the existing file",
            )),
            Err(failure) => Some(failure),
        }
    } else if args.output.is_some() {
        if args.write_if_changed {
            session.publish_text_output_if_changed(artifact).err()
        } else {
            session.publish_text_output(artifact).err()
        }
    } else {
        session.write_text_stdout(artifact, writer).err()
    };
    session.finish(failure.into_iter().collect()).into()
}

/// Process-only trusted capture dispatch; generation argument and outcome types stay unchanged.
#[doc(hidden)]
pub fn run_capture<I, T>(args: I) -> ExitClass
where
    I: IntoIterator<Item = T>,
    T: Into<OsString> + Clone,
{
    let args = match CaptureArgs::try_parse_from(args) {
        Ok(args) => args,
        Err(error) => {
            let display = matches!(
                error.kind(),
                ErrorKind::DisplayHelp | ErrorKind::DisplayVersion
            );
            if !display {
                eprintln!("ERROR[invalid_arguments]: capture arguments were rejected");
            }
            let _ = error.print();
            return if display {
                ExitClass::Success
            } else {
                ExitClass::Usage
            };
        }
    };
    let options = match args.options() {
        Ok(options) => options,
        Err(error) => {
            eprintln!("ERROR[invalid_arguments]: {error}");
            return ExitClass::Usage;
        }
    };
    let span = tracing::info_span!(
        "pyo3_bindgen.cli.capture",
        capture_sha256 = tracing::field::Empty,
        requested_modules = args.module_names.len(),
        allow_partial = args.allow_partial,
        check = args.check,
        write_if_changed = args.write_if_changed,
        output_requested = args.output.is_some(),
    );
    let _entered = span.enter();
    let result = run_inner(&args, options, &mut std::io::stdout(), &span);
    let exit = result.exit_class();
    if let Some(message) = result.message() {
        eprintln!("ERROR[{}]: {}", result.code(), message);
        for related in result.related() {
            eprintln!("ERROR[{}]: {}", related.code.as_str(), related.message);
        }
        tracing::error!(
            exit_class = exit.code(),
            operation_code = result.code(),
            "CLI capture failed"
        );
    } else {
        tracing::info!(
            exit_class = exit.code(),
            operation_code = "ok",
            "CLI capture completed"
        );
    }
    exit
}
