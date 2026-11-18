use super::StubFailure;
use std::path::PathBuf;

/// The Python and platform profile used to choose statically guarded declarations.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct StubTargetProfile {
    pub(super) python_major: u8,
    pub(super) python_minor: u8,
    pub(super) platform: String,
}

impl StubTargetProfile {
    /// Create a target profile from a Python major/minor version and `sys.platform` value.
    ///
    /// # Errors
    ///
    /// Returns an error if the version or platform value is invalid.
    pub fn try_new(
        python_major: u8,
        python_minor: u8,
        platform: impl Into<String>,
    ) -> Result<Self, StubFailure> {
        let platform: String = platform.into();
        if python_major == 0
            || platform.is_empty()
            || platform.len() > 128
            || !platform
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'.'))
        {
            return Err(StubFailure::InvalidTargetProfile);
        }
        Ok(Self {
            python_major,
            python_minor,
            platform,
        })
    }

    /// Return the target's Python major version.
    #[must_use]
    pub const fn python_major(&self) -> u8 {
        self.python_major
    }

    /// Return the target's Python minor version.
    #[must_use]
    pub const fn python_minor(&self) -> u8 {
        self.python_minor
    }

    /// Return the target's `sys.platform` spelling.
    #[must_use]
    pub fn platform(&self) -> &str {
        &self.platform
    }
}

/// Independent acquisition limits for static stub inputs.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct StubLimits {
    pub(super) max_files: usize,
    pub(super) max_file_bytes: usize,
    pub(super) max_total_bytes: usize,
    pub(super) max_syntax_nodes: usize,
    pub(super) max_nesting: usize,
}

impl Default for StubLimits {
    fn default() -> Self {
        Self {
            max_files: 1_024,
            max_file_bytes: 8 * 1024 * 1024,
            max_total_bytes: 32 * 1024 * 1024,
            max_syntax_nodes: 100_000,
            max_nesting: 64,
        }
    }
}

impl StubLimits {
    /// Set the maximum number of distinct `.pyi` files acquired.
    /// This also independently caps explicit source roots. Root handles do not count as
    /// acquired files.
    #[must_use]
    pub fn with_max_files(mut self, limit: usize) -> Self {
        self.max_files = limit;
        self
    }

    /// Set the maximum byte length of one `.pyi` file.
    #[must_use]
    pub fn with_max_file_bytes(mut self, limit: usize) -> Self {
        self.max_file_bytes = limit;
        self
    }

    /// Set the maximum combined byte length of acquired `.pyi` files.
    #[must_use]
    pub fn with_max_total_bytes(mut self, limit: usize) -> Self {
        self.max_total_bytes = limit;
        self
    }

    /// Set the maximum syntax-node count accepted for one file.
    #[must_use]
    pub fn with_max_syntax_nodes(mut self, limit: usize) -> Self {
        self.max_syntax_nodes = limit;
        self
    }

    /// Set the maximum syntax nesting depth accepted for one file.
    #[must_use]
    pub fn with_max_nesting(mut self, limit: usize) -> Self {
        self.max_nesting = limit;
        self
    }
}

/// Configuration for one static stub acquisition.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct StubOptions {
    pub(super) profile: StubTargetProfile,
    pub(super) source_roots: Vec<PathBuf>,
    pub(super) module_names: Vec<String>,
    pub(super) allow_partial: bool,
    pub(super) limits: StubLimits,
}

impl StubOptions {
    /// Start a request with an explicit target profile.
    #[must_use]
    pub fn new(profile: StubTargetProfile) -> Self {
        Self {
            profile,
            source_roots: Vec::new(),
            module_names: Vec::new(),
            allow_partial: false,
            limits: StubLimits::default(),
        }
    }

    /// Add one explicit source root. Roots are probed by exact module path and never
    /// enumerated.
    ///
    /// Roots are not a priority list: every root is checked for each module, and a
    /// module must resolve to exactly one `.pyi` file across all roots. A module
    /// found under more than one root fails acquisition with
    /// [`StubFailure::DuplicateModule`], even in
    /// partial mode, so root order never selects which stub is used.
    #[must_use]
    pub fn with_source_root(mut self, root: impl Into<PathBuf>) -> Self {
        self.source_roots.push(root.into());
        self
    }

    /// Add one requested dotted module name.
    #[must_use]
    pub fn with_module_name(mut self, name: impl Into<String>) -> Self {
        self.module_names.push(name.into());
        self
    }

    /// Allow a representable subset when diagnostics report unsupported declarations.
    #[must_use]
    pub fn allow_partial(mut self, allow: bool) -> Self {
        self.allow_partial = allow;
        self
    }

    /// Replace the acquisition limits.
    #[must_use]
    pub fn with_limits(mut self, limits: StubLimits) -> Self {
        self.limits = limits;
        self
    }
}
