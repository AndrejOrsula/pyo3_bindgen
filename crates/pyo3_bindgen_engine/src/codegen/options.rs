use std::collections::BTreeMap;

use super::{GenerationIdentity, GenerationOptions};

impl GenerationOptions {
    /// Preserve ordinary generation without additional call builders.
    pub const fn new() -> Self {
        Self {
            call_builders: false,
            explicit_none: false,
            typed_numpy: false,
            literal_unions: false,
            overloads: false,
            async_adapters: false,
            flag_enum_values: false,
            open_enum_values: false,
            enum_alias_identity: false,
            nested_classes: false,
        }
    }

    /// Enable attachment-bound call builders which can omit Python defaults.
    ///
    /// Ordinary callable signatures remain available. Builder entries take required
    /// arguments; consuming setters supply optional/variadic arguments; `call` invokes
    /// the current Python callable. Unused setters omit arguments, while a supplied
    /// Optional `None` becomes Python `None`. Entry/setter conversions may execute
    /// Python and fail before dispatch. Builders retain owned Python handles and stay
    /// within the current attachment; they cannot move between threads.
    ///
    /// Positional-only values must form a contiguous supplied prefix. Nonempty `*args`
    /// require all preceding positional slots; ambiguous typed/raw keywords are rejected.
    /// Helper names gain deterministic numeric suffixes when ordinary names conflict.
    pub const fn with_call_builders(mut self, enabled: bool) -> Self {
        self.call_builders = enabled;
        self
    }

    /// Whether generation adds the optional call-builder surface.
    #[must_use]
    pub const fn call_builders(&self) -> bool {
        self.call_builders
    }

    /// Enable typed lowering for explicitly declared Python `None` annotations.
    ///
    /// Select this before live source registration so the operation retains the
    /// annotation observations needed to distinguish a declaration from absence.
    /// External IR already carries annotation text and can select this at generation.
    pub const fn with_explicit_none(mut self, enabled: bool) -> Self {
        self.explicit_none = enabled;
        self
    }

    /// Whether explicit Python `None` annotations lower to Rust unit.
    #[must_use]
    pub const fn explicit_none(&self) -> bool {
        self.explicit_none
    }

    /// Enable static dtype/rank lowering for supported `NumPy` array annotations.
    ///
    /// This option uses the generator's existing `numpy` feature. With that feature
    /// disabled, generation retains the ordinary untyped fallback.
    pub const fn with_typed_numpy(mut self, enabled: bool) -> Self {
        self.typed_numpy = enabled;
        self
    }

    /// Whether supported, statically annotated `NumPy` arrays use typed handles.
    #[must_use]
    pub const fn typed_numpy(&self) -> bool {
        self.typed_numpy
    }

    /// Enable bounded literal and scalar-union helper mappings.
    pub const fn with_literal_unions(mut self, enabled: bool) -> Self {
        self.literal_unions = enabled;
        self
    }

    /// Whether bounded literal and scalar-union helpers are enabled.
    #[must_use]
    pub const fn literal_unions(&self) -> bool {
        self.literal_unions
    }

    /// Emit one explicitly named function for each retained overload signature.
    pub const fn with_overloads(mut self, enabled: bool) -> Self {
        self.overloads = enabled;
        self
    }

    /// Whether retained overload signatures are emitted.
    #[must_use]
    pub const fn overloads(&self) -> bool {
        self.overloads
    }

    /// Emit explicit-loop task adapters for recognized coroutine callables and getters.
    pub const fn with_async_adapters(mut self, enabled: bool) -> Self {
        self.async_adapters = enabled;
        self
    }

    /// Whether coroutine task adapters are enabled.
    #[must_use]
    pub const fn async_adapters(&self) -> bool {
        self.async_adapters
    }

    /// Enable checked value wrappers for flag enums with retained primitive members.
    pub const fn with_flag_enum_values(mut self, enabled: bool) -> Self {
        self.flag_enum_values = enabled;
        self
    }

    /// Whether flag enums use checked bit-value wrappers when their metadata is supported.
    #[must_use]
    pub const fn flag_enum_values(&self) -> bool {
        self.flag_enum_values
    }

    /// Enable checked wrappers for open integer and external-IR string enum values.
    ///
    /// Live `StrEnum` declarations retain class identity and use the ordinary fallback.
    pub const fn with_open_enum_values(mut self, enabled: bool) -> Self {
        self.open_enum_values = enabled;
        self
    }

    /// Whether supported open integer and external-IR string enum values use checked wrappers.
    ///
    /// Live `StrEnum` declarations retain class identity and use the ordinary fallback.
    #[must_use]
    pub const fn open_enum_values(&self) -> bool {
        self.open_enum_values
    }

    /// Resolve imported enum aliases to their canonical owner before typed-container lowering.
    pub const fn with_enum_alias_identity(mut self, enabled: bool) -> Self {
        self.enum_alias_identity = enabled;
        self
    }

    /// Whether imported enum aliases retain their canonical enum definition identity.
    #[must_use]
    pub const fn enum_alias_identity(&self) -> bool {
        self.enum_alias_identity
    }

    /// Preserve nested Python class owner paths and emit their companion namespace.
    ///
    /// Select this before live source registration so acquisition can retain nested
    /// class declarations and capture their real owner paths.
    pub const fn with_nested_classes(mut self, enabled: bool) -> Self {
        self.nested_classes = enabled;
        self
    }

    /// Whether nested Python classes use the companion Rust namespace.
    #[must_use]
    pub const fn nested_classes(&self) -> bool {
        self.nested_classes
    }

    pub(crate) fn identity(&self) -> Option<GenerationIdentity> {
        let type_families = self.type_families();
        (self.call_builders || !type_families.is_empty()).then_some(GenerationIdentity {
            call_builders: self.call_builders,
            type_families,
        })
    }

    pub(crate) fn type_families(&self) -> BTreeMap<&'static str, u32> {
        let mut families = BTreeMap::new();
        if self.explicit_none {
            families.insert("explicit_none", 1);
        }
        #[cfg(feature = "numpy")]
        if self.typed_numpy {
            families.insert("numpy_dtype_rank", 1);
        }
        if self.literal_unions {
            families.insert("literal_unions", 1);
        }
        if self.overloads {
            families.insert("overloads", 1);
        }
        if self.async_adapters {
            families.insert("async_tasks", 1);
        }

        if self.flag_enum_values {
            families.insert("flag_enum_values", 1);
        }
        if self.open_enum_values {
            families.insert("open_enum_values", 1);
        }
        if self.enum_alias_identity {
            families.insert("enum_alias_identity", 1);
        }
        if self.nested_classes {
            families.insert("nested_classes", 1);
        }
        families
    }
}
