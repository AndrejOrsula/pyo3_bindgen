//! Process controls and exact text delivery for static-stub IR production.

use clap::{Parser, error::ErrorKind};
use pyo3_bindgen::{
    ArtifactStatus, StubFailure, StubLimits, StubOptions, StubTargetProfile, TextArtifact,
    produce_stubs,
    publication::{ExitClass, OperationCode, OperationFailure, Outcome, Request, Session},
};
use std::collections::BTreeSet;
use std::{ffi::OsString, io::Write, path::PathBuf};

#[derive(Debug, Parser)]
#[command(
    name = "pyo3_bindgen stub",
    version,
    about = "Produce external IR from Python interface stubs without importing Python",
    after_help = "The producer reads bounded .pyi source under the explicit roots and never executes Python. Replay the saved envelope with pyo3_bindgen --ir FILE."
)]
struct StubArgs {
    /// Explicit source roots; repeat to search more roots in order
    #[arg(long = "source-root", required = true, action = clap::ArgAction::Append)]
    source_roots: Vec<PathBuf>,
    /// Requested dotted Python module names; repeat as needed
    #[arg(long = "module-name", required = true, action = clap::ArgAction::Append, value_parser = module_name)]
    module_names: Vec<String>,
    /// Target Python major.minor version, for example 3.14
    #[arg(long, required = true, value_parser = python_version)]
    python_version: (u8, u8),
    /// Target sys.platform profile, for example linux
    #[arg(long, required = true, value_parser = platform_name)]
    platform: String,
    /// Retain the representable subset when unsupported declarations are diagnosed
    #[arg(long)]
    allow_partial: bool,
    /// Maximum number of distinct stub files, including imported stubs
    #[arg(long, default_value_t = 1_024)]
    max_files: usize,
    /// Maximum bytes accepted from one stub file
    #[arg(long, default_value_t = 8 * 1024 * 1024)]
    max_file_bytes: usize,
    /// Maximum combined bytes accepted from stub files
    #[arg(long, default_value_t = 32 * 1024 * 1024)]
    max_total_bytes: usize,
    /// Maximum syntax nodes accepted in one stub file
    #[arg(long, default_value_t = 100_000)]
    max_syntax_nodes: usize,
    /// Maximum syntax nesting depth accepted in one stub file
    #[arg(long, default_value_t = 64)]
    max_nesting: usize,
    /// Write the IR envelope to this file [default: STDOUT]
    #[arg(short, long)]
    output: Option<PathBuf>,
    /// Require existing output to contain exactly this envelope
    #[arg(long, requires = "output", conflicts_with = "write_if_changed")]
    check: bool,
    /// Synchronize byte-identical output instead of replacing it
    #[arg(long, requires = "output", conflicts_with = "check")]
    write_if_changed: bool,
}

fn module_name(value: &str) -> Result<String, String> {
    if value.is_empty()
        || value.len() > 4096
        || !value.split('.').all(|part| {
            !part.is_empty()
                && part.bytes().enumerate().all(|(index, byte)| {
                    byte == b'_'
                        || byte.is_ascii_alphabetic()
                        || (index > 0 && byte.is_ascii_digit())
                })
        })
    {
        return Err(
            "a module name must contain dotted ASCII Python identifiers and fit in 4096 bytes"
                .to_owned(),
        );
    }
    Ok(value.to_owned())
}

fn python_version(value: &str) -> Result<(u8, u8), String> {
    let Some((major, minor)) = value.split_once('.') else {
        return Err("Python version must use MAJOR.MINOR, for example 3.14".to_owned());
    };
    if major.is_empty()
        || minor.is_empty()
        || major.starts_with('+')
        || minor.starts_with('+')
        || minor.contains('.')
    {
        return Err("Python version must use MAJOR.MINOR, for example 3.14".to_owned());
    }
    let major = major
        .parse::<u8>()
        .map_err(|_| "Python major version must fit in 1–255".to_owned())?;
    let minor = minor
        .parse::<u8>()
        .map_err(|_| "Python minor version must fit in 0–255".to_owned())?;
    if major == 0 {
        return Err("Python major version must be at least 1".to_owned());
    }
    Ok((major, minor))
}

fn platform_name(value: &str) -> Result<String, String> {
    if value.is_empty()
        || value.len() > 128
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'.'))
    {
        return Err(
            "platform must contain 1–128 ASCII letters, digits, '.', '_' or '-'".to_owned(),
        );
    }
    Ok(value.to_owned())
}

impl StubArgs {
    fn options(&self) -> Result<StubOptions, String> {
        let (major, minor) = self.python_version;
        let profile = StubTargetProfile::new(major, minor, self.platform.clone())
            .map_err(|error| error.to_string())?;
        let limits = StubLimits::default()
            .with_max_files(self.max_files)
            .with_max_file_bytes(self.max_file_bytes)
            .with_max_total_bytes(self.max_total_bytes)
            .with_max_syntax_nodes(self.max_syntax_nodes)
            .with_max_nesting(self.max_nesting);
        let mut options = StubOptions::new(profile)
            .allow_partial(self.allow_partial)
            .with_limits(limits);
        for root in &self.source_roots {
            options = options.with_source_root(root.clone());
        }
        for name in &self.module_names {
            options = options.with_module_name(name.clone());
        }
        if self.module_names.iter().collect::<BTreeSet<_>>().len() != self.module_names.len() {
            return Err("stub module names must be distinct".to_owned());
        }
        Ok(options)
    }
}

enum StubRun {
    Delivery(Outcome),
    BeforeDelivery { code: &'static str, message: String },
}

impl From<Outcome> for StubRun {
    fn from(delivery: Outcome) -> Self {
        Self::Delivery(delivery)
    }
}

impl StubRun {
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

fn run_inner<W: Write>(
    args: &StubArgs,
    options: StubOptions,
    writer: &mut W,
    span: &tracing::Span,
) -> StubRun {
    let mut session = match Request::new(None, args.output.clone(), None, args.check)
        .with_write_if_changed(args.write_if_changed)
        .start()
    {
        Ok(session) => session,
        Err(outcome) => return outcome.into(),
    };
    let output = match produce_stubs(options) {
        Ok(output) => output,
        Err(error) => {
            let code = if matches!(error, StubFailure::Incomplete(_)) {
                "stub_incomplete"
            } else {
                "stub_production_failed"
            };
            return StubRun::failure(session, code, error.to_string());
        }
    };
    span.record("source_files", output.sources().len());
    span.record("complete", output.complete());
    span.record("diagnostic_count", output.diagnostics().len());
    let mut json = match output.to_json() {
        Ok(json) => json,
        Err(error) => {
            return StubRun::failure(session, "stub_serialization_failed", error.to_string());
        }
    };
    json.push('\n');
    let artifact = TextArtifact::new(json);
    let failure = if args.check {
        match session.check_text_output(&artifact, true) {
            Ok(ArtifactStatus::Current) => None,
            Ok(ArtifactStatus::Drifted) => Some(OperationFailure::new(
                OperationCode::OutputCheckFailed,
                "stub IR output differs from the existing file",
            )),
            Err(failure) => Some(failure),
        }
    } else if args.output.is_some() {
        if args.write_if_changed {
            session.publish_text_output_if_changed(&artifact).err()
        } else {
            session.publish_text_output(&artifact).err()
        }
    } else {
        session.write_text_stdout(&artifact, writer).err()
    };
    session.finish(failure.into_iter().collect()).into()
}

/// Process-only static-stub dispatch; the reusable generation arguments remain unchanged.
#[doc(hidden)]
pub fn run_stub<I, T>(args: I) -> ExitClass
where
    I: IntoIterator<Item = T>,
    T: Into<OsString> + Clone,
{
    let args = match StubArgs::try_parse_from(args) {
        Ok(args) => args,
        Err(error) => {
            let display = matches!(
                error.kind(),
                ErrorKind::DisplayHelp | ErrorKind::DisplayVersion
            );
            if !display {
                eprintln!("ERROR[invalid_arguments]: static-stub arguments were rejected");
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
        Err(message) => {
            eprintln!("ERROR[invalid_arguments]: {message}");
            return ExitClass::Usage;
        }
    };
    let span = tracing::info_span!(
        "pyo3_bindgen.cli.stub",
        source_roots = args.source_roots.len(),
        module_names = args.module_names.len(),
        python_major = args.python_version.0,
        python_minor = args.python_version.1,
        allow_partial = args.allow_partial,
        source_files = tracing::field::Empty,
        complete = tracing::field::Empty,
        diagnostic_count = tracing::field::Empty,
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
            "CLI static-stub production failed"
        );
    } else {
        tracing::info!(
            exit_class = exit.code(),
            operation_code = "ok",
            "CLI static-stub production completed"
        );
    }
    exit
}
