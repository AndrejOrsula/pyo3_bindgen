use crate::report::{DomainDiagnostic, GenerationReport};
use crate::syntax::Module;
use crate::{Config, GenerationBudget, PyBindgenError};
use rustc_hash::FxHashMap as HashMap;

pub use crate::generated_bindings::GeneratedBindings;

use crate::annotation::AnnotationFacts;
use crate::capture::CaptureOptions;
#[cfg(test)]
use crate::emission::{EmissionPolicy, TokenStreamMetadata};
use crate::enum_metadata::EnumValueEntry;
use crate::external_ir::ExternalIrState;
use crate::live_enum_values::LiveEnumValuesResult;
use crate::nested_metadata::NestedOwners;
#[cfg(test)]
use crate::normalized::{AcquisitionFacts, NormalizationInput};
#[cfg(test)]
use crate::resource::BudgetTracker;
#[cfg(test)]
use crate::schema::SchemaIr;
use crate::selection::Request;
use crate::source::ExternalIrSourceContext;
#[cfg(feature = "stubs")]
use crate::stub::StubOverload;
#[cfg(test)]
use crate::syntax::Path;
#[cfg(test)]
use pyo3::prelude::*;
#[cfg(test)]
use std::cell::Cell;
use std::collections::BTreeMap;
use std::fmt::{Display, Formatter};
#[cfg(test)]
use std::io::{self, Write as _};
use std::sync::Arc;
use std::{error, fmt};

mod capture;
mod generation;
mod options;
mod output;
mod registration;

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
enum SourceMode {
    #[default]
    Unset,
    Live,
    ExternalIr,
}

impl SourceMode {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Unset => "unset",
            Self::Live => "live",
            Self::ExternalIr => "external_ir",
        }
    }
}

/// Additive emission options, independent of the legacy [`Config`] struct.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
#[must_use]
pub struct GenerationOptions {
    call_builders: bool,
    explicit_none: bool,
    typed_numpy: bool,
    literal_unions: bool,
    overloads: bool,
    async_adapters: bool,
    flag_enum_values: bool,
    open_enum_values: bool,
    enum_alias_identity: bool,
    nested_classes: bool,
}

#[derive(serde::Serialize)]
pub(crate) struct GenerationIdentity {
    call_builders: bool,
    #[serde(skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    type_families: BTreeMap<&'static str, u32>,
}

/// Engine for automatic generation of Rust FFI bindings to Python modules.
///
/// # Examples
///
/// Here is a simple example of how to use the `Codegen` engine to generate
/// Rust FFI bindings for the full `os` and `sys` Python modules. With the
/// default configuration, all submodules, classes, functions, and parameters
/// will be recursively parsed and included in the generated bindings.
///
/// ```
/// # use pyo3_bindgen_engine::{Codegen, Config};
/// fn main() -> Result<(), Box<dyn std::error::Error>> {
///     Codegen::new(Config::default())
///         .module_name("os")?
///         .module_name("sys")?
///         .generate()?;
///     Ok(())
/// }
/// ```
///
/// For more focused generation, paths to specific submodules can be provided.
/// In the following example, only the `entities` and `parser` submodules of the
/// `html` module will be included in the generated bindings alongside their
/// respective submodules, classes, functions, and parameters. No direct attributes
/// or submodules of the `html` top-level module will be included.
///
/// ```
/// # use pyo3_bindgen_engine::Codegen;
/// fn main() -> Result<(), Box<dyn std::error::Error>> {
///     Codegen::default()
///         .module_names(["html.entities", "html.parser"])?
///         .generate()?;
///     Ok(())
/// }
/// ```
#[derive(Debug, Default, Clone)]
pub struct Codegen {
    cfg: Config,
    generation_options: GenerationOptions,
    selection_request: Option<Arc<Request>>,
    capture_options: Option<CaptureOptions>,
    budget: GenerationBudget,
    modules: Vec<Module>,
    /// Source observations remain separate from the serialized/equality/hash model.
    annotation_facts: AnnotationFacts,
    /// Python source code included by [`Self::module_from_str()`] in the generated Rust bindings.
    embedded_source_code: HashMap<String, String>,
    /// A generation run has exactly one source adapter. Mixing live Python objects
    /// with external IR would apply one global import strategy to incompatible modules.
    source_mode: SourceMode,
    /// Effective options when the first live source registration began.
    live_registration_options: Option<GenerationOptions>,
    late_explicit_none: bool,
    late_typed_numpy: bool,
    late_literal_unions: bool,
    late_overloads: bool,
    late_async_adapters: bool,
    late_enum_alias_identity: bool,
    late_flag_enum_values: bool,
    late_open_enum_values: bool,
    late_nested_classes: bool,
    /// Validated canonical nested class owner paths for the current source graph.
    nested_owners: NestedOwners,
    /// Raw external-IR state retained until terminal generation.
    external_ir_state: Option<ExternalIrState>,
    /// Validated extension facts attached before external source registration.
    external_ir_metadata: Option<crate::ExternalIrMetadata>,
    /// Opted-in live enum value facts, kept outside the legacy model/hash graph.
    enum_value_entries: BTreeMap<String, EnumValueEntry>,
    enum_value_observations: BTreeMap<String, LiveEnumValuesResult>,
    /// Requested live enum members examined across all source modules, including unsupported
    /// groups, so a later group can be rejected before its member values are read.
    enum_value_members_acquired: usize,
    /// Correlated signatures retained by the static stub producer, outside legacy `SchemaIr`.
    #[cfg(feature = "stubs")]
    stub_overloads: Option<Vec<StubOverload>>,
    /// Exact bounded transport facts when an adapter can prove them.
    external_ir_source_context: Option<ExternalIrSourceContext>,
    /// Discovery diagnostics are collected outside the parsed module tree so speculative
    /// live candidates can carry the same per-origin facts into their selected report.
    dependency_diagnostics: Vec<DomainDiagnostic>,
    /// Ordered, deduplicated acquisition chain retained by the private normalized source context.
    source_provenance: Vec<String>,
}

/// Canonically formatted bindings and their structured generation report.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct GeneratedArtifact {
    /// Contains the canonically formatted Rust bindings produced by generation.
    pub artifact: crate::RustArtifact,
    /// Contains the structured generation report for the produced bindings.
    pub report: GenerationReport,
    /// Deterministic whole-operation work accounting for scale evidence.
    pub work: GenerationWork,
}

/// Successful file delivery with its generation report and filesystem update kind.
#[derive(Debug, Clone)]
pub struct BuildUpdate {
    report: GenerationReport,
    update: crate::ArtifactUpdate,
}

impl BuildUpdate {
    /// Whether this build replaced the destination or retained equal bytes.
    #[must_use]
    pub const fn update(&self) -> crate::ArtifactUpdate {
        self.update
    }

    /// The ordinary version-1 generation report for the delivered bytes.
    #[must_use]
    pub const fn report(&self) -> &GenerationReport {
        &self.report
    }

    /// Take ownership of the ordinary generation report.
    #[must_use]
    pub fn into_report(self) -> GenerationReport {
        self.report
    }
}

/// A generation error together with the report context available at the failure boundary.
#[derive(Debug)]
pub struct GeneratedArtifactFailure {
    error: PyBindgenError,
    report: Box<GenerationReport>,
}

impl GeneratedArtifactFailure {
    fn new(error: PyBindgenError, operation_id: Option<String>) -> Self {
        let mut report = GenerationReport::empty();
        if let Some(operation_id) = operation_id {
            report.operation_id = Some(operation_id);
        }
        Self {
            error,
            report: Box::new(report),
        }
    }

    /// Return the underlying typed generation error.
    #[must_use = "Inspect the underlying generation error."]
    pub const fn error(&self) -> &PyBindgenError {
        &self.error
    }

    /// Return the failure report carrying any established operation identity.
    #[must_use]
    pub fn report(&self) -> &GenerationReport {
        self.report.as_ref()
    }

    /// Split the failure into its typed error and report context.
    pub fn into_parts(self) -> (PyBindgenError, GenerationReport) {
        (self.error, *self.report)
    }
}

impl Display for GeneratedArtifactFailure {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        self.error.fmt(formatter)
    }
}

impl error::Error for GeneratedArtifactFailure {
    fn source(&self) -> Option<&(dyn error::Error + 'static)> {
        Some(&self.error)
    }
}

/// Deterministic terminal work performed by one generation operation.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub struct GenerationWork {
    /// Complete external graphs validated and lowered. Live generation records zero.
    pub validation_lowering_passes: usize,
    /// Complete candidate sets normalized.
    pub normalization_passes: usize,
    /// Full module-tree clones used to compare emission models. Current generation uses one model.
    pub module_tree_clones: usize,
    /// Canonical Rust artifacts rendered by the generation operation.
    pub canonical_renders: usize,
}

#[cfg(test)]
#[path = "codegen/decision_tests.rs"]
mod decision_tests;

#[cfg(test)]
#[path = "codegen/inventory_tests.rs"]
mod inventory_tests;

#[cfg(test)]
#[path = "codegen/live_baseline_tests.rs"]
mod live_baseline_tests;

#[cfg(test)]
/// Guard that calls `__exit__` on a Python context manager when dropped or exited explicitly.
struct ContextExitGuard<'py> {
    py: Python<'py>,
    context: Option<Bound<'py, PyAny>>,
}

#[cfg(test)]
impl<'py> ContextExitGuard<'py> {
    fn enter(py: Python<'py>, context: Bound<'py, PyAny>) -> PyResult<(Self, Bound<'py, PyAny>)> {
        let entered = context.call_method0("__enter__")?;
        Ok((
            Self {
                py,
                context: Some(context),
            },
            entered,
        ))
    }

    fn exit(mut self) -> PyResult<()> {
        if let Some(context) = self.context.take() {
            context.call_method1("__exit__", (self.py.None(), self.py.None(), self.py.None()))?;
        }
        Ok(())
    }
}

#[cfg(test)]
impl Drop for ContextExitGuard<'_> {
    fn drop(&mut self) {
        let Some(context) = self.context.take() else {
            return;
        };
        let none = || self.py.None();
        if let Err(error) = context.call_method1("__exit__", (none(), none(), none())) {
            // Reached only on unwind, when the explicit `exit` did not run: report the
            // cleanup failure beside the panic without panicking again.
            let _ = writeln!(
                io::stderr(),
                "fixture context cleanup failed during unwind: {error}"
            );
        }
    }
}

#[cfg(test)]
#[path = "codegen/capture_tests.rs"]
mod capture_tests;

#[cfg(test)]
thread_local! {
    /// Semantic manifests built on this thread; proves which terminals build one.
    static SEMANTIC_MANIFEST_BUILDS: Cell<usize> = const { Cell::new(0) };
}

#[cfg(test)]
#[path = "codegen/semantic_terminal_tests.rs"]
mod semantic_terminal_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::analysis::{PositionKind, Reason};
    use crate::annotation::{
        AnnotationFacts, AnnotationForm, AnnotationObservation, AnnotationOutcome, CallableKind,
        ClassAnnotationIssue, ParseCause, ParseFacts, PropertyTypeOrigin, UninspectedReason,
    };
    use crate::live_operation::LivePolicy;
    use crate::syntax::Import;
    use crate::syntax::function::ParameterKind;
    use crate::{live_operation, normalized};
    use std::ffi::CString;
    use std::fmt::Write as _;
    use std::process::Command;
    use std::{env, io};
    use tracing::subscriber;

    fn annotation_fixture_config() -> Config {
        Config {
            generate_dependencies: false,
            traverse_submodules: false,
            ..Config::default()
        }
    }

    fn text_annotation(spelling: &str) -> AnnotationObservation {
        AnnotationObservation::Declared {
            form: AnnotationForm::Text,
            spelling: Some(spelling.to_owned()),
            typed_numpy_spelling: None,
            literal_union_spelling: None,
            literal_union_fallback: None,
            outcome: AnnotationOutcome::Parsed,
            parse_facts: ParseFacts::default(),
        }
    }

    #[test]
    fn annotation_origins_do_not_change_required_inheritance_models_or_hashes() {
        let mut methods = String::new();
        for index in 0..40 {
            write!(
                methods,
                "    def method_{index}(self, value: int, text: str) -> int:\n\
                 \x20       \"\"\"A substantial inherited method used to exercise adaptive normalization.\"\"\"\n\
                 \x20       return value\n"
            )
            .unwrap();
        }
        let source = format!("class Base:\n{methods}\nclass Child(Base):\n    pass\n");
        let codegen = Codegen::new(annotation_fixture_config())
            .module_from_str(&source, "annotation_candidates")
            .unwrap();
        let normalize = |annotations| {
            normalized::normalize(
                NormalizationInput {
                    acquisition: AcquisitionFacts::live(vec!["test".to_owned()])
                        .with_annotations(annotations),
                    config: codegen.cfg.clone(),
                    modules: codegen.modules.clone(),
                    dependency_diagnostics: Vec::new(),
                    live_parents: Vec::new(),
                },
                &BudgetTracker::new(GenerationBudget::default()),
            )
            .unwrap()
        };
        let baseline = normalize(AnnotationFacts::default());
        let observed = normalize(codegen.annotation_facts.clone());
        let primary = observed.graph();
        assert_eq!(observed.model(), "deduplicated");
        assert_eq!(primary.annotations(), &codegen.annotation_facts);
        assert_eq!(
            primary.modules(),
            baseline.graph().modules(),
            "annotation observations must not change the required inheritance model"
        );
        assert_eq!(primary.input_hashes(), baseline.graph().input_hashes());
    }

    #[test]
    fn annotation_origins_keep_recovered_members_separate_and_rollback_failed_children() {
        let config = Config {
            traverse_submodules: true,
            ..annotation_fixture_config()
        };
        live_operation::with_session(LivePolicy::from_config(&config), |_| {
            Python::attach(|py| {
                let fixture = PyModule::from_code(
                    py,
                    &CString::new(indoc::indoc! {r#"
                        import contextlib
                        import pathlib
                        import sys
                        import tempfile

                        def replace_definition():
                            # Replace the definition itself: deferred STRING inspection may
                            # still use __annotate__ after an in-place __annotations__ edit.
                            exec("from __future__ import annotations\nclass Widget:\n    value: str\n    def method(self, value: str) -> str: return value\n", sys.modules["annotation_recovery.shadowed"].__dict__)

                        def replace_unrecovered_definition():
                            exec("from __future__ import annotations\nclass Other:\n    field: str\n", sys.modules["annotation_recovery.shadowed"].__dict__)

                        @contextlib.contextmanager
                        def package():
                            with tempfile.TemporaryDirectory(prefix="pyo3_bindgen_annotation_") as root:
                                path = pathlib.Path(root, "annotation_recovery")
                                path.mkdir()
                                (path / "__init__.py").write_text("from .shadowed import Widget as shadowed\nfrom .func import original as func\nfrom .protocol import Protocol as protocol\nfrom .enumeration import Mode as enumeration\n", encoding="utf-8")
                                (path / "shadowed.py").write_text("from __future__ import annotations\nclass Widget:\n    value: int\n    def method(self, value: int) -> int: return value\nclass Other:\n    field: int\n", encoding="utf-8")
                                (path / "func.py").write_text("from __future__ import annotations\ndef original(value: int) -> int: return value\n", encoding="utf-8")
                                (path / "protocol.py").write_text("from typing import Protocol as _Protocol\nclass Protocol(_Protocol):\n    def member(self) -> int: ...\n", encoding="utf-8")
                                (path / "enumeration.py").write_text("from enum import Enum as _Enum\nclass Mode(_Enum):\n    VALUE = 1\n", encoding="utf-8")
                                (path / "broken.py").write_text("import sys as _sys\nimport types as _types\nclass _Broken(_types.ModuleType):\n    def __getattribute__(self, name):\n        if name == '__doc__': raise RuntimeError('child documentation unavailable')\n        return super().__getattribute__(name)\n_sys.modules[__name__].__class__ = _Broken\ndef observed(value: int) -> int: return value\n", encoding="utf-8")
                                sys.path.insert(0, root)
                                try:
                                    import annotation_recovery
                                    yield annotation_recovery
                                finally:
                                    sys.path.remove(root)
                                    for name in tuple(sys.modules):
                                        if name == "annotation_recovery" or name.startswith("annotation_recovery."):
                                            del sys.modules[name]
                    "#}).unwrap(),
                    pyo3::ffi::c_str!("annotation_recovery_setup.py"),
                    pyo3::ffi::c_str!("annotation_recovery_setup"),
                )?;
                let context = fixture.getattr("package")?.call0()?;
                let (guard, entered) = ContextExitGuard::enter(py, context)?;
                let package = entered.cast_into::<PyModule>().map_err(PyErr::from)?;
                let earlier = Codegen::new(config.clone()).module_name("annotation_recovery.shadowed").unwrap();
                fixture.getattr("replace_unrecovered_definition").unwrap().call0().unwrap();
                let earlier = earlier.module(&package).unwrap();
                assert_eq!(earlier.annotation_facts.class_field("annotation_recovery.shadowed.Other.field").annotation, text_annotation("int"), "an unrecovered member must not overwrite an earlier registered module's observations");
                let codegen = Codegen::new(config).module(&package).unwrap();
                let recovered = codegen.annotation_facts.callable("annotation_recovery.shadowed.method", CallableKind::Method);
                assert_eq!(recovered.source_member, "annotation_recovery.shadowed.Widget.method");
                assert_eq!(recovered.parameters[1].annotation, text_annotation("int"));
                let recovered_field = codegen.annotation_facts.class_field("annotation_recovery.shadowed.value");
                assert_eq!(recovered_field.source_member, "annotation_recovery.shadowed.Widget.value");
                assert_eq!(recovered_field.annotation, text_annotation("int"));
                assert_eq!(codegen.annotation_facts.type_declaration("annotation_recovery.shadowed").source_member, "annotation_recovery.shadowed.Widget");
                let recovered_function = codegen.annotation_facts.callable("annotation_recovery.func", CallableKind::Function);
                assert_eq!(recovered_function.source_member, "annotation_recovery.func.original");
                for (target, original) in [("protocol", "Protocol"), ("enumeration", "Mode")] {
                    let declaration = codegen.annotation_facts.get_type_declaration(&format!("annotation_recovery.{target}")).expect("recovered type declaration must follow its bound name");
                    assert_eq!(declaration.source_member, format!("annotation_recovery.{target}.{original}"));
                }
                assert!(!format!("{:?}", codegen.annotation_facts).contains("annotation_recovery.broken.observed"));
                let emitted = codegen.clone().generate_with_report_unemitted(EmissionPolicy::new(TokenStreamMetadata::Omitted), None).unwrap();
                decision_tests::assert_emitted_positions(&emitted);
                let analyzed = codegen.clone().generate_artifact_with_analysis().unwrap();
                let protocol = analyzed.analysis().positions().iter().find(|position| position.identity().symbol() == "annotation_recovery.protocol.Protocol" && position.identity().kind() == &PositionKind::TypeAlias).expect("recovered protocol must retain its canonical source identity");
                assert_eq!(protocol.mappings()[0].bound_symbol(), "annotation_recovery.protocol");
                assert_eq!(protocol.mappings()[0].components()[0].owned_reasons(), &[Reason::NonRuntimeProtocol]);

                fixture.getattr("replace_definition").unwrap().call0().unwrap();
                let codegen = codegen.module_name("annotation_recovery.shadowed").unwrap();
                assert_eq!(codegen.annotation_facts.class_field("annotation_recovery.shadowed.value").annotation, text_annotation("int"));
                assert_eq!(codegen.annotation_facts.class_field("annotation_recovery.shadowed.Widget.value").annotation, text_annotation("str"));
                assert_eq!(codegen.annotation_facts.callable("annotation_recovery.shadowed.method", CallableKind::Method).parameters[1].annotation, text_annotation("int"));
                assert_eq!(codegen.annotation_facts.callable("annotation_recovery.shadowed.Widget.method", CallableKind::Method).parameters[1].annotation, text_annotation("str"));
                guard.exit()?;
                Ok(())
            })
        }).unwrap();
    }

    #[test]
    fn property_annotation_origins_separate_accessors_fields_and_inferred_values() {
        let codegen = Codegen::new(annotation_fixture_config())
            .module_from_str(
                include_str!("../tests/fixtures/compatibility/module.py"),
                "property_origins",
            )
            .unwrap();
        let facts = &codegen.annotation_facts;
        let text = facts.property("property_origins.Base.text");
        assert_eq!(text.getter, text_annotation("str"));
        assert_eq!(text.setter, text_annotation("int"));
        assert_eq!(text.getter_origin, PropertyTypeOrigin::Annotation);
        assert_eq!(text.setter_origin, PropertyTypeOrigin::Annotation);
        assert!(text.has_getter && text.has_setter);
        let readonly = facts.property("property_origins.Base.double");
        assert!(readonly.has_getter && !readonly.has_setter);
        assert_eq!(
            readonly.setter,
            AnnotationObservation::Uninspected(UninspectedReason::NoAccessor)
        );
        let field = facts.property("property_origins.Child.value");
        assert_eq!(field.getter_origin, PropertyTypeOrigin::ClassDeclaration);
        assert_eq!(field.setter_origin, PropertyTypeOrigin::ClassDeclaration);
        assert!(field.has_getter && field.has_setter);
        let declaration = facts.class_field("property_origins.Child.value");
        assert_eq!(declaration.source_member, "property_origins.Base.value");
        assert_eq!(declaration.annotation, text_annotation("int"));
        assert!(declaration.is_instance_field);
        let value = facts.property("property_origins.count");
        assert_eq!(value.getter, AnnotationObservation::Inferred);
        assert_eq!(value.getter_origin, PropertyTypeOrigin::RuntimeValue);
        assert_eq!(value.setter_origin, PropertyTypeOrigin::Getter);
    }

    #[test]
    fn property_annotation_origins_keep_fallback_causes_and_uninspected_async_slots() {
        let codegen = Codegen::new(annotation_fixture_config())
            .module_from_str(
                indoc::indoc! {r#"
                    from __future__ import annotations
                    import typing as _typing

                    class _Unreadable(dict):
                        def items(self):
                            raise RuntimeError("annotation mapping unreadable")

                    class Broken:
                        pass
                    Broken.__annotations__ = _Unreadable()

                    class Owner:
                        plain: str = "value"
                        value: int
                        absent: int
                        class_only: _typing.ClassVar[int]
                        @property
                        def value(self):
                            return 1
                        @value.setter
                        def value(self, new):
                            pass
                        value.fget.__signature__ = "broken"
                        value.fset.__signature__ = "broken"
                        @property
                        def absent(self):
                            return 1
                        @absent.setter
                        def absent(self, new):
                            pass
                        @property
                        async def asynchronous(self) -> int:
                            return 1
                        @asynchronous.setter
                        async def asynchronous(self, new: int):
                            pass
                "#},
                "property_fallbacks",
            )
            .unwrap();
        let facts = &codegen.annotation_facts;
        for name in ["value", "absent"] {
            let field = facts.property(&format!("property_fallbacks.Owner.{name}"));
            let input = if name == "value" {
                AnnotationObservation::Unreadable
            } else {
                AnnotationObservation::Absent
            };
            assert_eq!(field.getter, input);
            assert_eq!(field.setter, input);
            assert_eq!(field.getter_origin, PropertyTypeOrigin::ClassDeclaration);
            assert_eq!(field.setter_origin, PropertyTypeOrigin::ClassDeclaration);
        }
        let plain = facts.property("property_fallbacks.Owner.plain");
        assert_eq!(plain.getter_origin, PropertyTypeOrigin::ClassDeclaration);
        assert_eq!(plain.setter_origin, PropertyTypeOrigin::ClassDeclaration);
        assert!(plain.has_setter);
        let class_only = facts.class_field("property_fallbacks.Owner.class_only");
        assert!(!class_only.is_instance_field);
        assert!(matches!(
            class_only.annotation,
            AnnotationObservation::Declared {
                outcome: AnnotationOutcome::NotLowered,
                ..
            }
        ));
        let asynchronous = facts.property("property_fallbacks.Owner.asynchronous");
        assert_eq!(
            asynchronous.getter,
            AnnotationObservation::Uninspected(UninspectedReason::AsyncResult)
        );
        assert_eq!(
            asynchronous.setter,
            AnnotationObservation::Uninspected(UninspectedReason::AsyncSetter)
        );
        assert!(asynchronous.has_getter && !asynchronous.has_setter);
        assert!(
            facts
                .class_failures("property_fallbacks.Broken")
                .iter()
                .any(|failure| matches!(
                    failure.issue,
                    ClassAnnotationIssue::MappingUnreadable
                        | ClassAnnotationIssue::DeferredAnnotationsUnreadable
                ))
        );
    }

    #[test]
    fn property_annotation_origins_preserve_ir_direction_and_shared_type_fallback() {
        let mut codegen = Codegen::new(annotation_fixture_config())
            .modules_from_ir(
                serde_json::from_str(include_str!("../tests/fixtures/compatibility/schema.json"))
                    .unwrap(),
            )
            .unwrap();
        let finished = codegen
            .external_ir_state
            .take()
            .unwrap()
            .finish(&codegen.cfg)
            .unwrap();
        let text = finished.annotations.property("compatibility.Base.text");
        assert_eq!(text.getter, text_annotation("str"));
        assert_eq!(text.setter, text_annotation("int"));
        assert_eq!(text.setter_origin, PropertyTypeOrigin::Annotation);
        let value = finished.annotations.property("compatibility.Base.value");
        assert_eq!(value.getter, text_annotation("int"));
        assert_eq!(value.setter, AnnotationObservation::Absent);
        assert_eq!(value.setter_origin, PropertyTypeOrigin::Getter);
        assert!(value.has_setter);
        assert!(
            !finished
                .annotations
                .property("compatibility.Base.double")
                .has_setter
        );
    }

    #[test]
    fn annotation_origins_preserve_failed_parses_and_untrusted_sources() {
        let codegen = Codegen::new(annotation_fixture_config()).module_from_str(indoc::indoc! {r#"
            import inspect as _inspect

            def malformed(value: "list[int") -> "dict[str":
                pass

            def untrusted(value):
                return value
            untrusted.__signature__ = _inspect.Signature([
                _inspect.Parameter("value", _inspect.Parameter.POSITIONAL_OR_KEYWORD, annotation="int"),
            ], return_annotation="int")

            class Owner:
                field: "list[int"
                @property
                def value(self) -> "list[int":
                    return []
                @value.setter
                def value(self, next_value: "dict[str"):
                    pass
        "#}, "annotation_failures").unwrap();
        let facts = &codegen.annotation_facts;
        let malformed = facts.callable("annotation_failures.malformed", CallableKind::Function);
        for observation in [
            &malformed.parameters[0].annotation,
            &malformed.return_annotation,
            &facts.property("annotation_failures.Owner.value").getter,
            &facts.property("annotation_failures.Owner.value").setter,
            &facts
                .class_field("annotation_failures.Owner.field")
                .annotation,
        ] {
            assert!(
                matches!(
                    observation,
                    AnnotationObservation::Declared {
                        form: AnnotationForm::Text,
                        spelling: Some(_),
                        outcome: AnnotationOutcome::ParseFailed,
                        ..
                    }
                ),
                "{observation:?}"
            );
        }
        let untrusted = facts.callable("annotation_failures.untrusted", CallableKind::Function);
        for observation in [
            &untrusted.parameters[0].annotation,
            &untrusted.return_annotation,
        ] {
            assert!(
                matches!(
                    observation,
                    AnnotationObservation::Declared {
                        form: AnnotationForm::Text,
                        spelling: Some(_),
                        outcome: AnnotationOutcome::UntrustedSource,
                        ..
                    }
                ),
                "{observation:?}"
            );
        }
    }

    #[test]
    fn callable_annotation_origins_distinguish_absence_declarations_and_uninspected_slots() {
        let codegen = Codegen::new(annotation_fixture_config())
            .module_from_str(
                include_str!("../tests/fixtures/compatibility/module.py"),
                "annotation_origins",
            )
            .unwrap();
        let facts = &codegen.annotation_facts;
        let absent = facts.callable("annotation_origins.absent", CallableKind::Function);
        assert_eq!(
            absent.parameters[0].annotation,
            AnnotationObservation::Absent
        );
        assert_eq!(absent.return_annotation, AnnotationObservation::Absent);
        let intentional = facts.callable("annotation_origins.intentional", CallableKind::Function);
        assert_eq!(
            intentional.parameters[0].annotation,
            AnnotationObservation::Declared {
                form: AnnotationForm::Text,
                spelling: Some("typing.Any".to_owned()),
                typed_numpy_spelling: None,
                literal_union_spelling: None,
                literal_union_fallback: None,
                outcome: AnnotationOutcome::Parsed,
                parse_facts: {
                    let mut facts = ParseFacts::default();
                    facts.record(ParseCause::ExplicitAny);
                    facts
                },
            },
        );
        let kinds = facts.callable("annotation_origins.kinds", CallableKind::Function);
        for index in [3, 6] {
            assert_eq!(
                kinds.parameters[index].annotation,
                AnnotationObservation::Uninspected(UninspectedReason::Variadic),
            );
        }
        assert_eq!(kinds.parameters[3].python_name, "items");
        assert!(kinds.parameters[1].has_default);
        for name in ["fetch", "values"] {
            assert_eq!(
                facts
                    .callable(
                        &format!("annotation_origins.{name}"),
                        CallableKind::Function
                    )
                    .return_annotation,
                AnnotationObservation::Uninspected(UninspectedReason::AsyncResult),
            );
        }
        let imported = Codegen::new(annotation_fixture_config())
            .module_name("annotation_origins")
            .unwrap();
        assert_eq!(facts, &imported.annotation_facts);

        let eager = Codegen::new(annotation_fixture_config())
            .module_from_str(
                include_str!("../tests/fixtures/compatibility/eager.py"),
                "annotation_eager",
            )
            .unwrap();
        for name in [
            "intentional",
            "explicit_none",
            "explicit_none_type",
            "opaque",
        ] {
            let observed = eager
                .annotation_facts
                .callable(&format!("annotation_eager.{name}"), CallableKind::Function);
            assert!(matches!(
                observed.return_annotation,
                AnnotationObservation::Declared { .. }
            ));
        }
        let unavailable = eager
            .annotation_facts
            .callable("annotation_eager.signatureless", CallableKind::Function);
        assert!(!unavailable.signature_readable);
        assert_eq!((unavailable.parameters).len(), 0);
        assert_eq!(
            unavailable.return_annotation,
            AnnotationObservation::Unreadable
        );
        assert_eq!(unavailable.bindings.len(), 2);
        assert!(
            unavailable
                .bindings
                .iter()
                .all(|binding| binding.original.is_none())
        );
    }

    #[test]
    fn callable_annotation_origins_follow_receiver_removal_renames_and_replacements() {
        let codegen = Codegen::new(annotation_fixture_config())
            .module_from_str(
                indoc::indoc! {"
                    def renamed(self: int, _: str, __unknown_self__: int = 1):
                        pass

                    def wildcard(*self: int):
                        pass

                    class Owner:
                        def method(receiver, _: int, extra: str):
                            pass

                        def ambiguous(receiver, self: int):
                            pass

                        @staticmethod
                        def ordinary(self: int):
                            pass
                "},
                "annotation_bindings",
            )
            .unwrap();
        let renamed = codegen
            .annotation_facts
            .callable("annotation_bindings.renamed", CallableKind::Function);
        assert_eq!(renamed.parameters[0].python_name, "self");
        assert_eq!(renamed.parameters[1].python_name, "_");
        assert_eq!(renamed.bindings[0].original, Some(0));
        assert_eq!(renamed.bindings[0].rust_name, "__unknown_self___");
        assert_eq!(renamed.bindings[1].original, Some(1));
        assert_eq!(renamed.bindings[1].python_name, "_");
        assert_eq!(renamed.bindings[1].rust_name, "_arg1");
        let method = codegen
            .annotation_facts
            .callable("annotation_bindings.Owner.method", CallableKind::Method);
        assert_eq!(method.parameters.len(), 3);
        assert_eq!(method.bindings.len(), 2);
        assert_eq!(method.bindings[0].original, Some(1));
        assert_eq!(method.bindings[1].original, Some(2));
        let ordinary = codegen
            .annotation_facts
            .callable("annotation_bindings.Owner.ordinary", CallableKind::Method);
        assert_eq!(ordinary.bindings[0].original, Some(0));
        assert_eq!(ordinary.bindings[0].python_name, "self");
        let wildcard = codegen
            .annotation_facts
            .callable("annotation_bindings.wildcard", CallableKind::Function);
        assert_eq!(wildcard.parameters.len(), 1);
        assert_eq!(wildcard.parameters[0].python_name, "self");
        assert_eq!(wildcard.parameters[0].kind, ParameterKind::VarPositional);
        assert_eq!(
            wildcard.parameters[0].annotation,
            AnnotationObservation::Uninspected(UninspectedReason::Variadic)
        );
        assert_eq!(wildcard.bindings.len(), 1);
        assert_eq!(wildcard.bindings[0].original, Some(0));
        assert_eq!(wildcard.bindings[0].python_name, "self");

        let ambiguous = codegen
            .annotation_facts
            .callable("annotation_bindings.Owner.ambiguous", CallableKind::Method);
        assert_ne!(ambiguous.parameters.len(), 0);
        assert_eq!(ambiguous.bindings.len(), 2);
        assert!(
            ambiguous
                .bindings
                .iter()
                .all(|binding| binding.original.is_none())
        );
    }

    #[test]
    fn callable_annotation_origins_preserve_ir_spelling_before_lowering() {
        fn pure_owned<T: Send + Sync + 'static>() {}

        let mut codegen = Codegen::new(annotation_fixture_config())
            .modules_from_ir(
                serde_json::from_str(include_str!("../tests/fixtures/compatibility/schema.json"))
                    .unwrap(),
            )
            .unwrap();
        assert_eq!(codegen.annotation_facts.callable_count(), 0);
        let finished = codegen
            .external_ir_state
            .take()
            .unwrap()
            .finish(&codegen.cfg)
            .unwrap();
        let kinds = finished
            .annotations
            .callable("compatibility.kinds", CallableKind::Function);
        assert_eq!(
            kinds.parameters[3].annotation,
            AnnotationObservation::Declared {
                form: AnnotationForm::Text,
                spelling: Some("int".to_owned()),
                typed_numpy_spelling: None,
                literal_union_spelling: None,
                literal_union_fallback: None,
                outcome: AnnotationOutcome::NotLowered,
                parse_facts: ParseFacts::default(),
            },
        );
        let alias = finished
            .annotations
            .callable("compatibility_alias.roundtrip", CallableKind::Function);
        assert_eq!(
            alias.return_annotation,
            AnnotationObservation::Declared {
                form: AnnotationForm::Text,
                spelling: Some("compatibility_alias.Renamed".to_owned()),
                typed_numpy_spelling: None,
                literal_union_spelling: None,
                literal_union_fallback: None,
                outcome: AnnotationOutcome::Parsed,
                parse_facts: ParseFacts::default(),
            },
        );
        let constructor = finished
            .annotations
            .callable("compatibility.Base.__init__", CallableKind::Method);
        assert_eq!(constructor.parameters[0].python_name, "self");
        assert_eq!(constructor.bindings[0].original, Some(1));
        pure_owned::<AnnotationFacts>();
    }

    #[test]
    fn callable_annotation_origins_do_not_probe_variadics_async_results_or_repr() {
        let config = annotation_fixture_config();
        live_operation::with_session(
            LivePolicy::from_config(&config),
            |_| {
                let codegen = Codegen::new(config).module_from_str(
                    indoc::indoc! {r#"
                        import inspect as _inspect
                        _events = []

                        class _Parameter(_inspect.Parameter):
                            @property
                            def annotation(self):
                                _events.append(self.name)
                                if self.kind in (self.VAR_POSITIONAL, self.VAR_KEYWORD):
                                    raise AssertionError("variadic annotation was inspected")
                                return super().annotation

                        class _Signature(_inspect.Signature):
                            @property
                            def return_annotation(self):
                                _events.append("return")
                                return super().return_annotation

                        async def handle(handle_value):
                            pass
                        handle.__signature__ = _Signature([
                            _Parameter("handle_value", _Parameter.POSITIONAL_OR_KEYWORD, annotation=int),
                        ], return_annotation=str)

                        def inspected(value, *items, **extras):
                            pass
                        inspected.__signature__ = _Signature([
                            _Parameter("value", _Parameter.POSITIONAL_OR_KEYWORD, annotation=int),
                            _Parameter("items", _Parameter.VAR_POSITIONAL, annotation=int),
                            _Parameter("extras", _Parameter.VAR_KEYWORD, annotation=int),
                        ], return_annotation=int)

                        class Owner:
                            def _get(self):
                                return 1
                            def _set(self, property_value):
                                pass
                            _get.__signature__ = _Signature([
                                _Parameter("self", _Parameter.POSITIONAL_OR_KEYWORD),
                            ], return_annotation=int)
                            _set.__signature__ = _Signature([
                                _Parameter("self", _Parameter.POSITIONAL_OR_KEYWORD),
                                _Parameter("property_value", _Parameter.POSITIONAL_OR_KEYWORD, annotation=int),
                            ])
                            value = property(_get, _set)

                        class _Opaque:
                            def __str__(self):
                                raise AssertionError("opaque str was called")
                            def __repr__(self):
                                raise AssertionError("opaque repr was called")
                        _opaque = _Opaque()
                        def opaque(value: _opaque) -> _opaque:
                            return value
                    "#},
                    "annotation_effects",
                )?;
                let observed = codegen.annotation_facts.callable("annotation_effects.inspected", CallableKind::Function);
                assert_eq!(observed.parameters[1].annotation, AnnotationObservation::Uninspected(UninspectedReason::Variadic));
                Python::attach(|py| {
                    let mut events = py.import("annotation_effects")?.getattr("_events")?.extract::<Vec<String>>()?;
                    events.sort();
                    assert_eq!(events, ["handle_value", "property_value", "return", "return", "value"]);
                    Ok(())
                })
            },
        ).unwrap();
    }

    #[test]
    fn callable_annotation_origins_discard_partial_failed_module_acquisition() {
        let config = annotation_fixture_config();
        live_operation::with_session(
            LivePolicy::from_config(&config),
            |_| {
                Python::attach(|py| {
                    let fixture = PyModule::from_code(
                        py,
                        &CString::new(indoc::indoc! {r#"
                        import types
                        class Broken(types.ModuleType):
                            def __getattribute__(self, name):
                                if name == "__doc__":
                                    raise RuntimeError("module documentation unavailable")
                                return super().__getattribute__(name)
                        bad = Broken("annotation_failed")
                        exec("class ObservedType: pass\ndef observed(value: 'Any') -> 'Sequence[int]': return value", bad.__dict__)
                    "#})
                        .unwrap(),
                        pyo3::ffi::c_str!("annotation_failure_setup.py"),
                        pyo3::ffi::c_str!("annotation_failure_setup"),
                    )?;
                    let bad = fixture
                        .getattr("bad")?
                        .cast_into::<PyModule>()
                        .map_err(PyErr::from)?;
                    let mut facts = AnnotationFacts::default();
                    let error = live_operation::LiveSession::inspect_module(
                        &config,
                        &bad,
                        None,
                        &mut facts,
                    )
                    .unwrap_err();
                    assert!(
                        error
                            .to_string()
                            .contains("module documentation unavailable")
                    );
                    assert_eq!(facts, AnnotationFacts::default());
                    let good = PyModule::from_code(
                        py,
                        pyo3::ffi::c_str!("def kept(value: int) -> int: return value"),
                        pyo3::ffi::c_str!("annotation_kept.py"),
                        pyo3::ffi::c_str!("annotation_kept"),
                    )?;
                    live_operation::LiveSession::inspect_module(
                        &config,
                        &good,
                        None,
                        &mut facts,
                    )?;
                    assert_eq!(facts.callable_count(), 1);
                    assert_eq!(
                        facts
                            .callable("annotation_kept.kept", CallableKind::Function)
                            .source_member,
                        "annotation_kept.kept"
                    );
                    Ok(())
                })
            },
        )
        .unwrap();
    }

    #[test]
    fn execution_accounting_counts_terminal_work_exactly() {
        let external = Codegen::default()
            .modules_from_ir(SchemaIr {
                modules: vec![crate::ModuleIr {
                    name: "accounting_external".to_owned(),
                    docstring: None,
                    is_package: false,
                    classes: vec![],
                    enums: vec![],
                    functions: vec![],
                    properties: vec![],
                    submodules: vec![],
                    prelude: vec![],
                    imports: vec![],
                    type_vars: vec![],
                }],
            })
            .unwrap()
            .generate_with_report_inner_tracking(
                EmissionPolicy::new(TokenStreamMetadata::Omitted),
                None,
            )
            .unwrap();
        assert_eq!(external.canonical_renders, 1);
        assert_eq!(external.module_tree_clones, 0);
        assert_eq!(external.validation_lowering_passes, 1);
        assert_eq!(external.normalization_passes, 1);

        let mut methods = String::new();
        for index in 0..20 {
            write!(
                methods,
                "    def method_{index}(self, value: int, text: str) -> int:\n\
                 \x20       \"\"\"A deliberately substantial inherited method.\"\"\"\n\
                 \x20       return value\n"
            )
            .unwrap();
        }
        let source = format!("class Base:\n{methods}\nclass Derived(Base):\n    pass\n");
        let adaptive = Codegen::default()
            .module_from_str(&source, "accounting_live")
            .unwrap()
            .generate_with_report_inner_tracking(
                EmissionPolicy::new(TokenStreamMetadata::Omitted),
                None,
            )
            .unwrap();
        assert_eq!(adaptive.canonical_renders, 1);
        assert_eq!(adaptive.module_tree_clones, 0);
        assert_eq!(adaptive.validation_lowering_passes, 0);
        assert_eq!(adaptive.normalization_passes, 1);
    }

    #[test]
    fn adaptive_generation_emits_selected_warning_once() {
        const CHILD_ENV: &str = "PYO3_BINDGEN_WARNING_EMISSION_CHILD";
        const CHILD_ROLE: &str = "pyo3-bindgen-warning-emission-child-v1";
        const TEST_NAME: &str = "codegen::tests::adaptive_generation_emits_selected_warning_once";

        if env::var(CHILD_ENV).as_deref() == Ok(CHILD_ROLE) {
            let subscriber = tracing_subscriber::fmt()
                .with_max_level(tracing::Level::WARN)
                .without_time()
                .with_target(false)
                // Keep parent-side substring assertions hermetic against ambient color variables.
                .with_ansi(false)
                .with_writer(io::stderr)
                .finish();
            let _subscriber = subscriber::set_default(subscriber);
            let mut methods = String::new();
            for index in 0..20 {
                write!(
                    methods,
                    "    def method_{index}(self, value: int, text: str) -> int:\n\
                     \x20       \"\"\"A deliberately substantial inherited method.\"\"\"\n\
                     \x20       ...\n"
                )
                .unwrap();
            }
            let source = format!(
                "def pyo3_embed_python_source_code():\n\
                 \x20   pass\n\n\
                 class Base:\n\
                 {methods}\
                 class Derived(Base):\n\
                 \x20   pass\n"
            );
            let generated = Codegen::default()
                .module_from_str(&source, "mod_selected_warning")
                .unwrap()
                .generate_with_report()
                .unwrap();
            assert_eq!(
                generated
                    .report
                    .diagnostics
                    .iter()
                    .filter(|diagnostic| diagnostic.code == "function_generated_name_renamed")
                    .count(),
                1,
                "the selected report itself must contain one warning",
            );
            return;
        }

        let output = Command::new(env::current_exe().unwrap())
            .args(["--exact", TEST_NAME, "--nocapture"])
            .env(CHILD_ENV, CHILD_ROLE)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "warning-emission child failed\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr),
        );
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(
            stderr
                .matches("conflicts with generated module support")
                .count(),
            1,
            "only the selected candidate may emit its warning:\n{stderr}",
        );
    }

    #[test]
    fn empty_external_import_origin_is_an_error_instead_of_a_panic() {
        Python::initialize();
        let mut module = Module::empty_local(Path::from_py("empty_import_origin"));
        module
            .imports
            .push(Import::new(Path::default(), Path::from_py("external.Type")));
        let cfg = Config {
            generate_dependencies: true,
            ..Config::default()
        };
        let codegen = Codegen {
            cfg,
            modules: vec![module],
            source_mode: SourceMode::Live,
            ..Codegen::default()
        };

        let error = codegen
            .generate()
            .expect_err("empty import origin must be rejected");
        assert!(
            error.to_string().contains("empty external import origin"),
            "unexpected error: {error}",
        );
    }

    #[test]
    fn candidate_live_tree_rejects_internal_duplicate_paths() {
        let duplicate = Module::empty_local(Path::from_py("candidate.shared"));
        let mut candidate = Module::empty_local(Path::from_py("candidate"));
        candidate.submodules = vec![duplicate.clone(), duplicate];

        let error = Codegen::default()
            .ensure_live_module_tree_available(&candidate)
            .expect_err("candidate tree must reject duplicate paths");
        assert!(
            error
                .to_string()
                .contains("duplicate live module path 'candidate.shared'"),
            "unexpected error: {error}",
        );
    }

    #[test]
    fn single_candidate_generation_emits_selection_summary() {
        const CHILD_ENV: &str = "PYO3_BINDGEN_SELECTION_SUMMARY_CHILD";
        const CHILD_ROLE: &str = "pyo3-bindgen-selection-summary-child-v1";
        const TEST_NAME: &str =
            "codegen::tests::single_candidate_generation_emits_selection_summary";

        if env::var(CHILD_ENV).as_deref() == Ok(CHILD_ROLE) {
            let subscriber = tracing_subscriber::fmt()
                .with_max_level(tracing::Level::DEBUG)
                .without_time()
                .with_target(false)
                // The parent asserts plain-text `key=value` substrings; ANSI styling would split
                // them, and the default depends on ambient `NO_COLOR`/`FORCE_COLOR`.
                .with_ansi(false)
                .with_writer(io::stderr)
                .finish();
            let _subscriber = subscriber::set_default(subscriber);
            Codegen::default()
                .modules_from_ir(SchemaIr {
                    modules: vec![crate::ModuleIr {
                        name: "selection_summary".to_owned(),
                        docstring: None,
                        is_package: false,
                        classes: vec![],
                        enums: vec![],
                        functions: vec![],
                        properties: vec![],
                        submodules: vec![],
                        prelude: vec![],
                        imports: vec![],
                        type_vars: vec![],
                    }],
                })
                .unwrap()
                .generate_artifact_with_report()
                .unwrap();
            return;
        }

        let output = Command::new(env::current_exe().unwrap())
            .args(["--exact", TEST_NAME, "--nocapture"])
            .env(CHILD_ENV, CHILD_ROLE)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "selection-summary child failed\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr),
        );
        let stderr = String::from_utf8_lossy(&output.stderr);
        let summaries = stderr
            .lines()
            .filter(|line| line.contains("generation candidate selected"))
            .collect::<Vec<_>>();
        assert_eq!(
            summaries.len(),
            1,
            "selection child must emit exactly one summary: {stderr}"
        );
        let summary = summaries[0];
        for field in [
            "operation_id=\"op:fnv1a64:",
            "selected_candidate=\"single\"",
            "candidate_bytes=",
        ] {
            assert!(summary.contains(field), "missing {field:?}: {summary}");
        }
    }
}
