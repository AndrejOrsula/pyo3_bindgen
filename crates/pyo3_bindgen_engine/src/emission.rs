//! Canonical token/report emission over the private normalized graph.
//!
//! This module is deliberately downstream of source acquisition and normalization.  Its only
//! inputs are the immutable [`crate::normalized::NormalizedGraph`] and an explicit
//! [`EmissionPolicy`]; all token
//! construction, type indexing, model selection, and report assembly stay on this side of the
//! boundary.

const SAFETY_COMMENT_MARKER: &str = "__pyo3_bindgen_internal_safety_comment_marker";

// Artifact formatting turns this explicit emitter marker into a source comment. Public token
// streams cannot carry comments, so strip it before returning tokens or describing their hash.
pub(crate) fn strip_safety_comment_markers(
    tokens: proc_macro2::TokenStream,
) -> proc_macro2::TokenStream {
    use proc_macro2::{Delimiter, Group, TokenTree};

    let mut input = tokens.into_iter().peekable();
    let mut output = proc_macro2::TokenStream::new();
    while let Some(token) = input.next() {
        if matches!(&token, TokenTree::Ident(ident) if ident == SAFETY_COMMENT_MARKER) {
            let mut lookahead = input.clone();
            let is_marker = matches!(lookahead.next(), Some(TokenTree::Punct(punct)) if punct.as_char() == '!')
                && matches!(lookahead.next(), Some(TokenTree::Group(group)) if group.delimiter() == Delimiter::Parenthesis && group.stream().is_empty())
                && matches!(lookahead.next(), Some(TokenTree::Punct(punct)) if punct.as_char() == ';');
            if is_marker {
                input.next();
                input.next();
                input.next();
                continue;
            }
        }

        match token {
            TokenTree::Group(group) => {
                let mut rebuilt = Group::new(
                    group.delimiter(),
                    strip_safety_comment_markers(group.stream()),
                );
                rebuilt.set_span(group.span());
                output.extend([TokenTree::Group(rebuilt)]);
            }
            token => output.extend([token]),
        }
    }
    output
}

mod generation;
#[cfg(test)]
pub(crate) use generation::SELECTED_ROUNDS;
mod model;
mod report;
pub(crate) mod selected;

#[cfg(test)]
#[path = "emission/reference_tests.rs"]
mod reference_tests;

#[cfg(test)]
#[path = "emission/candidate_observation.rs"]
pub(crate) mod candidate_observation;

#[cfg(test)]
pub(crate) use generation::emit_plan;
pub(crate) use generation::{emit, emit_selected_plan};
pub(crate) use model::{
    AsyncTaskAnalysisDecision, AsyncTaskAnalysisLocation, AsyncTaskAnalysisParameter,
    EmissionDecisions, EmissionPolicy, EmittedBindings, EnumMappingDecision, OverloadAnalysisGroup,
    OverloadAnalysisLocation, OverloadAnalysisParameter, OverloadAnalysisSignature, PlanEmission,
    TokenStreamMetadata,
};
pub(crate) use report::{discovery_counts, discovery_summary_message};

#[cfg(test)]
mod tests {
    use super::{EmissionPolicy, TokenStreamMetadata, generation};

    use super::report::OverloadSignatures;
    use crate::Config;
    use crate::normalized::{NormalizedGraph, NormalizedPlan};
    use crate::planning::ImportPrefixes;
    use crate::syntax::common::function_definition::{EmittedSignature, ModuleSignatures};
    use crate::syntax::{Module, Path};
    use pyo3::types::{PyAnyMethods, PyModule};
    use rustc_hash::FxHashMap as HashMap;
    use std::fs::{self, OpenOptions};
    use std::io::{self, Write};
    use std::path::{Path as FsPath, PathBuf};
    use std::process::{Child, Command, ExitStatus, Stdio};
    use std::rc::Rc;
    use std::thread;
    use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

    const LIVE_EMISSION_CHILD_ENV: &str = "PYO3_BINDGEN_LIVE_EMISSION_NO_HOST_IMPORTS_CHILD";
    const LIVE_EMISSION_CHILD_ROLE: &str = "pyo3-bindgen-live-emission-no-host-imports-child-v1";
    const LIVE_EMISSION_CHILD_MARKER_ENV: &str =
        "PYO3_BINDGEN_LIVE_EMISSION_NO_HOST_IMPORTS_MARKER";
    const LIVE_EMISSION_CHILD_MARKER: &[u8] =
        b"pyo3-bindgen-live-emission-no-host-imports-success-v1\n";
    const LIVE_EMISSION_TEST_NAME: &str = "emission::tests::live_emission_performs_no_host_imports";
    const LIVE_EMISSION_CHILD_TIMEOUT: Duration = Duration::from_secs(30);
    const LIVE_EMISSION_CHILD_POLL_INTERVAL: Duration = Duration::from_millis(10);

    struct LiveEmissionMarker {
        directory: PathBuf,
        path: PathBuf,
    }

    impl LiveEmissionMarker {
        fn allocate() -> io::Result<Self> {
            let timestamp = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos();
            for attempt in 0..128_u32 {
                let directory = std::env::temp_dir().join(format!(
                    "pyo3_bindgen_live_emission_{}_{}_{}",
                    std::process::id(),
                    timestamp,
                    attempt,
                ));
                match fs::create_dir(&directory) {
                    Ok(()) => {
                        return Ok(Self {
                            path: directory.join("completed"),
                            directory,
                        });
                    }
                    Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                    Err(error) => return Err(error),
                }
            }
            Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                "could not allocate an exclusive live-emission marker directory",
            ))
        }

        fn path(&self) -> &FsPath {
            &self.path
        }

        fn verify(&self) -> io::Result<()> {
            let marker = fs::read(&self.path)?;
            if marker == LIVE_EMISSION_CHILD_MARKER {
                Ok(())
            } else {
                Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "live-emission child completion marker has unexpected contents",
                ))
            }
        }
    }

    impl Drop for LiveEmissionMarker {
        fn drop(&mut self) {
            if let Err(error) = fs::remove_dir_all(&self.directory) {
                if error.kind() != io::ErrorKind::NotFound {
                    eprintln!(
                        "failed to remove live-emission marker directory {}: {error}",
                        self.directory.display()
                    );
                }
            }
        }
    }

    struct LiveEmissionChild {
        child: Option<Child>,
    }

    impl LiveEmissionChild {
        fn new(child: Child) -> Self {
            Self { child: Some(child) }
        }

        fn try_wait(&mut self) -> io::Result<Option<ExitStatus>> {
            self.child
                .as_mut()
                .expect("live-emission child ownership must be present")
                .try_wait()
        }

        fn release_reaped(&mut self) {
            self.child.take();
        }

        fn kill_and_wait(&mut self) -> io::Result<ExitStatus> {
            let Some(child) = self.child.as_mut() else {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "live-emission child ownership was already released",
                ));
            };
            let kill_error = child.kill().err();
            let wait_result = child.wait();
            if wait_result.is_ok() {
                self.child.take();
            }
            match (kill_error, wait_result) {
                (None, result) => result,
                (Some(kill_error), Ok(status)) => Err(io::Error::other(format!(
                    "live-emission child kill failed after wait reaped status {status}: {kill_error}"
                ))),
                (Some(kill_error), Err(wait_error)) => Err(io::Error::other(format!(
                    "live-emission child kill failed: {kill_error}; wait failed: {wait_error}"
                ))),
            }
        }
    }

    impl Drop for LiveEmissionChild {
        fn drop(&mut self) {
            let Some(mut child) = self.child.take() else {
                return;
            };
            let _ = child.kill();
            let _ = child.wait();
        }
    }

    #[test]
    fn live_emission_performs_no_host_imports() {
        if std::env::var(LIVE_EMISSION_CHILD_ENV).as_deref() == Ok(LIVE_EMISSION_CHILD_ROLE) {
            run_live_emission_no_host_imports();
            let marker_path = PathBuf::from(
                std::env::var_os(LIVE_EMISSION_CHILD_MARKER_ENV)
                    .expect("live-emission child marker path must be provided"),
            );
            let mut marker = OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(marker_path)
                .expect("live-emission child completion marker must be created exclusively");
            marker
                .write_all(LIVE_EMISSION_CHILD_MARKER)
                .expect("live-emission child completion marker must be written");
            marker
                .sync_all()
                .expect("live-emission child completion marker must be synchronized");
            return;
        }

        let marker = LiveEmissionMarker::allocate()
            .expect("live-emission marker directory must be allocated exclusively");
        let mut child = LiveEmissionChild::new(
            Command::new(std::env::current_exe().expect("current test executable must exist"))
                .args(["--exact", LIVE_EMISSION_TEST_NAME, "--nocapture"])
                .env(LIVE_EMISSION_CHILD_ENV, LIVE_EMISSION_CHILD_ROLE)
                .env(LIVE_EMISSION_CHILD_MARKER_ENV, marker.path())
                .stdout(Stdio::inherit())
                .stderr(Stdio::inherit())
                .spawn()
                .expect("live-emission child process must spawn"),
        );
        let deadline = Instant::now() + LIVE_EMISSION_CHILD_TIMEOUT;
        let status = loop {
            match child.try_wait() {
                Ok(Some(status)) => {
                    child.release_reaped();
                    break status;
                }
                Ok(None) if Instant::now() < deadline => {
                    thread::sleep(LIVE_EMISSION_CHILD_POLL_INTERVAL);
                }
                Ok(None) => {
                    let cleanup = child.kill_and_wait();
                    panic!(
                        "live-emission child exceeded {LIVE_EMISSION_CHILD_TIMEOUT:?}; cleanup: {cleanup:?}"
                    );
                }
                Err(error) => {
                    let cleanup = child.kill_and_wait();
                    panic!(
                        "live-emission child status check failed: {error}; cleanup: {cleanup:?}"
                    );
                }
            }
        };
        assert!(
            status.success(),
            "live-emission child failed with status {status}"
        );
        marker
            .verify()
            .expect("live-emission child must prove the exact test completed");
    }

    fn run_live_emission_no_host_imports() {
        let config = Config::default();
        let module = crate::live_operation::with_attached(
            crate::live_operation::LivePolicy::from_config(&config),
            |py| {
                let module = PyModule::from_code(
                    py,
                    pyo3::ffi::c_str!(
                        "class Item:\n    pass\n\ndef make() -> Item:\n    return Item()\n"
                    ),
                    pyo3::ffi::c_str!("emission_probe.py"),
                    pyo3::ffi::c_str!("emission_probe"),
                )?;
                Module::parse(
                    &config,
                    &module,
                    &mut crate::annotation::AnnotationFacts::default(),
                )
            },
        )
        .expect("live fixture parses");
        let mut hashes = HashMap::default();
        hashes.insert(
            module.name.clone(),
            module
                .input_hash()
                .expect("live emission fixture must retain its input hash"),
        );
        let graph = NormalizedGraph::from_live(
            vec![module],
            hashes,
            Vec::new(),
            vec!["test:live_emission".to_owned()],
        )
        .expect("live emission fixture graph must be valid");
        let prefixes = ImportPrefixes::new(
            graph
                .required_import_paths(&config)
                .into_iter()
                .map(|path| (path, Path::from_py("emission_probe"))),
        )
        .expect("live emission import prefixes must be valid");
        let plan = NormalizedPlan::build(&graph, &config, Some(prefixes))
            .expect("live emission fixture plan must build");

        pyo3::Python::attach(|py| {
            let tracker_module = PyModule::from_code(
                py,
                pyo3::ffi::c_str!(
                    "import builtins\n\nclass Tracker:\n    def __init__(self):\n        self.original = builtins.__import__\n        self.calls = []\n    def __call__(self, name, globals=None, locals=None, fromlist=(), level=0):\n        self.calls.append(name)\n        return self.original(name, globals, locals, fromlist, level)\n\ntracker = Tracker()\n"
                ),
                pyo3::ffi::c_str!("emission_import_tracker.py"),
                pyo3::ffi::c_str!("emission_import_tracker"),
            )
            .expect("live emission import tracker module must be created");
            let builtins = py
                .import(pyo3::intern!(py, "builtins"))
                .expect("live emission fixture must import builtins");
            let tracker = tracker_module
                .getattr("tracker")
                .expect("live emission tracker instance must be present");
            let _runtime_permit = crate::io_utils::acquire_python_runtime(py)
                .expect("live emission fixture must acquire the Python runtime permit");
            let _restore =
                crate::runtime_sentinels::TestAttributeRestore::new(py, &builtins, "__import__")
                    .expect("live emission import observer must be restorable");
            builtins
                .setattr("__import__", &tracker)
                .expect("live emission import observer must be installed");
            py.import(pyo3::intern!(py, "typing"))
                .expect("positive control must import typing");
            let positive_control_calls: Vec<String> = tracker
                .getattr("calls")
                .expect("live emission tracker must expose observed calls")
                .extract()
                .expect("positive-control import calls must be strings");
            assert!(
                !positive_control_calls.is_empty(),
                "the import observer must see the deliberate positive-control import"
            );
            tracker
                .getattr("calls")
                .expect("live emission tracker must expose its call list")
                .call_method0(pyo3::intern!(py, "clear"))
                .expect("positive-control import observations must be cleared");
            let result = generation::emit_plan(
                &plan,
                &EmissionPolicy::new(TokenStreamMetadata::Included).with_operation_id("op:test"),
            );
            result.expect("pure emission succeeds");
            // Report the offending module names, not just a count: this invariant has held on
            // GIL builds while failing on free-threaded ones, and a bare count says nothing
            // about which import to chase.
            let calls: Vec<String> = tracker
                .getattr("calls")
                .expect("live emission tracker must expose observed calls")
                .extract()
                .expect("emission import calls must be strings");
            assert!(
                calls.is_empty(),
                "emission must not import host modules, but imported {calls:?}"
            );
        });
    }

    thread_local! {
        static OVERLOAD_PROBES: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    }

    pub(super) fn count_overload_probe() {
        OVERLOAD_PROBES.with(|probes| probes.set(probes.get() + 1));
    }

    fn overload_signature(member: &str, ordinal: Option<usize>) -> EmittedSignature {
        use crate::annotation::CallableKind;
        use crate::syntax::common::function_definition::{MemberKind, Signature, SignatureResult};

        EmittedSignature::module(Rc::new(Signature {
            member: Path::from_py(member),
            kind: MemberKind::Callable(CallableKind::Function),
            ident: quote::format_ident!("value"),
            receiver: false,
            signature_ordinal: ordinal,
            parameters: Vec::new(),
            result: SignatureResult::Constructor,
            call_builder: None,
        }))
    }

    #[test]
    fn overload_locations_are_looked_up_by_path_and_ordinal_instead_of_scanned() {
        let counts = [64, 128].map(|count| {
            let modules = ["pkg", "pkg.alias"].map(|module| ModuleSignatures {
                module: Path::from_py(module),
                signatures: (0..count)
                    .flat_map(|index| {
                        [1, 2].map(|ordinal| {
                            overload_signature(&format!("pkg.f{index}"), Some(ordinal))
                        })
                    })
                    .collect(),
                builders: Vec::new(),
                exports: Vec::new(),
                type_aliases: Vec::new(),
            });
            let lookups: Vec<(String, usize)> = (0..count)
                .flat_map(|index| [1, 2].map(|ordinal| (format!("pkg.f{index}"), ordinal)))
                .collect();
            let mut comparisons = 0_u64;
            let mut scanned = Vec::with_capacity(lookups.len());
            for (path, ordinal) in &lookups {
                let mut found = Vec::new();
                for module in &modules {
                    for emitted in &module.signatures {
                        comparisons += 1;
                        if emitted.signature.member.to_py() == *path
                            && emitted.signature.signature_ordinal == Some(*ordinal)
                        {
                            found.push(module.module.to_py());
                        }
                    }
                }
                scanned.push(found);
            }
            OVERLOAD_PROBES.with(|probes| probes.set(0));
            let index = OverloadSignatures::new(&modules);
            let indexed: Vec<Vec<String>> = lookups
                .iter()
                .map(|(path, ordinal)| {
                    index
                        .get(path, *ordinal)
                        .iter()
                        .map(|(module, _)| module.module.to_py())
                        .collect()
                })
                .collect();
            assert_eq!(indexed, scanned);
            assert!(indexed.iter().all(|found| found == &["pkg", "pkg.alias"]));
            (comparisons, OVERLOAD_PROBES.with(std::cell::Cell::get))
        });
        // The scan compares every lookup with every signature; the index inserts each
        // signature once and probes once per lookup.
        assert_eq!(counts, [(8 * 64 * 64, 6 * 64), (8 * 128 * 128, 6 * 128)]);

        let modules = [ModuleSignatures {
            module: Path::from_py("pkg"),
            signatures: vec![
                overload_signature("pkg.f", None),
                overload_signature("pkg.f", Some(1)),
            ],
            builders: Vec::new(),
            exports: Vec::new(),
            type_aliases: Vec::new(),
        }];
        let index = OverloadSignatures::new(&modules);
        assert_eq!(index.get("pkg.f", 1).len(), 1);
        assert!(index.get("pkg.f", 2).is_empty());
        assert!(index.get("pkg.g", 1).is_empty());
    }
}
