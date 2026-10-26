//! Immutable build facts, independent of Python initialization and current environment variables.

/// Facts recorded when the engine was compiled, separate from a running interpreter.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BuildInfo {
    rustc_version: Option<&'static str>,
    host: &'static str,
    target: &'static str,
    python: PythonBuildInfo,
}

impl BuildInfo {
    /// Version of this generator crate recorded at compile time.
    #[must_use]
    pub const fn generator_version(&self) -> &'static str {
        env!("CARGO_PKG_VERSION")
    }
    /// Exact compatible `PyO3` version recorded by the existing manifest resolver.
    #[must_use]
    pub const fn pyo3_version(&self) -> Option<&'static str> {
        option_env!("PYO3_BINDGEN_PYO3_VERSION")
    }
    /// Build compiler's version response, or unknown if it could not be obtained.
    #[must_use]
    pub const fn rustc_version(&self) -> Option<&'static str> {
        self.rustc_version
    }
    /// Compilation host triple recorded by Cargo.
    #[must_use]
    pub const fn host(&self) -> &'static str {
        self.host
    }
    /// Compilation target triple recorded by Cargo.
    #[must_use]
    pub const fn target(&self) -> &'static str {
        self.target
    }
    /// Resolved Python build and target ABI configuration.
    #[must_use]
    pub const fn python(&self) -> &PythonBuildInfo {
        &self.python
    }
    /// Effective engine/interpreter feature projection; excludes internal publication hooks.
    ///
    /// Cargo feature unification is reflected here even when the caller did not request
    /// the feature directly. This uses the same projection as observed analysis identities.
    #[must_use]
    pub fn effective_features(&self) -> Vec<&'static str> {
        crate::analysis::effective_features()
    }
}

/// `PyO3`'s resolved interpreter configuration and target ABI/link configuration.
///
/// A historical executable or library path need not exist on the running machine.
/// Native discovery records the build interpreter; cross, configuration-file and
/// interpreter-free stable-ABI builds need not detect a host interpreter. The
/// configured version and target ABI version may differ. Neither identifies a
/// PATH executable at runtime.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PythonBuildInfo {
    implementation: &'static str,
    version: (u8, u8),
    executable: Option<&'static str>,
    target_implementation: &'static str,
    target_version: (u8, u8),
    target_abi: &'static str,
    abi_kind: &'static str,
    limited_api: bool,
    free_threaded: bool,
    shared: bool,
    library: Option<&'static str>,
    library_directory: Option<&'static str>,
    pointer_width: Option<u32>,
}

impl PythonBuildInfo {
    /// Interpreter implementation in `PyO3`'s resolved build configuration.
    #[must_use]
    pub const fn implementation(&self) -> &'static str {
        self.implementation
    }
    /// Interpreter major/minor version in `PyO3`'s resolved build configuration.
    ///
    /// This can describe the detected build interpreter or a supplied/default
    /// configuration. Use [`Self::target_version`] for the target ABI minimum.
    #[must_use]
    pub const fn version(&self) -> (u8, u8) {
        self.version
    }
    /// Build interpreter path when `PyO3` recorded one; it may be absent or stale at runtime.
    #[must_use]
    pub const fn executable(&self) -> Option<&'static str> {
        self.executable
    }
    /// Python implementation selected for the compilation target.
    #[must_use]
    pub const fn target_implementation(&self) -> &'static str {
        self.target_implementation
    }
    /// Target ABI major/minor version; a stable ABI uses its minimum supported version.
    #[must_use]
    pub const fn target_version(&self) -> (u8, u8) {
        self.target_version
    }
    /// `PyO3`'s complete target ABI spelling, retained as descriptive metadata.
    #[must_use]
    pub const fn target_abi(&self) -> &'static str {
        self.target_abi
    }
    /// ABI category resolved for this build, such as `CPython` or stable ABI.
    #[must_use]
    pub const fn abi_kind(&self) -> &'static str {
        self.abi_kind
    }
    /// Whether this build uses the limited Python ABI.
    #[must_use]
    pub const fn limited_api(&self) -> bool {
        self.limited_api
    }
    /// Whether this build targets a free-threaded Python ABI.
    #[must_use]
    pub const fn free_threaded(&self) -> bool {
        self.free_threaded
    }
    /// Whether `PyO3` resolved a shared Python library for this build.
    #[must_use]
    pub const fn shared(&self) -> bool {
        self.shared
    }
    /// Build-time Python library path, which may not exist at runtime.
    #[must_use]
    pub const fn library(&self) -> Option<&'static str> {
        self.library
    }
    /// Build-time Python library directory, which may not exist at runtime.
    #[must_use]
    pub const fn library_directory(&self) -> Option<&'static str> {
        self.library_directory
    }
    /// Pointer width recorded for the resolved Python build configuration, if known.
    #[must_use]
    pub const fn pointer_width(&self) -> Option<u32> {
        self.pointer_width
    }
    /// Whether this build supports the diagnostic command's embedded initialization.
    ///
    /// This is a build capability, not proof that runtime startup will succeed.
    #[must_use]
    pub const fn initialization_supported(&self) -> bool {
        !cfg!(any(PyPy, GraalPy, RustPython))
    }
}

/// Read the immutable engine build snapshot without Python or environment access.
///
/// This does not initialize or inspect the currently linked interpreter, execute a
/// Python executable, or verify that historical paths remain available.
#[must_use]
pub fn build_info() -> BuildInfo {
    include!(concat!(env!("OUT_DIR"), "/build_environment.rs"))
}

/// Internal CLI adapter, called only in its fresh, explicitly requested trusted probe.
///
/// Startup may execute Python hooks or terminate the process. Returns false for
/// interpreter builds outside the `CPython` diagnosis boundary. This function is
/// unrelated to reading the immutable build snapshot and is not a supported public API.
#[doc(hidden)]
#[must_use = "check support before continuing with the diagnostic probe"]
pub fn initialize_probe_python() -> bool {
    #[cfg(not(any(PyPy, GraalPy, RustPython)))]
    {
        pyo3::Python::initialize();
        true
    }
    #[cfg(any(PyPy, GraalPy, RustPython))]
    {
        false
    }
}

/// Internal CLI transport for supported pre-initialization C metadata.
#[doc(hidden)]
#[derive(Debug)]
pub struct LinkedPythonMetadata {
    pub version: Option<String>,
    pub build: Option<String>,
    pub compiler: Option<String>,
    pub platform: Option<String>,
    pub initialized: bool,
}

/// Internal compile-gated C API adapter, not a supported public API.
///
/// No initialization, attachment or import occurs. Non-`CPython` builds return None
/// without referencing symbols they may not export or assuming startup safety.
#[doc(hidden)]
pub fn linked_python_metadata() -> Option<LinkedPythonMetadata> {
    #[cfg(not(any(PyPy, GraalPy, RustPython)))]
    {
        use pyo3::ffi;
        // `CPython` documents these APIs as callable before initialization; they expose
        // linked-runtime metadata without attaching to Python or importing `sysconfig`.
        // SAFETY: each `Py_Get*` result is either null or a pointer to a static,
        // NUL-terminated C string, as required by `CStr::from_ptr`; null is checked
        // before conversion. The static storage remains valid while copied below.
        unsafe {
            let string = |value: *const std::ffi::c_char| {
                (!value.is_null()).then(|| {
                    std::ffi::CStr::from_ptr(value)
                        .to_string_lossy()
                        .into_owned()
                })
            };
            Some(LinkedPythonMetadata {
                version: string(ffi::Py_GetVersion()),
                build: string(ffi::Py_GetBuildInfo()),
                compiler: string(ffi::Py_GetCompiler()),
                platform: string(ffi::Py_GetPlatform()),
                initialized: ffi::Py_IsInitialized() != 0,
            })
        }
    }
    #[cfg(any(PyPy, GraalPy, RustPython))]
    {
        None
    }
}
