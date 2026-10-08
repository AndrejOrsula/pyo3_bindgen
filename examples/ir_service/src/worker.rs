use pyo3_bindgen::analysis::{AnalysisOutputFailureKind, AnalysisOutputOptions};
use pyo3_bindgen::{
    Codegen, Config, ExternalIrMetadata, GenerationBudget, PyBindgenError, SchemaIr,
};
use serde::de::{self, MapAccess, SeqAccess, Visitor};
use serde::{Deserialize, Serialize};
use serde_json::{Value, value::RawValue};
use std::{
    collections::HashSet,
    io::{self, Read, Write},
    process::ExitCode,
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};

pub(crate) const MAX_REQUEST_BYTES: usize = 1024 * 1024;
pub(crate) const MAX_RUST_BYTES: usize = 8 * 1024 * 1024;
pub(crate) const MAX_RESPONSE_BYTES: usize = 16 * 1024 * 1024;
const MAX_DEFINITIONS: usize = 5_000;
const MAX_MODEL_NODES: usize = 100_000;
const MAX_DEPTH: usize = 32;
static SINGLE_THREADED_BEFORE_SECCOMP: AtomicBool = AtomicBool::new(false);

const SCHEMA: &str = include_str!("../../../schemas/schema_ir.json");

#[derive(Serialize)]
struct ErrorEnvelope<'a> {
    error: ErrorBody<'a>,
}

#[derive(Serialize)]
struct ErrorBody<'a> {
    code: &'a str,
    message: &'a str,
}

#[derive(Serialize)]
struct SuccessEnvelope<'a> {
    rust: &'a str,
    analysis: &'a RawValue,
    report: &'a pyo3_bindgen::GenerationReport,
}

/// Process one request inside the fixed worker. All failures have fixed public text.
pub(crate) fn process(input: &[u8]) -> Vec<u8> {
    match process_inner(input) {
        Ok(response) => response,
        Err(code) => error_response(code),
    }
}

fn process_inner(input: &[u8]) -> Result<Vec<u8>, &'static str> {
    if input.len() > MAX_REQUEST_BYTES {
        return Err("request_too_large");
    }
    reject_duplicate_keys(input)?;
    let document: Value = serde_json::from_slice(input).map_err(|_| "invalid_request")?;
    let schema_document: Value =
        serde_json::from_str(SCHEMA).expect("checked-in IR schema is valid");
    let validator =
        jsonschema::validator_for(&schema_document).expect("checked-in IR schema compiles");
    if validator.iter_errors(&document).next().is_some() {
        return Err("invalid_request");
    }
    let schema_value = document.get("schema").cloned().ok_or("invalid_request")?;
    let schema: SchemaIr = serde_json::from_value(schema_value).map_err(|_| "invalid_request")?;
    let metadata =
        ExternalIrMetadata::from_envelope_json(&schema, input).map_err(|_| "generation_failed")?;

    let budget = GenerationBudget {
        max_definitions: MAX_DEFINITIONS,
        max_recursion_depth: MAX_DEPTH,
        max_model_nodes: MAX_MODEL_NODES,
        max_output_bytes: MAX_RUST_BYTES,
        max_wall_time: Duration::from_secs(10),
        // Process memory is enforced by the backend cgroup, not an RSS delta estimate.
        max_peak_rss_delta_bytes: None,
    };
    let output = Codegen::new(Config::default())
        .with_external_ir_metadata(metadata)
        .map_err(|error| generation_error_code(&error))?
        .with_budget(budget)
        .modules_from_ir(schema)
        .map_err(|error| generation_error_code(&error))?
        .generate_artifact_with_analysis_output(
            AnalysisOutputOptions::default().with_max_bytes(MAX_RESPONSE_BYTES),
        )
        .map_err(|failure| {
            if failure.kind() == AnalysisOutputFailureKind::ByteLimit {
                "generation_limit_exceeded"
            } else {
                failure
                    .generation_error()
                    .map_or("generation_failed", generation_error_code)
            }
        })?;

    let analyzed = output.analyzed();
    let generated = analyzed.generated();
    let rust = generated.artifact.contents();
    if rust.len() > MAX_RUST_BYTES {
        return Err("generation_limit_exceeded");
    }
    let analysis_json = output.sidecar().contents();
    let analysis =
        RawValue::from_string(analysis_json.to_owned()).map_err(|_| "generation_failed")?;
    let envelope = SuccessEnvelope {
        rust,
        analysis: &analysis,
        report: &generated.report,
    };
    let mut response = LimitedVec::new(MAX_RESPONSE_BYTES);
    serde_json::to_writer(&mut response, &envelope).map_err(|_| "response_too_large")?;
    response.finish()
}

fn generation_error_code(error: &PyBindgenError) -> &'static str {
    match error {
        PyBindgenError::ResourceLimitExceeded(_) => "generation_limit_exceeded",
        _ => "generation_failed",
    }
}

fn reject_duplicate_keys(input: &[u8]) -> Result<(), &'static str> {
    let mut deserializer = serde_json::Deserializer::from_slice(input);
    NoDuplicateJson::deserialize(&mut deserializer).map_err(|_| "invalid_request")?;
    deserializer.end().map_err(|_| "invalid_request")
}

/// Recursively scan JSON object keys without materializing request values.
/// Serde decodes escaped key spellings before this visitor compares them.
struct NoDuplicateJson;

impl<'de> serde::Deserialize<'de> for NoDuplicateJson {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        deserializer.deserialize_any(NoDuplicateVisitor)
    }
}

struct NoDuplicateVisitor;

impl<'de> Visitor<'de> for NoDuplicateVisitor {
    type Value = NoDuplicateJson;

    fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("a JSON value without duplicate object keys")
    }

    fn visit_bool<E>(self, _value: bool) -> Result<Self::Value, E> {
        Ok(NoDuplicateJson)
    }

    fn visit_i64<E>(self, _value: i64) -> Result<Self::Value, E> {
        Ok(NoDuplicateJson)
    }

    fn visit_u64<E>(self, _value: u64) -> Result<Self::Value, E> {
        Ok(NoDuplicateJson)
    }

    fn visit_i128<E>(self, _value: i128) -> Result<Self::Value, E> {
        Ok(NoDuplicateJson)
    }

    fn visit_u128<E>(self, _value: u128) -> Result<Self::Value, E> {
        Ok(NoDuplicateJson)
    }

    fn visit_f64<E>(self, _value: f64) -> Result<Self::Value, E> {
        Ok(NoDuplicateJson)
    }

    fn visit_str<E>(self, _value: &str) -> Result<Self::Value, E> {
        Ok(NoDuplicateJson)
    }

    fn visit_string<E>(self, _value: String) -> Result<Self::Value, E> {
        Ok(NoDuplicateJson)
    }

    fn visit_unit<E>(self) -> Result<Self::Value, E> {
        Ok(NoDuplicateJson)
    }

    fn visit_none<E>(self) -> Result<Self::Value, E> {
        Ok(NoDuplicateJson)
    }

    fn visit_seq<A>(self, mut sequence: A) -> Result<Self::Value, A::Error>
    where
        A: SeqAccess<'de>,
    {
        while sequence.next_element::<NoDuplicateJson>()?.is_some() {}
        Ok(NoDuplicateJson)
    }

    fn visit_map<A>(self, mut object: A) -> Result<Self::Value, A::Error>
    where
        A: MapAccess<'de>,
    {
        let mut keys = HashSet::new();
        while let Some(key) = object.next_key::<String>()? {
            if !keys.insert(key) {
                return Err(de::Error::custom("duplicate object key"));
            }
            object.next_value::<NoDuplicateJson>()?;
        }
        Ok(NoDuplicateJson)
    }
}

fn error_response(code: &'static str) -> Vec<u8> {
    let message = match code {
        "request_too_large" => "The request exceeds the service limit.",
        "generation_limit_exceeded" => "The IR exceeds a generation resource limit.",
        "response_too_large" => "The generated response exceeds the service limit.",
        "invalid_request" => "The request is not a valid external IR envelope.",
        _ => "The generator could not process this request.",
    };
    serde_json::to_vec(&ErrorEnvelope {
        error: ErrorBody { code, message },
    })
    .expect("fixed service error serializes")
}

struct LimitedVec {
    bytes: Vec<u8>,
    limit: usize,
}

impl LimitedVec {
    fn new(limit: usize) -> Self {
        Self {
            bytes: Vec::with_capacity(limit.min(64 * 1024)),
            limit,
        }
    }

    fn finish(self) -> Result<Vec<u8>, &'static str> {
        Ok(self.bytes)
    }
}

impl Write for LimitedVec {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let attempted = self.bytes.len().saturating_add(bytes.len());
        if attempted > self.limit {
            return Err(io::Error::new(io::ErrorKind::WriteZero, "response limit"));
        }
        self.bytes.extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Read one bounded worker request, then write exactly one bounded JSON response.
pub fn run_worker_stdio() -> ExitCode {
    if !install_worker_seccomp() {
        return ExitCode::FAILURE;
    }
    let mut input = Vec::new();
    if io::stdin()
        .take((MAX_REQUEST_BYTES as u64) + 1)
        .read_to_end(&mut input)
        .is_err()
    {
        let _ = io::stdout().write_all(&error_response("invalid_request"));
        return ExitCode::from(1);
    }
    let response = process(&input);
    if io::stdout().write_all(&response).is_err() || io::stdout().flush().is_err() {
        return ExitCode::from(1);
    }
    ExitCode::SUCCESS
}

/// The sandbox backend verifies this fixed evidence protocol before enabling requests.
pub fn run_sandbox_probe_stdio() -> ExitCode {
    if !install_worker_seccomp() {
        return ExitCode::FAILURE;
    }
    let evidence = sandbox_probe::evidence();
    let mut stdout = io::stdout().lock();
    if serde_json::to_writer(&mut stdout, &evidence).is_err()
        || stdout.write_all(b"\n").is_err()
        || stdout.flush().is_err()
    {
        return ExitCode::from(1);
    }
    // Keep the transient service and its cgroup alive until the parent has read the
    // evidence and explicitly closes stdin.
    let mut stdin = io::stdin().lock();
    let mut discard = [0_u8; 1];
    while matches!(stdin.read(&mut discard), Ok(count) if count != 0) {}
    ExitCode::SUCCESS
}

#[cfg(all(
    target_os = "linux",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
fn install_worker_seccomp() -> bool {
    const BPF_LD_W_ABS: u16 = 0x20;
    const BPF_JMP_JEQ_K: u16 = 0x15;
    const BPF_JMP_JSET_K: u16 = 0x45;
    const BPF_RET_K: u16 = 0x06;
    const SECCOMP_RET_ALLOW: u32 = 0x7fff_0000;
    const SECCOMP_RET_ERRNO: u32 = 0x0005_0000;
    const SECCOMP_RET_KILL_PROCESS: u32 = 0x8000_0000;
    const SECCOMP_RET_ENOSYS: u32 = SECCOMP_RET_ERRNO | libc::ENOSYS as u32;
    const OFFSET_ARCH: u32 = 4;
    const OFFSET_SYSCALL: u32 = 0;
    const OFFSET_ARGUMENT_0: u32 = 16;
    const NAMESPACE_CLONE_FLAGS: u32 = 0x0200_0000 // CLONE_NEWCGROUP
        | 0x0400_0000 // CLONE_NEWUTS
        | 0x0800_0000 // CLONE_NEWIPC
        | 0x1000_0000 // CLONE_NEWUSER
        | 0x2000_0000 // CLONE_NEWPID
        | 0x4000_0000 // CLONE_NEWNET
        | 0x0002_0000 // CLONE_NEWNS
        | 0x0000_0080; // CLONE_NEWTIME

    let Ok(tasks) = std::fs::read_dir("/proc/self/task") else {
        return false;
    };
    let mut tasks = tasks;
    if tasks.next().is_none() || tasks.next().is_some() {
        return false;
    }
    SINGLE_THREADED_BEFORE_SECCOMP.store(true, Ordering::Release);

    #[cfg(target_arch = "x86_64")]
    const AUDIT_ARCH: u32 = 0xc000_003e;
    #[cfg(target_arch = "aarch64")]
    const AUDIT_ARCH: u32 = 0xc000_00b7;

    fn instruction(code: u16, jt: u8, jf: u8, k: u32) -> libc::sock_filter {
        libc::sock_filter { code, jt, jf, k }
    }

    let mut filter = vec![
        instruction(BPF_LD_W_ABS, 0, 0, OFFSET_ARCH),
        instruction(BPF_JMP_JEQ_K, 1, 0, AUDIT_ARCH),
        instruction(BPF_RET_K, 0, 0, SECCOMP_RET_KILL_PROCESS),
        instruction(BPF_LD_W_ABS, 0, 0, OFFSET_SYSCALL),
    ];
    #[cfg(target_arch = "x86_64")]
    filter.extend([
        instruction(BPF_JMP_JSET_K, 0, 1, 0x4000_0000), // Reject the x32 syscall ABI.
        instruction(BPF_RET_K, 0, 0, SECCOMP_RET_KILL_PROCESS),
    ]);

    for syscall in [
        libc::SYS_mount,
        libc::SYS_umount2,
        libc::SYS_pivot_root,
        libc::SYS_chroot,
        libc::SYS_unshare,
        libc::SYS_setns,
        libc::SYS_fsopen,
        libc::SYS_fsconfig,
        libc::SYS_fsmount,
        libc::SYS_move_mount,
        libc::SYS_open_tree,
        libc::SYS_mount_setattr,
    ] {
        filter.push(instruction(BPF_JMP_JEQ_K, 0, 1, syscall as u32));
        filter.push(instruction(
            BPF_RET_K,
            0,
            0,
            SECCOMP_RET_ERRNO | libc::EPERM as u32,
        ));
    }

    // clone3 is denied with ENOSYS so libc and Rust can fall back to clone.
    filter.extend([
        instruction(BPF_JMP_JEQ_K, 0, 1, libc::SYS_clone3 as u32),
        instruction(BPF_RET_K, 0, 0, SECCOMP_RET_ENOSYS),
        instruction(BPF_JMP_JEQ_K, 0, 3, libc::SYS_clone as u32),
        instruction(BPF_LD_W_ABS, 0, 0, OFFSET_ARGUMENT_0),
        instruction(BPF_JMP_JSET_K, 0, 1, NAMESPACE_CLONE_FLAGS),
        instruction(BPF_RET_K, 0, 0, SECCOMP_RET_ERRNO | libc::EPERM as u32),
        instruction(BPF_RET_K, 0, 0, SECCOMP_RET_ALLOW),
    ]);

    if filter.len() > u16::MAX as usize
        || unsafe { libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) } != 0
    {
        return false;
    }
    let mut program = libc::sock_fprog {
        len: filter.len() as u16,
        filter: filter.as_mut_ptr(),
    };
    // SAFETY: `program` points to a live BPF instruction slice for the duration of prctl.
    if unsafe {
        libc::prctl(
            libc::PR_SET_SECCOMP,
            libc::SECCOMP_MODE_FILTER,
            &mut program as *mut libc::sock_fprog as libc::c_ulong,
            0,
            0,
        )
    } != 0
    {
        return false;
    }
    // SAFETY: PR_GET_SECCOMP and PR_GET_NO_NEW_PRIVS do not dereference pointers.
    unsafe {
        libc::prctl(libc::PR_GET_SECCOMP, 0, 0, 0, 0) == libc::SECCOMP_MODE_FILTER as libc::c_int
            && libc::prctl(libc::PR_GET_NO_NEW_PRIVS, 0, 0, 0, 0) == 1
    }
}

#[cfg(not(all(
    target_os = "linux",
    any(target_arch = "x86_64", target_arch = "aarch64")
)))]
fn install_worker_seccomp() -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    fn error_code(response: &[u8]) -> String {
        serde_json::from_slice::<Value>(response).unwrap()["error"]["code"]
            .as_str()
            .unwrap()
            .to_owned()
    }

    #[test]
    fn accepts_the_strict_envelope_and_returns_the_artifact_manifest() {
        let response =
            process(br#"{"schema":{"modules":[{"name":"example","is_package":false}]}}"#);
        let value: Value = serde_json::from_slice(&response).unwrap();
        assert!(value.get("error").is_none(), "worker returned {value}");
        assert!(!value["rust"].as_str().unwrap().is_empty());
        assert!(value["analysis"].is_object());
        assert!(value["report"].is_object());
    }

    #[test]
    fn preserves_complete_stub_overloads_as_unconsumed_generation_metadata() {
        let request = serde_json::json!({
            "schema": {"modules": [{"name": "example", "is_package": false}]},
            "extensions": {
                "pyo3_bindgen.stub": {
                    "producer_version": "0.1.0",
                    "target": {"python_major": 3, "python_minor": 12, "platform": "linux"},
                    "schema_identity": {
                        "algorithm": "pyo3_bindgen.schema_ir.serde_json",
                        "sha256": "e85cb5e0ec798d2980982c9c51559f7e31778bb2bbc01567ce31e3eab2afff4c",
                        "bytes": 51
                    },
                    "sources": [],
                    "complete": true,
                    "diagnostics": [],
                    "overloads": [{
                        "path": "example.lookup",
                        "kind": "Function",
                        "signatures": [
                            {"parameters": [], "return_type": "int"},
                            {"parameters": [{
                                "name": "key",
                                "kind": "positional_or_keyword",
                                "annotation": "str",
                                "has_default": false
                            }], "return_type": "str"}
                        ]
                    }]
                }
            }
        });
        let request = serde_json::to_vec(&request).unwrap();
        let response = process(&request);
        let value: Value = serde_json::from_slice(&response).unwrap();
        assert!(value.get("error").is_none(), "worker returned {value}");
        assert!(value["rust"].as_str().unwrap().contains("pub mod example"));
        assert_eq!(value["report"]["complete"], true);
        assert!(
            value["report"]["diagnostics"]
                .as_array()
                .unwrap()
                .iter()
                .any(|diagnostic| diagnostic["code"] == "overload_unconsumed"),
            "recognized complete metadata must report the omitted overload: {}",
            value["report"]
        );
        assert!(
            !value["rust"].as_str().unwrap().contains("lookup"),
            "service must not enable overload generation"
        );
    }

    #[test]
    fn unknown_extensions_do_not_change_default_replay() {
        let ordinary =
            process(br#"{"schema":{"modules":[{"name":"example","is_package":false}]} }"#);
        let extended = process(
            br#"{"schema":{"modules":[{"name":"example","is_package":false}]},"extensions":{"future.vendor":{"version":9,"data":[1,2,3]}}}"#,
        );
        let ordinary: Value = serde_json::from_slice(&ordinary).unwrap();
        let extended: Value = serde_json::from_slice(&extended).unwrap();
        assert_eq!(ordinary["rust"], extended["rust"]);
        assert_eq!(
            ordinary["report"]["diagnostics"],
            extended["report"]["diagnostics"]
        );
    }

    #[test]
    fn rejects_bare_ir_and_unknown_fields_at_every_envelope_level() {
        assert_eq!(
            error_code(&process(br#"{"modules":[]}"#)),
            "invalid_request"
        );
        assert_eq!(
            error_code(&process(br#"{"schema":{"modules":[]},"oops":true}"#)),
            "invalid_request"
        );
        assert_eq!(
            error_code(&process(
                br#"{"schema":{"modules":[{"name":"x","is_package":false,"surprise":0}]}}"#
            )),
            "invalid_request"
        );
    }

    #[test]
    fn rejects_duplicate_keys_even_when_escaped_or_in_extensions() {
        for request in [
            br#"{"schema":{"modules":[]},"schema":{"modules":[]}}"#.as_slice(),
            br#"{"schema":{"modules":[{"name":"x","name":"x","is_package":false}]}}"#.as_slice(),
            br#"{"schema":{"modules":[]},"extensions":{"x":{"a":1,"a":2}}}"#.as_slice(),
            br#"{"schema":{"modules":[]},"extensions":{"x":{"$serde_json::private::Number":{"nested":1,"nested":2}}}}"#.as_slice(),
            br#"{"schema":{"modules":[]},"extensions":{"k\u0065y":1,"key":1}}"#.as_slice(),
        ] {
            assert_eq!(error_code(&process(request)), "invalid_request");
        }
    }

    #[test]
    fn rejects_oversized_requests_before_schema_lowering() {
        assert_eq!(
            error_code(&process(&vec![b' '; MAX_REQUEST_BYTES + 1])),
            "request_too_large"
        );
    }

    #[test]
    fn reports_definition_budget_excess_with_a_stable_limit_code() {
        let functions: Vec<_> = (0..=MAX_DEFINITIONS)
            .map(|index| {
                serde_json::json!({
                    "name": format!("budgeted.f{index}"),
                    "kind": "Function"
                })
            })
            .collect();
        let request = serde_json::json!({
            "schema": {
                "modules": [{
                    "name": "budgeted",
                    "is_package": false,
                    "functions": functions
                }]
            }
        });
        let bytes = serde_json::to_vec(&request).unwrap();
        assert!(bytes.len() < MAX_REQUEST_BYTES);
        assert_eq!(error_code(&process(&bytes)), "generation_limit_exceeded");
    }
}

mod sandbox_probe {
    use super::{Ordering, SINGLE_THREADED_BEFORE_SECCOMP};
    use serde::Serialize;
    use std::ffi::CString;
    use std::net::{SocketAddr, TcpStream};
    use std::time::Duration;

    const TMPFS_BYTES: u64 = 64 * 1024 * 1024;

    #[derive(Serialize)]
    pub(super) struct Evidence {
        pub memory_max: String,
        pub memory_swap_max: String,
        pub pids_max: String,
        pub tmpfs_bytes: u64,
        pub tmpfs_nosuid: bool,
        pub tmpfs_nodev: bool,
        pub tmpfs_noexec: bool,
        pub cap_eff: String,
        pub cap_bnd: String,
        pub network_namespace: bool,
        pub root_readonly: bool,
        pub dev_readonly: bool,
        pub proc_readonly: bool,
        pub other_mounts_readonly: bool,
        pub tmpfs_overflow_denied: bool,
        pub seccomp_filter_installed: bool,
        pub no_new_privs: bool,
        pub namespace_creation_denied: bool,
        pub mount_denied: bool,
        pub single_threaded_before_filter: bool,
    }

    pub(super) fn evidence() -> Evidence {
        let cgroup = cgroup_dir();
        let mount_options = tmp_mount_options();
        Evidence {
            version: 1,
            memory_max: read(&cgroup.join("memory.max")),
            memory_swap_max: read(&cgroup.join("memory.swap.max")),
            pids_max: read(&cgroup.join("pids.max")),
            tmpfs_bytes: tmpfs_capacity(),
            tmpfs_nosuid: mount_options.contains("nosuid"),
            tmpfs_nodev: mount_options.contains("nodev"),
            tmpfs_noexec: mount_options.contains("noexec"),
            cap_eff: read_status("CapEff"),
            cap_bnd: read_status("CapBnd"),
            network_namespace: network_isolated(),
            root_readonly: root_is_readonly(),
            dev_readonly: mount_readonly("/dev"),
            proc_readonly: mount_readonly("/proc"),
            other_mounts_readonly: other_mounts_readonly(),
            tmpfs_overflow_denied: tmpfs_overflow_denied(),
            seccomp_filter_installed: seccomp_filter_installed(),
            no_new_privs: no_new_privs(),
            namespace_creation_denied: namespace_creation_denied(),
            mount_denied: mount_denied(),
            single_threaded_before_filter: SINGLE_THREADED_BEFORE_SECCOMP.load(Ordering::Acquire),
        }
    }

    fn seccomp_filter_installed() -> bool {
        // SAFETY: PR_GET_SECCOMP does not dereference pointers.
        unsafe {
            libc::prctl(libc::PR_GET_SECCOMP, 0, 0, 0, 0)
                == libc::SECCOMP_MODE_FILTER as libc::c_int
        }
    }

    fn no_new_privs() -> bool {
        // SAFETY: PR_GET_NO_NEW_PRIVS does not dereference pointers.
        unsafe { libc::prctl(libc::PR_GET_NO_NEW_PRIVS, 0, 0, 0, 0) == 1 }
    }

    fn namespace_creation_denied() -> bool {
        // SAFETY: This probe intentionally requests user and mount namespace creation.
        let unshare = unsafe { libc::unshare(libc::CLONE_NEWUSER | libc::CLONE_NEWNS) };
        let unshare_denied =
            unshare == -1 && std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM);

        // CLONE_VM with a null stack is invalid and cannot create a child if filtering fails.
        // SAFETY: The namespace request must be denied before kernel argument validation.
        let clone = unsafe {
            libc::syscall(
                libc::SYS_clone,
                (libc::CLONE_NEWUSER | libc::CLONE_NEWNS | libc::CLONE_VM | libc::SIGCHLD)
                    as libc::c_ulong,
                0,
                0,
                0,
                0,
            )
        };
        let clone_denied =
            clone == -1 && std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM);

        // SAFETY: Null clone3 arguments are invalid; the filter must return ENOSYS first.
        let clone3 = unsafe {
            libc::syscall(
                libc::SYS_clone3,
                std::ptr::null::<libc::c_void>(),
                0 as libc::c_ulong,
            )
        };
        let clone3_denied =
            clone3 == -1 && std::io::Error::last_os_error().raw_os_error() == Some(libc::ENOSYS);
        unshare_denied && clone_denied && clone3_denied
    }

    fn mount_denied() -> bool {
        // Null arguments are intentionally invalid; seccomp must reject before kernel parsing.
        // SAFETY: The syscall is filtered before dereferencing these null pointers.
        let mount = unsafe {
            libc::mount(
                std::ptr::null(),
                std::ptr::null(),
                std::ptr::null(),
                0,
                std::ptr::null(),
            )
        };
        let mount_denied =
            mount == -1 && std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM);
        let other_mount_syscalls = [
            libc::SYS_umount2,
            libc::SYS_pivot_root,
            libc::SYS_chroot,
            libc::SYS_fsopen,
            libc::SYS_fsconfig,
            libc::SYS_fsmount,
            libc::SYS_move_mount,
            libc::SYS_open_tree,
            libc::SYS_mount_setattr,
        ];
        mount_denied
            && other_mount_syscalls.iter().all(|syscall| {
                // SAFETY: All-zero arguments are invalid; the filter must reject by syscall id.
                let result = unsafe {
                    libc::syscall(
                        *syscall,
                        0 as libc::c_ulong,
                        0 as libc::c_ulong,
                        0 as libc::c_ulong,
                        0 as libc::c_ulong,
                        0 as libc::c_ulong,
                        0 as libc::c_ulong,
                    )
                };
                result == -1 && std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
            })
    }

    fn read(path: &std::path::Path) -> String {
        std::fs::read_to_string(path)
            .map(|value| value.trim().to_owned())
            .unwrap_or_default()
    }

    fn cgroup_dir() -> std::path::PathBuf {
        let path = std::fs::read_to_string("/proc/self/cgroup")
            .ok()
            .and_then(|contents| {
                contents.lines().find_map(|line| {
                    let (hierarchy, relative) = line.split_once("::")?;
                    (hierarchy == "0").then(|| relative.to_owned())
                })
            })
            .unwrap_or_default();
        let mut result = std::path::PathBuf::from("/sys/fs/cgroup");
        for part in path.split('/').filter(|part| !part.is_empty()) {
            if part == "." || part == ".." {
                return std::path::PathBuf::new();
            }
            result.push(part);
        }
        result
    }

    fn read_status(name: &str) -> String {
        std::fs::read_to_string("/proc/self/status")
            .ok()
            .and_then(|status| {
                status
                    .lines()
                    .find(|line| line.starts_with(&format!("{name}:")))
                    .map(|line| {
                        line.split_whitespace()
                            .nth(1)
                            .unwrap_or_default()
                            .to_owned()
                    })
            })
            .unwrap_or_default()
    }

    fn tmp_mount_options() -> String {
        mount_options("/tmp")
    }

    fn mount_options(mountpoint: &str) -> String {
        std::fs::read_to_string("/proc/self/mountinfo")
            .ok()
            .and_then(|mounts| {
                mounts.lines().find_map(|line| {
                    let (before, _) = line.split_once(" - ")?;
                    let fields: Vec<_> = before.split_whitespace().collect();
                    if fields.get(4).copied() != Some(mountpoint) {
                        return None;
                    }
                    Some(fields.get(5).copied().unwrap_or_default().to_owned())
                })
            })
            .unwrap_or_default()
    }

    fn mount_readonly(mountpoint: &str) -> bool {
        let Ok(mounts) = std::fs::read_to_string("/proc/self/mountinfo") else {
            return false;
        };
        let target = std::path::Path::new(mountpoint);
        let mut covering_mount = None;
        for line in mounts.lines() {
            let Some((before, _)) = line.split_once(" - ") else {
                return false;
            };
            let fields: Vec<_> = before.split_whitespace().collect();
            let (Some(path), Some(options)) = (fields.get(4), fields.get(5)) else {
                return false;
            };
            let path = std::path::Path::new(path);
            if target.starts_with(path) {
                let depth = path.components().count();
                let readonly = options.split(',').any(|option| option == "ro");
                if covering_mount.is_none_or(|(current_depth, _)| depth >= current_depth) {
                    covering_mount = Some((depth, readonly));
                }
            }
        }
        covering_mount.is_some_and(|(_, readonly)| readonly)
    }

    fn other_mounts_readonly() -> bool {
        let Some(mounts) = std::fs::read_to_string("/proc/self/mountinfo").ok() else {
            return false;
        };
        let mut visible_mounts = std::collections::BTreeMap::new();
        for line in mounts.lines() {
            let Some((before, after)) = line.split_once(" - ") else {
                return false;
            };
            let fields: Vec<_> = before.split_whitespace().collect();
            let Some(mountpoint) = fields.get(4).copied() else {
                return false;
            };
            let Some(mount_options) = fields.get(5).copied() else {
                return false;
            };
            let Some(filesystem) = after.split_whitespace().next() else {
                return false;
            };
            // Repeated mountpoints represent stacked mounts; the last entry is visible.
            visible_mounts.insert(
                mountpoint.to_owned(),
                (filesystem.to_owned(), mount_options.to_owned()),
            );
        }
        let Some((tmpfs, options)) = visible_mounts.get("/tmp") else {
            return false;
        };
        if tmpfs != "tmpfs" || !options.split(',').any(|option| option == "rw") {
            return false;
        }
        visible_mounts.iter().all(|(mountpoint, (_, options))| {
            mountpoint == "/tmp" || options.split(',').any(|option| option == "ro")
        })
    }

    fn root_is_readonly() -> bool {
        let suffix = std::process::id();
        let root_file = format!("/probe-root-write-{suffix}");
        let runtime_file = format!("/usr/bin/.ir-service-write-probe-{suffix}");
        let runtime_parent = format!("/usr/bin/.ir-service-parent-probe-{suffix}");
        readonly_file_creation(&root_file)
            && readonly_file_creation(&runtime_file)
            && readonly_directory_creation(&runtime_parent)
    }

    fn readonly_file_creation(path: &str) -> bool {
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(path)
        {
            Err(error) => error.raw_os_error() == Some(libc::EROFS),
            Ok(file) => {
                drop(file);
                let _ = std::fs::remove_file(path);
                false
            }
        }
    }

    fn readonly_directory_creation(path: &str) -> bool {
        match std::fs::create_dir(path) {
            Err(error) => error.raw_os_error() == Some(libc::EROFS),
            Ok(()) => {
                let nested_file = std::path::Path::new(path).join("probe");
                if let Ok(file) = std::fs::OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(&nested_file)
                {
                    drop(file);
                    let _ = std::fs::remove_file(nested_file);
                }
                let _ = std::fs::remove_dir(path);
                false
            }
        }
    }

    fn tmpfs_overflow_denied() -> bool {
        use std::io::Write;

        const CHUNK_BYTES: usize = 64 * 1024;
        let path = "/tmp/.ir-service-tmpfs-overflow-probe";
        let Ok(mut file) = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(path)
        else {
            return false;
        };
        let bytes = vec![0x5a; CHUNK_BYTES];
        let mut attempted_bytes = 0_u64;
        let overflow_denied = loop {
            if attempted_bytes >= TMPFS_BYTES.saturating_add(CHUNK_BYTES as u64) {
                break false;
            }
            attempted_bytes = attempted_bytes.saturating_add(CHUNK_BYTES as u64);
            match file.write_all(&bytes) {
                Ok(()) => {}
                Err(error) => {
                    break attempted_bytes >= TMPFS_BYTES
                        && error.raw_os_error() == Some(libc::ENOSPC);
                }
            }
        };
        drop(file);
        let removed = std::fs::remove_file(path).is_ok();
        overflow_denied && removed
    }

    fn tmpfs_capacity() -> u64 {
        let Ok(path) = CString::new("/tmp") else {
            return 0;
        };
        let mut stats = std::mem::MaybeUninit::<libc::statvfs>::uninit();
        // SAFETY: path is a NUL-terminated static path and stats points to writable storage.
        let status = unsafe { libc::statvfs(path.as_ptr(), stats.as_mut_ptr()) };
        if status != 0 {
            return 0;
        }
        // SAFETY: statvfs initialized the output after returning success.
        let stats = unsafe { stats.assume_init() };
        stats.f_blocks.saturating_mul(stats.f_frsize)
    }

    fn network_isolated() -> bool {
        let probe_addr = std::env::var("IR_SERVICE_NETWORK_PROBE_ADDR")
            .ok()
            .and_then(|value| value.parse::<SocketAddr>().ok());
        let probe_denied = probe_addr.is_some_and(|addr| {
            TcpStream::connect_timeout(&addr, Duration::from_millis(200)).is_err()
        });
        let routes_are_loopback_only =
            std::fs::read_to_string("/proc/net/route")
                .ok()
                .is_some_and(|routes| {
                    routes
                        .lines()
                        .skip(1)
                        .all(|line| line.split_whitespace().next() == Some("lo"))
                });
        let devices_are_loopback_only =
            std::fs::read_to_string("/proc/net/dev")
                .ok()
                .is_some_and(|devices| {
                    let names: Vec<_> = devices
                        .lines()
                        .skip(2)
                        .filter_map(|line| line.split_once(':').map(|(name, _)| name.trim()))
                        .collect();
                    names.as_slice() == ["lo"]
                });
        probe_denied && routes_are_loopback_only && devices_are_loopback_only
    }
}
