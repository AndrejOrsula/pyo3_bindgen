//! End-to-end private live selection; acquisition executes Python exactly as ordinary live
//! generation does. These tests never round-trip through captured external IR.

use super::*;
use crate::emission::EmittedBindings;
use crate::{Codegen, Config, GenerationOptions};
use std::collections::BTreeMap;

fn config(deduplicate: bool) -> Config {
    Config {
        generate_dependencies: false,
        traverse_submodules: false,
        generate_provenance: false,
        generate_preludes: false,
        deduplicate_inherited_members: deduplicate,
        ..Config::default()
    }
}

fn selected(
    module: &str,
    source: &str,
    roots: &[&str],
    referenced: ReferencedTypes,
    deduplicate: bool,
    builders: bool,
) -> crate::Result<EmittedBindings> {
    Codegen::new(config(deduplicate))
        .with_generation_options(GenerationOptions::new().with_call_builders(builders))
        .with_live_selection(roots, referenced)?
        .module_from_str(source, module)?
        .generate_selected_fixture()
}

#[test]
fn live_selection_retains_only_requested_function_and_original_type_dependency() {
    let source = "class Item: pass\ndef keep(value: 'Item') -> 'Item': return value\ndef omit() -> int: return 9\n";
    for policy in [ReferencedTypes::Include, ReferencedTypes::Dynamic] {
        let emitted = selected(
            "fx_live_first",
            source,
            &["fx_live_first.keep"],
            policy,
            false,
            false,
        )
        .expect("live selection fixture generates");
        let output = emitted.artifact.contents();
        assert!(output.contains("pub fn keep"));
        assert!(!output.contains("pub fn omit"));
        assert_eq!(
            output.contains("pub struct Item"),
            policy == ReferencedTypes::Include
        );
        let selection = emitted
            .selection
            .expect("selected emission includes selection details");
        let expected = if policy == ReferencedTypes::Include {
            vec!["fx_live_first", "fx_live_first.Item", "fx_live_first.keep"]
        } else {
            vec!["fx_live_first", "fx_live_first.keep"]
        };
        assert_eq!(
            selection
                .selection
                .retained
                .keys()
                .map(String::as_str)
                .collect::<Vec<_>>(),
            expected
        );
        assert_eq!(
            selection.selection.fallbacks.len(),
            usize::from(policy == ReferencedTypes::Dynamic)
        );
    }
}

#[test]
fn live_flat_selection_retains_complete_local_ancestor_chain() {
    let source = "class Root: pass\nclass Middle(Root): pass\nclass Leaf(Middle, list): pass\ndef keep(): return 1\n";
    for deduplicate in [false, true] {
        for referenced in [ReferencedTypes::Include, ReferencedTypes::Dynamic] {
            let emitted = selected(
                "fx_live_ancestor_closure",
                source,
                &["fx_live_ancestor_closure.Leaf"],
                referenced,
                deduplicate,
                false,
            )
            .expect("live ancestor selection fixture generates");
            let selection = emitted
                .selection
                .expect("selected emission includes ancestor details");
            assert_eq!(
                selection
                    .selection
                    .retained
                    .get("fx_live_ancestor_closure.Root"),
                Some(&Extent::Structure)
            );
            assert_eq!(
                selection
                    .selection
                    .retained
                    .get("fx_live_ancestor_closure.Middle"),
                Some(&Extent::Structure)
            );
            assert_eq!(
                selection
                    .selection
                    .retained
                    .get("fx_live_ancestor_closure.Leaf"),
                Some(&Extent::Surface)
            );
            assert!(
                !selection
                    .selection
                    .retained
                    .keys()
                    .any(|path| path.starts_with("builtins.")),
                "external list ancestry must not become a local dependency"
            );
        }
    }

    let mut disabled_config = config(false);
    disabled_config.generate_classes = false;
    let emitted = Codegen::new(disabled_config)
        .with_live_selection(&["fx_live_ancestor_closure.keep"], ReferencedTypes::Include)
        .expect("live selection options activate before registration")
        .module_from_str(source, "fx_live_ancestor_closure")
        .expect("live ancestor fixture source registers")
        .generate_selected_fixture()
        .expect("live ancestor fixture generates");
    assert_eq!(
        emitted
            .selection
            .expect("selected emission includes retained declarations")
            .selection
            .retained
            .keys()
            .map(String::as_str)
            .collect::<Vec<_>>(),
        vec!["fx_live_ancestor_closure", "fx_live_ancestor_closure.keep"]
    );

    let emitted = selected(
        "fx_live_disabled_ancestor",
        "class _HiddenBase: pass\nclass Public(_HiddenBase): pass\n",
        &["fx_live_disabled_ancestor.Public"],
        ReferencedTypes::Include,
        false,
        false,
    )
    .expect("live disabled-ancestor fixture generates");
    let retained = emitted
        .selection
        .expect("selected emission includes retained declarations")
        .selection
        .retained;
    assert!(retained.contains_key("fx_live_disabled_ancestor.Public"));
    assert!(!retained.contains_key("fx_live_disabled_ancestor._HiddenBase"));
}

#[test]
fn live_selection_full_roots_preserve_same_scope_bytes_and_report() {
    let source = "class Item:\n    def __init__(self, value: int = 2): self.value = value\n    def get(self) -> int: return self.value\ndef identity(value: 'Item') -> 'Item': return value\n";
    for deduplicate in [false, true] {
        for builders in [false, true] {
            let ordinary = Codegen::new(config(deduplicate))
                .with_generation_options(GenerationOptions::new().with_call_builders(builders))
                .module_from_str(source, "fx_live_full")
                .expect("ordinary live fixture source registers")
                .generate_artifact_with_report()
                .expect("ordinary live fixture generates with a report");
            let selected = selected(
                "fx_live_full",
                source,
                &["fx_live_full"],
                ReferencedTypes::Include,
                deduplicate,
                builders,
            )
            .expect("full-root live selection fixture generates");
            assert_eq!(selected.artifact.contents(), ordinary.artifact.contents());
            // Builders opt into observation identity; ownership activation is intentional
            // here.
            let mut report = selected.generated.report;
            report
                .operation_id
                .clone_from(&ordinary.report.operation_id);
            assert_eq!(
                serde_json::to_value(report).expect("selected report serializes"),
                serde_json::to_value(ordinary.report).expect("ordinary report serializes")
            );
        }
    }
}

#[test]
fn live_selection_reports_missing_disabled_and_empty_roots() {
    let source =
        "from enum import Enum\nclass Mode(Enum): A = 1\ndef visible(): return 1\n_hidden = 3\n";
    for (roots, expected) in [
        (vec![], "NoRoots"),
        (vec!["fx_live_errors.missing"], "MissingRoot"),
        (vec!["fx_live_errors._hidden"], "DisabledRoot"),
    ] {
        let error = selected(
            "fx_live_errors",
            source,
            &roots,
            ReferencedTypes::Include,
            false,
            false,
        )
        .err()
        .expect("invalid root must fail");
        assert!(error.to_string().contains(expected), "{error}");
    }
    let mut cfg = config(false);
    cfg.generate_enums = false;
    let error = Codegen::new(cfg)
        .with_live_selection(&["fx_live_disabled_enum.Mode"], ReferencedTypes::Include)
        .expect("disabled-enum selection activates before registration")
        .module_from_str(source, "fx_live_disabled_enum")
        .expect("disabled-enum fixture source registers")
        .generate_selected_fixture()
        .err()
        .expect("disabled enum root must fail");
    assert!(error.to_string().contains("DisabledRoot"), "{error}");
}

#[test]
fn live_selection_rejects_late_activation() {
    let codegen = Codegen::new(config(false))
        .module_from_str("def keep(): return 1\n", "fx_live_late")
        .expect("live source fixture registers before activation check");
    assert!(
        codegen
            .with_live_selection(&["fx_live_late.keep"], ReferencedTypes::Include)
            .unwrap_err()
            .to_string()
            .contains("must precede source registration")
    );
}

#[test]
fn live_selection_uses_captured_property_accessor_scope_atomically() {
    let source = "class Item: pass\nclass A:\n    @property\n    def value(self) -> 'Item': return Item()\n    @value.setter\n    def value(self, value: 'Item'): pass\n";
    for policy in [ReferencedTypes::Include, ReferencedTypes::Dynamic] {
        for deduplicate in [false, true] {
            for root in ["fx_live_property_scope.A.value", "fx_live_property_scope.A"] {
                let emitted = selected(
                    "fx_live_property_scope",
                    source,
                    &[root],
                    policy,
                    deduplicate,
                    false,
                )
                .expect("both accessors have captured defining-module scopes");
                let output = emitted.artifact.contents();
                assert!(
                    output.contains("fn value") && output.contains("fn set_value"),
                    "selected property surface is incomplete:\n{output}"
                );
                assert_eq!(
                    output.contains("pub struct Item"),
                    policy == ReferencedTypes::Include,
                    "property annotations must resolve against their captured module scope:\n{output}"
                );
            }
        }
    }

    // An explicit inspect.Signature has no trustworthy globals provenance. Its string
    // annotations must stay dynamic and must not borrow Item from the containing module.
    let untrusted = r#"
import inspect
class Item: pass
def _get(self): return Item()
_get.__signature__ = inspect.Signature(
    [inspect.Parameter("self", inspect.Parameter.POSITIONAL_OR_KEYWORD)],
    return_annotation="Item",
)
def _set(self, value): pass
_set.__signature__ = inspect.Signature([
    inspect.Parameter("self", inspect.Parameter.POSITIONAL_OR_KEYWORD),
    inspect.Parameter("value", inspect.Parameter.POSITIONAL_OR_KEYWORD, annotation="Item"),
])
class A:
    value = property(_get, _set)
"#;
    for policy in [ReferencedTypes::Include, ReferencedTypes::Dynamic] {
        for root in [
            "fx_live_untrusted_property_scope.A.value",
            "fx_live_untrusted_property_scope.A",
        ] {
            let emitted = selected(
                "fx_live_untrusted_property_scope",
                untrusted,
                &[root],
                policy,
                false,
                false,
            )
            .expect("untrusted accessor annotations remain a dynamic property");
            let output = emitted.artifact.contents();
            assert!(output.contains("fn value") && output.contains("fn set_value"));
            assert!(
                !output.contains("pub struct Item"),
                "untrusted accessor globals must not resolve against the child module:\n{output}"
            );
            assert!(
                output.contains("PyAny"),
                "untrusted accessor annotations must lower dynamically:\n{output}"
            );
            assert!(
                !emitted
                    .selection
                    .expect("selected emission includes property-scope details")
                    .selection
                    .retained
                    .contains_key("fx_live_untrusted_property_scope.Item"),
                "untrusted accessors must not select a module-local Item"
            );
        }
    }

    // A generation-policy exclusion stays disabled even when the excluded member's
    // annotation owner was not acquired.
    let mut cfg = config(false);
    cfg.generate_properties = false;
    let error = Codegen::new(cfg)
        .with_live_selection(
            &["fx_live_property_scope_disabled.A.value"],
            ReferencedTypes::Include,
        )
        .expect("property selection activates before source registration")
        .module_from_str(source, "fx_live_property_scope_disabled")
        .expect("property-scope fixture source registers")
        .generate_selected_fixture()
        .err()
        .expect("property generation is disabled");
    assert!(error.to_string().contains("DisabledRoot"), "{error}");
}

#[test]
fn live_selection_keeps_acquisition_diagnostics_from_omitted_addresses() {
    let source = "def keep() -> int: return 1\ndef __dir__(): return ['keep', 'broken']\ndef __getattr__(name):\n    if name == 'broken': raise RuntimeError('unreadable fixture attribute')\n    raise AttributeError(name)\n";
    let ordinary = Codegen::new(config(false))
        .module_from_str(source, "fx_live_diagnostics")
        .expect("ordinary diagnostics fixture source registers")
        .generate_artifact_with_report()
        .expect("ordinary diagnostics fixture generates with a report");
    let emitted = selected(
        "fx_live_diagnostics",
        source,
        &["fx_live_diagnostics.keep"],
        ReferencedTypes::Include,
        false,
        false,
    )
    .expect("selected diagnostics fixture generates");
    assert_ne!((ordinary.report.diagnostics).len(), 0);
    assert_eq!(
        emitted.generated.report.diagnostics,
        ordinary.report.diagnostics
    );
    assert_eq!(emitted.generated.report.complete, ordinary.report.complete);
    let error = selected(
        "fx_live_diagnostics",
        source,
        &["fx_live_diagnostics.broken"],
        ReferencedTypes::Include,
        false,
        false,
    )
    .err()
    .expect("failed attribute read must remain unavailable");
    assert!(error.to_string().contains("UnacquiredRoot"), "{error}");
}

#[test]
fn live_selection_mixed_property_accessors_keep_their_declaring_scopes() {
    let source = include_str!("../../tests/fixtures/selection/live_mixed_owner_property.py")
        .replace("live_baseline_property_pkg", "fx_live_mixed_property");
    crate::live_operation::with_attached(
        crate::live_operation::LivePolicy::from_config(&Config::default()),
        |py| {
            let source =
                std::ffi::CString::new(source).expect("test module source contains no NUL bytes");
            pyo3::types::PyModule::from_code(
                py,
                source.as_c_str(),
                c"fx_mixed_setup.py",
                c"fx_mixed_setup",
            )?;
            Ok(())
        },
    )
    .expect("live fixture setup module imports successfully");
    for deduplicate in [false, true] {
        let mut cfg = config(deduplicate);
        cfg.traverse_submodules = true;
        let emitted = Codegen::new(cfg)
            .with_live_selection(
                &["fx_live_mixed_property.b.B.value"],
                ReferencedTypes::Include,
            )
            .expect("mixed-property selection activates")
            .module_names(["fx_live_mixed_property.a", "fx_live_mixed_property.b"])
            .expect("mixed-property source modules register")
            .generate_selected_fixture()
            .expect("both mixed-owner accessor scopes were captured");
        let output = emitted.artifact.contents();
        assert!(
            output.contains("-> ::pyo3::PyResult<super::a::Item>"),
            "getter must retain A's declaring module scope:\n{output}"
        );
        assert!(
            output.contains("p_value: &Item") && !output.contains("p_value: &super::a::Item"),
            "setter must retain B's declaring module scope:\n{output}"
        );
        let retained = emitted
            .selection
            .expect("selected mixed-property emission includes selection details")
            .selection
            .retained;
        assert!(retained.contains_key("fx_live_mixed_property.a.Item"));
        assert!(retained.contains_key("fx_live_mixed_property.b.Item"));
    }
}

#[test]
fn live_selection_alias_with_unacquired_origin_is_not_an_unsupported_declaration() {
    let error = selected("fx_live_unacquired_alias", "import sys, types\n_child = types.ModuleType('fx_live_unacquired_alias.child')\nexec('class Item: pass', _child.__dict__)\nsys.modules[_child.__name__] = _child\nfrom fx_live_unacquired_alias.child import Item as Number\n", &["fx_live_unacquired_alias.Number"], ReferencedTypes::Include, false, false)
        .err().expect("dependency discovery is disabled");
    assert!(error.to_string().contains("UnacquiredRoot"), "{error}");
}

#[test]
fn live_selection_repeated_terminals_do_not_reinspect_owners_or_accessors() {
    use pyo3::types::PyAnyMethods;
    let source = "
_reads = {'class_metadata': 0, 'accessors': 0}
class _Meta(type):
    def __getattribute__(cls, name):
        if name in {'__bases__', '__mro__', '__dict__', '__annotations__', '__annotate__'}:
            _reads['class_metadata'] += 1
        return super().__getattribute__(name)
class _Property(property):
    def __getattribute__(self, name):
        if name in {'fget', 'fset'}:
            _reads['accessors'] += 1
        return super().__getattribute__(name)
class A(metaclass=_Meta):
    field: int
    @_Property
    def value(self) -> int: return 7
";
    let reads = || {
        crate::live_operation::with_attached(
            crate::live_operation::LivePolicy::from_config(&Config::default()),
            |py| {
                Ok(py
                    .import("fx_live_no_reinspection")?
                    .getattr("_reads")?
                    .extract::<BTreeMap<String, usize>>()?)
            },
        )
        .expect("Python metadata read completes")
    };
    for deduplicate in [false, true] {
        let registered = Codegen::new(config(deduplicate))
            .with_live_selection(&["fx_live_no_reinspection.A"], ReferencedTypes::Include)
            .expect("metadata query selection activates")
            .module_from_str(source, "fx_live_no_reinspection")
            .expect("metadata query fixture source registers");
        let acquired = reads();
        assert!(acquired["class_metadata"] > 0);
        assert!(acquired["accessors"] > 0);
        let first = registered
            .clone()
            .generate_selected_fixture()
            .expect("first selected emission succeeds");
        let second = registered
            .generate_selected_fixture()
            .expect("repeated selected emission succeeds");
        assert_eq!(first.artifact.contents(), second.artifact.contents());
        assert_eq!(
            reads(),
            acquired,
            "selected projection/emission reread Python metadata"
        );
    }
}

#[test]
fn live_selection_cannot_hide_full_source_definition_budget_failures() {
    let source = "def keep() -> int: return 1\ndef omitted_a() -> int: return 2\ndef omitted_b() -> int: return 3\n";
    let (result, attempts) = crate::emission::candidate_observation::observe(|| {
        Codegen::new(config(true))
            .with_budget(crate::GenerationBudget {
                max_definitions: 2,
                ..Default::default()
            })
            .with_live_selection(&["fx_live_source_budget.keep"], ReferencedTypes::Include)
            .expect("source-budget selection activates")
            .module_from_str(source, "fx_live_source_budget")
            .expect("source-budget fixture source registers")
            .generate_selected_fixture()
    });
    let crate::PyBindgenError::ResourceLimitExceeded(limit) =
        result.err().expect("full source exceeds the budget")
    else {
        panic!("source budget must retain its typed failure");
    };
    assert_eq!(limit.kind, crate::ResourceKind::Definitions);
    assert_eq!(limit.limit, 2);
    assert!(limit.observed > limit.limit);
    assert!(
        attempts.is_empty(),
        "source-wide failure must precede candidate emission"
    );
}
