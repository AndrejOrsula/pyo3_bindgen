//! Bounded explanations for dynamic selection fallbacks.
//!
//! This projection is deliberately separate from analysis sidecars.  Selection records an omitted
//! local target on the source graph; emission records the complete namespace resolution beside
//! the selected resolution.  Joining those two observations here gives one canonical source
//! position for every final-winner fallback without resolving an annotation a second time.

use super::FallbackReason;
use super::meter::{SelectionMeter, SelectionResourceError};
use super::source::SourceSelection;
use crate::Result;
use crate::analysis::{self, SymbolKind};
use crate::annotation::{AnnotationFacts, CallableKind};
use crate::emission::EmissionDecisions;
use crate::resource::{BudgetTracker, ResourcePhase};
use crate::syntax::common::function_definition::{EmittedSignature, MemberKind, SignatureResult};
use crate::typing::into_rs::{ReferenceTarget, Resolution, TypeDecision};
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet};

/// Slot of a selection fallback position, limited to what semantic manifests can carry.
///
/// Each variant is a position kind the manifest schemas accept, in the order of the analysis
/// [`analysis::PositionKind`] it was split from, so sorted fallbacks keep their order. Only
/// slots that selection explains are representable: an awaited return belongs to analysis
/// sidecars, and the schemas' `setter_result` and `type_alias` kinds have no selection producer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(crate) enum SelectionPositionKind {
    Parameter { ordinal: usize },
    SyntheticParameter { ordinal: usize },
    Return,
    Getter,
    Setter,
}

/// Canonical source position affected by a selection fallback.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) struct SelectionPosition {
    pub(crate) symbol: String,
    pub(crate) symbol_kind: SymbolKind,
    pub(crate) kind: SelectionPositionKind,
}

impl SelectionPosition {
    pub(crate) fn symbol(&self) -> &str {
        &self.symbol
    }

    pub(crate) const fn symbol_kind(&self) -> SymbolKind {
        self.symbol_kind
    }

    pub(crate) const fn kind(&self) -> SelectionPositionKind {
        self.kind
    }
}

/// Selection-specific reason for one omitted local target.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) enum SelectionFallbackReason {
    NotSelected,
    Disabled,
}

impl SelectionFallbackReason {
    pub(crate) const fn code(self) -> &'static str {
        match self {
            Self::NotSelected => "not_selected",
            Self::Disabled => "disabled",
        }
    }
}

/// One canonical position/target/reason fallback record.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) struct SelectionFallback {
    pub(crate) position: SelectionPosition,
    pub(crate) target: String,
    pub(crate) reason: SelectionFallbackReason,
}

impl SelectionFallback {
    pub(crate) const fn position(&self) -> &SelectionPosition {
        &self.position
    }

    pub(crate) fn target(&self) -> &str {
        &self.target
    }

    pub(crate) const fn reason(&self) -> SelectionFallbackReason {
        self.reason
    }
}

/// Finite, sorted selection fallback explanations for the final emission winner.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SelectionPrecision {
    pub(crate) affected_positions: usize,
    pub(crate) omitted_targets: usize,
    pub(crate) fallbacks: Vec<SelectionFallback>,
}

impl SelectionPrecision {
    pub(crate) const fn affected_positions(&self) -> usize {
        self.affected_positions
    }

    pub(crate) const fn omitted_targets(&self) -> usize {
        self.omitted_targets
    }

    pub(crate) fn fallbacks(&self) -> &[SelectionFallback] {
        &self.fallbacks
    }

    /// Join source selection obligations with the final winner's original lowering references.
    ///
    /// `original_resolution` is used whenever selected lowering erased children (for example a
    /// dynamic dictionary or set handle).  Every lookup, resolution visit, position insertion
    /// and fallback record is charged against the terminal emission-phase model-node budget.
    pub(crate) fn from_selected(
        decisions: &EmissionDecisions,
        source: &SourceSelection,
        budget: &BudgetTracker,
    ) -> Result<Self> {
        let mut explanation = Explanation::new(source, budget)?;

        let result = (|| {
            for module in &decisions.modules {
                for member in &module.signatures {
                    explanation.explain_member(&decisions.annotations, member)?;
                }
            }
            Ok(())
        })();

        match result {
            Ok(()) => explanation.finish(),
            Err(error) => Err(completion_error(error, &mut explanation.meter)),
        }
    }
}

struct Explanation<'a> {
    fallback_index: BTreeMap<String, Vec<IndexedFallback>>,
    positions: BTreeSet<SelectionPosition>,
    omitted_targets: BTreeSet<String>,
    records: BTreeSet<SelectionFallback>,
    meter: SelectionMeter<'a>,
}

impl<'a> Explanation<'a> {
    fn new(source: &SourceSelection, budget: &'a BudgetTracker) -> Result<Self> {
        let mut meter = SelectionMeter::new(budget, ResourcePhase::Emission);
        if let Err(error) = meter.entry().map_err(resource_error) {
            return Err(completion_error(error, &mut meter));
        }
        let fallback_index = match index_fallbacks(source, &mut meter) {
            Ok(index) => index,
            Err(error) => return Err(completion_error(error, &mut meter)),
        };
        Ok(Self {
            fallback_index,
            positions: BTreeSet::new(),
            omitted_targets: BTreeSet::new(),
            records: BTreeSet::new(),
            meter,
        })
    }

    fn finish(mut self) -> Result<SelectionPrecision> {
        let fallback_count = self.records.len();
        let result = match self.meter.charge(fallback_count).map_err(resource_error) {
            Ok(()) => {
                let fallbacks = self.records.into_iter().collect();
                Ok(SelectionPrecision {
                    affected_positions: self.positions.len(),
                    omitted_targets: self.omitted_targets.len(),
                    fallbacks,
                })
            }
            Err(error) => Err(error),
        };
        match self.meter.exit().map_err(resource_error) {
            Err(error) => Err(error),
            Ok(()) => result,
        }
    }

    fn explain_member(&mut self, facts: &AnnotationFacts, member: &EmittedSignature) -> Result<()> {
        match member.signature.kind {
            MemberKind::Callable(kind) => self.explain_callable(facts, member, kind),
            MemberKind::Getter | MemberKind::Setter => self.explain_property(facts, member),
        }
    }

    fn explain_callable(
        &mut self,
        facts: &AnnotationFacts,
        member: &EmittedSignature,
        kind: CallableKind,
    ) -> Result<()> {
        self.meter.visit().map_err(resource_error)?;
        let observed = facts
            .get_emitted_callable(member, kind)
            .ok_or_else(|| inconsistent("missing callable observation for selected signature"))?;
        if observed.bindings.len() != member.signature.parameters.len() {
            return Err(inconsistent("parameter association count"));
        }
        self.meter.visit().map_err(resource_error)?;
        let (source, _) = analysis::canonical_member(facts, member, &observed.source_member);
        let symbol_kind = callable_symbol_kind(kind);
        let parameter_bindings = member
            .signature
            .parameters
            .iter()
            .zip(&observed.bindings)
            .enumerate();
        for (ordinal, ((_, typ), binding)) in parameter_bindings {
            let kind = binding.original.map_or(
                SelectionPositionKind::SyntheticParameter { ordinal },
                |ordinal| SelectionPositionKind::Parameter { ordinal },
            );
            self.explain_slot(member, &source, symbol_kind, kind, &typ.decision)?;
        }
        if let SignatureResult::Lowered(typ) = &member.signature.result {
            self.explain_slot(
                member,
                &source,
                symbol_kind,
                SelectionPositionKind::Return,
                &typ.decision,
            )?;
        }
        Ok(())
    }

    fn explain_property(
        &mut self,
        facts: &AnnotationFacts,
        member: &EmittedSignature,
    ) -> Result<()> {
        self.meter.visit().map_err(resource_error)?;
        let property = facts
            .get_emitted_property(member)
            .ok_or_else(|| inconsistent("missing property observation for selected signature"))?;
        self.meter.visit().map_err(resource_error)?;
        let (source, _) = analysis::canonical_member(facts, member, &property.source_member);
        let (kind, decision) = property_slot(member)?;
        self.explain_slot(member, &source, SymbolKind::Property, kind, decision)
    }

    fn explain_slot(
        &mut self,
        member: &EmittedSignature,
        source: &str,
        symbol_kind: SymbolKind,
        kind: SelectionPositionKind,
        decision: &TypeDecision,
    ) -> Result<()> {
        let fallbacks = matching_fallbacks(member, source, &self.fallback_index, &mut self.meter)?;
        if fallbacks.is_empty() {
            return Ok(());
        }

        let resolution = decision
            .original_resolution
            .as_deref()
            .unwrap_or(&decision.resolution);
        let mut targets = BTreeSet::new();
        collect_local_targets(resolution, &mut targets, &mut self.meter)?;
        self.meter.visit().map_err(resource_error)?;
        let position = SelectionPosition {
            symbol: source.to_owned(),
            symbol_kind,
            kind,
        };
        for fallback in fallbacks {
            // Charge the target lookup before consulting the original resolution set.
            self.meter.visit().map_err(resource_error)?;
            if targets.contains(&fallback.target) {
                self.record_fallback(&position, fallback)?;
            }
        }
        Ok(())
    }

    fn record_fallback(
        &mut self,
        position: &SelectionPosition,
        fallback: IndexedFallback,
    ) -> Result<()> {
        if !self.positions.contains(position) {
            self.meter.visit().map_err(resource_error)?;
            self.positions.insert(position.clone());
        }
        // Charge before the set insertion so a rejected record never leaves an over-limit
        // semantic result partially constructed.
        self.meter.visit().map_err(resource_error)?;
        let record = SelectionFallback {
            position: position.clone(),
            target: fallback.target.clone(),
            reason: fallback.reason,
        };
        if self.records.insert(record) && !self.omitted_targets.contains(&fallback.target) {
            self.meter.visit().map_err(resource_error)?;
            self.omitted_targets.insert(fallback.target);
        }
        Ok(())
    }
}

fn callable_symbol_kind(kind: CallableKind) -> SymbolKind {
    match kind {
        CallableKind::Function => SymbolKind::Function,
        CallableKind::Method => SymbolKind::Method,
        CallableKind::Closure => SymbolKind::Closure,
    }
}

/// The one typed slot of a property accessor: a getter's result or a setter's value.
fn property_slot(member: &EmittedSignature) -> Result<(SelectionPositionKind, &TypeDecision)> {
    match member.signature.kind {
        MemberKind::Getter => {
            let SignatureResult::Lowered(typ) = &member.signature.result else {
                return Err(inconsistent("getter result"));
            };
            if !member.signature.parameters.is_empty() {
                return Err(inconsistent("getter parameters"));
            }
            Ok((SelectionPositionKind::Getter, &typ.decision))
        }
        MemberKind::Setter => {
            let [(_, typ)] = member.signature.parameters.as_slice() else {
                return Err(inconsistent("setter value slot"));
            };
            if !matches!(member.signature.result, SignatureResult::Setter) {
                return Err(inconsistent("setter result"));
            }
            Ok((SelectionPositionKind::Setter, &typ.decision))
        }
        MemberKind::Callable(_) => Err(inconsistent("property member kind")),
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct IndexedFallback {
    target: String,
    reason: SelectionFallbackReason,
}

fn resource_error(error: SelectionResourceError) -> crate::PyBindgenError {
    error.into_generation()
}

fn completion_error(
    error: crate::PyBindgenError,
    meter: &mut SelectionMeter<'_>,
) -> crate::PyBindgenError {
    meter.exit().map_err(resource_error).err().unwrap_or(error)
}

fn index_fallbacks(
    source: &SourceSelection,
    meter: &mut SelectionMeter<'_>,
) -> Result<BTreeMap<String, Vec<IndexedFallback>>> {
    let mut index = BTreeMap::<String, Vec<IndexedFallback>>::new();
    for fallback in &source.selection.fallbacks {
        // Precharge before inserting the source lookup entry.
        meter.visit().map_err(resource_error)?;
        let reason = match fallback.reason {
            FallbackReason::NotSelected => SelectionFallbackReason::NotSelected,
            FallbackReason::Disabled => SelectionFallbackReason::Disabled,
        };
        index
            .entry(fallback.source.clone())
            .or_default()
            .push(IndexedFallback {
                target: fallback.target.clone(),
                reason,
            });
    }
    for entries in index.values_mut() {
        meter.visit().map_err(resource_error)?;
        entries.sort();
        entries.dedup();
    }
    Ok(index)
}

/// Every exact name under which a fallback may have recorded this member as its source.
fn source_identities(
    member: &EmittedSignature,
    source: &str,
    meter: &mut SelectionMeter<'_>,
) -> Result<BTreeSet<String>> {
    let mut source_names = BTreeSet::new();
    // Charge each source-identity node before its path/string clone and tree insertion.
    meter.visit().map_err(resource_error)?;
    source_names.insert(member.signature.member.to_py());
    meter.visit().map_err(resource_error)?;
    source_names.insert(member.bound_member.to_py());
    meter.visit().map_err(resource_error)?;
    source_names.insert(source.to_owned());
    if let Some(owner) = &member.declaring_class {
        meter.visit().map_err(resource_error)?;
        source_names.insert(format!(
            "{}.{}",
            owner.to_py(),
            member.signature.member.name().as_py()
        ));
    }
    Ok(source_names)
}

fn matching_fallbacks(
    member: &EmittedSignature,
    source: &str,
    fallback_index: &BTreeMap<String, Vec<IndexedFallback>>,
    meter: &mut SelectionMeter<'_>,
) -> Result<Vec<IndexedFallback>> {
    let source_names = source_identities(member, source, meter)?;

    let mut matches = BTreeSet::new();
    for name in source_names {
        // Each exact source identity is an independently bounded lookup.
        meter.visit().map_err(resource_error)?;
        if let Some(entries) = fallback_index.get(&name) {
            for entry in entries {
                meter.visit().map_err(resource_error)?;
                matches.insert(entry.clone());
            }
        }
    }
    meter.charge(matches.len()).map_err(resource_error)?;
    Ok(matches.into_iter().collect())
}

fn collect_local_targets(
    resolution: &Resolution,
    targets: &mut BTreeSet<String>,
    meter: &mut SelectionMeter<'_>,
) -> Result<()> {
    let mut pending = Vec::new();
    meter.charge(1).map_err(resource_error)?;
    pending.push(resolution);
    while let Some(resolution) = pending.pop() {
        meter.visit().map_err(resource_error)?;
        if let Some(reference) = &resolution.reference {
            if let ReferenceTarget::Local(path) = &reference.target {
                meter.charge(1).map_err(resource_error)?;
                targets.insert(path.to_py());
            }
        }
        // Charge queue capacity before pushing child references. This keeps deep original
        // resolutions iterative and bounds the temporary traversal stack itself.
        meter
            .charge(resolution.children.len())
            .map_err(resource_error)?;
        pending.extend(&resolution.children);
    }
    Ok(())
}

fn inconsistent(detail: &str) -> crate::PyBindgenError {
    crate::PyBindgenError::inconsistent_observation("precision", detail)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::emission::EmittedBindings;
    use crate::resource::ResourceKind;
    use crate::selection::ReferencedTypes;
    use crate::{Codegen, Config, GenerationBudget, PyBindgenError, SchemaIr};
    use serde_json::Value;

    fn config() -> Config {
        Config {
            generate_dependencies: false,
            generate_provenance: false,
            generate_preludes: false,
            deduplicate_inherited_members: false,
            ..Config::default()
        }
    }

    fn schema(fixture: &str) -> SchemaIr {
        serde_json::from_str(fixture).expect("selection fixture")
    }

    fn fixture(name: &str) -> SchemaIr {
        match name {
            "references" => schema(include_str!(
                "../../tests/fixtures/selection/references.json"
            )),
            "retention" => schema(include_str!(
                "../../tests/fixtures/selection/retention.json"
            )),
            _ => panic!("unknown selection fixture {name}"),
        }
    }

    fn budget(max_model_nodes: usize) -> GenerationBudget {
        GenerationBudget {
            max_model_nodes,
            ..GenerationBudget::default()
        }
    }

    fn selected(
        schema: SchemaIr,
        roots: &[&str],
        referenced: ReferencedTypes,
        config: Config,
    ) -> (EmittedBindings, SelectionPrecision) {
        let emitted = Codegen::new(config)
            .with_live_selection(roots, referenced)
            .expect("selection activation")
            .modules_from_ir(schema)
            .expect("IR registration")
            .generate_selected_fixture()
            .expect("selected emission");
        let source = emitted.selection.as_ref().expect("source selection");
        let precision = SelectionPrecision::from_selected(
            &emitted.decisions,
            source,
            &BudgetTracker::new(GenerationBudget::default()),
        )
        .expect("selection precision");
        (emitted, precision)
    }

    fn target_names(precision: &SelectionPrecision) -> BTreeSet<&str> {
        precision
            .fallbacks
            .iter()
            .map(|fallback| fallback.target.as_str())
            .collect()
    }

    #[test]
    fn aliases_and_inherited_locations_deduplicate_canonical_records() {
        let (_emitted, precision) = selected(
            fixture("references"),
            &["pkg.b.D", "pkg.b.B.bar", "pkg.exports.echo"],
            ReferencedTypes::Dynamic,
            config(),
        );
        let keys = precision
            .fallbacks
            .iter()
            .map(|fallback| {
                (
                    fallback.position.clone(),
                    fallback.target.clone(),
                    fallback.reason,
                )
            })
            .collect::<BTreeSet<_>>();
        assert_eq!(keys.len(), precision.fallbacks.len());
        assert_eq!(precision.affected_positions, 6);
        assert_eq!(precision.omitted_targets, 2);
        for symbol in ["pkg.a.A.foo", "pkg.b.B.bar", "pkg.exports.echo"] {
            assert_eq!(
                precision
                    .fallbacks
                    .iter()
                    .filter(|fallback| fallback.position.symbol() == symbol)
                    .count(),
                2,
                "inherited or aliased exposure duplicated {symbol}"
            );
        }
        assert_eq!(
            precision
                .fallbacks
                .iter()
                .filter(|fallback| {
                    fallback.position.symbol() == "pkg.exports.echo"
                        && fallback.target == "pkg.a.Item"
                })
                .count(),
            2
        );
        assert!(
            precision
                .fallbacks
                .iter()
                .all(|fallback| fallback.position.symbol() != "pkg.b.D.foo")
        );
        assert!(
            precision
                .fallbacks
                .iter()
                .any(|fallback| fallback.position.symbol() == "pkg.a.A.foo")
        );
        assert!(
            precision
                .fallbacks
                .iter()
                .any(|fallback| fallback.position.symbol() == "pkg.exports.echo")
        );
    }

    #[test]
    fn original_dictionary_and_set_children_are_explained_after_dynamic_erasure() {
        let (_emitted, precision) = selected(
            fixture("retention"),
            &["retention.echo_dict", "retention.echo_set"],
            ReferencedTypes::Dynamic,
            config(),
        );
        assert!(target_names(&precision).contains("retention.ItemA"));
        assert!(target_names(&precision).contains("retention.Key"));
        assert!(
            precision
                .fallbacks
                .iter()
                .any(
                    |fallback| fallback.position.symbol() == "retention.echo_dict"
                        && fallback.position.kind
                            == SelectionPositionKind::Parameter { ordinal: 0 }
                )
        );
        assert!(
            precision
                .fallbacks
                .iter()
                .any(
                    |fallback| fallback.position.symbol() == "retention.echo_dict"
                        && fallback.position.kind == SelectionPositionKind::Return
                )
        );
        assert!(
            precision
                .fallbacks
                .iter()
                .any(
                    |fallback| fallback.position.symbol() == "retention.echo_set"
                        && fallback.position.kind
                            == SelectionPositionKind::Parameter { ordinal: 0 }
                )
        );
    }

    /// The references fixture with a read-write property of an unselected type on `pkg.b.B`.
    fn fixture_with_property() -> SchemaIr {
        let mut value: Value = serde_json::from_str(include_str!(
            "../../tests/fixtures/selection/references.json"
        ))
        .expect("selection fixture");
        let class = value["modules"]
            .as_array_mut()
            .expect("modules")
            .iter_mut()
            .flat_map(|module| module["classes"].as_array_mut().expect("classes"))
            .find(|class| class["name"] == "pkg.b.B")
            .expect("class pkg.b.B");
        class["properties"] = serde_json::json!([
            {"name": "value", "py_type": "Item", "setter_type": "Item", "readonly": false}
        ]);
        serde_json::from_value(value).expect("selection fixture with a property")
    }

    #[test]
    fn property_getter_and_setter_positions_are_explained() {
        let (_emitted, precision) = selected(
            fixture_with_property(),
            &["pkg.b.B"],
            ReferencedTypes::Dynamic,
            config(),
        );
        let property_positions = precision
            .fallbacks
            .iter()
            .filter(|fallback| fallback.position.symbol_kind() == SymbolKind::Property)
            .map(|fallback| {
                (
                    fallback.position.symbol(),
                    fallback.position.kind(),
                    fallback.target(),
                )
            })
            .collect::<Vec<_>>();
        assert_eq!(
            property_positions,
            [
                ("pkg.b.B.value", SelectionPositionKind::Getter, "pkg.b.Item"),
                ("pkg.b.B.value", SelectionPositionKind::Setter, "pkg.b.Item"),
            ]
        );
    }

    #[test]
    fn a_target_omitted_at_two_positions_is_charged_once() {
        // `pkg.exports.echo` names the unselected `Item` in its parameter and its result: two
        // fallback records, one omitted target. Recording the target is charged once, so the
        // exact node cost is pinned; charging it per record would raise the minimum.
        let (emitted, precision) = selected(
            fixture("references"),
            &["pkg.exports.echo"],
            ReferencedTypes::Dynamic,
            config(),
        );
        assert_eq!(precision.fallbacks.len(), 2);
        assert_eq!(precision.omitted_targets, 1);
        let source = emitted.selection.as_ref().expect("source selection");
        let minimum = (0..4096)
            .find(|limit| {
                SelectionPrecision::from_selected(
                    &emitted.decisions,
                    source,
                    &BudgetTracker::new(budget(*limit)),
                )
                .is_ok()
            })
            .expect("precision node boundary");
        assert_eq!(minimum, 33);
    }

    #[test]
    fn omitted_and_disabled_reasons_are_distinct() {
        let (_emitted, omitted) = selected(
            fixture("references"),
            &["pkg.exports.echo"],
            ReferencedTypes::Dynamic,
            config(),
        );
        assert!(
            omitted
                .fallbacks
                .iter()
                .any(|fallback| fallback.reason == SelectionFallbackReason::NotSelected)
        );
        assert!(
            omitted
                .fallbacks
                .iter()
                .all(|fallback| fallback.reason != SelectionFallbackReason::Disabled)
        );

        let (_emitted, disabled) = selected(
            fixture("references"),
            &["pkg.exports.echo"],
            ReferencedTypes::Dynamic,
            Config {
                generate_classes: false,
                ..config()
            },
        );
        assert!(
            disabled
                .fallbacks
                .iter()
                .any(|fallback| fallback.reason == SelectionFallbackReason::Disabled)
        );
        assert!(
            disabled
                .fallbacks
                .iter()
                .all(|fallback| fallback.reason != SelectionFallbackReason::NotSelected)
        );
    }

    #[test]
    fn retained_by_another_root_and_include_have_no_fallbacks() {
        let (_emitted, retained) = selected(
            fixture("references"),
            &["pkg.exports.echo", "pkg.a.Item"],
            ReferencedTypes::Dynamic,
            config(),
        );
        assert_eq!(retained.affected_positions, 0);
        assert_eq!(retained.omitted_targets, 0);
        assert_eq!((retained.fallbacks).len(), 0);

        let (_emitted, included) = selected(
            fixture("references"),
            &["pkg.exports.echo"],
            ReferencedTypes::Include,
            config(),
        );
        assert_eq!(included.affected_positions, 0);
        assert_eq!(included.omitted_targets, 0);
        assert_eq!((included.fallbacks).len(), 0);
    }

    #[test]
    fn serialization_has_stable_canonical_position_and_reason_codes() {
        let (_emitted, precision) = selected(
            fixture("references"),
            &["pkg.exports.echo"],
            ReferencedTypes::Dynamic,
            config(),
        );
        let value = serde_json::to_value(&precision).expect("precision serialization");
        assert_eq!(value["affected_positions"], precision.affected_positions);
        let fallback = value["fallbacks"]
            .as_array()
            .expect("fallback array")
            .first()
            .expect("fallback record");
        assert_eq!(fallback["position"]["symbol_kind"], "function");
        assert_eq!(fallback["position"]["kind"]["kind"], "parameter");
        assert_eq!(fallback["reason"], "not_selected");
        assert!(matches!(value, Value::Object(_)));
    }

    #[test]
    fn exact_model_node_boundary_is_inclusive_and_zero_rejects_work() {
        let (emitted, _precision) = selected(
            fixture("references"),
            &["pkg.exports.echo"],
            ReferencedTypes::Dynamic,
            config(),
        );
        let source = emitted.selection.as_ref().expect("source selection");
        let minimum = (0..4096)
            .find(|limit| {
                SelectionPrecision::from_selected(
                    &emitted.decisions,
                    source,
                    &BudgetTracker::new(budget(*limit)),
                )
                .is_ok()
            })
            .expect("precision node boundary");
        assert!(minimum > 0);

        SelectionPrecision::from_selected(
            &emitted.decisions,
            source,
            &BudgetTracker::new(budget(minimum)),
        )
        .expect("inclusive exact boundary");

        let error = SelectionPrecision::from_selected(
            &emitted.decisions,
            source,
            &BudgetTracker::new(budget(0)),
        )
        .expect_err("zero node budget must reject precision work");
        assert!(matches!(
            error,
            PyBindgenError::ResourceLimitExceeded(limit)
                if limit.kind == ResourceKind::ModelNodes && limit.phase == ResourcePhase::Emission
        ));

        let error = SelectionPrecision::from_selected(
            &emitted.decisions,
            source,
            &BudgetTracker::new(budget(minimum - 1)),
        )
        .expect_err("below exact node boundary must reject precision work");
        assert!(matches!(
            error,
            PyBindgenError::ResourceLimitExceeded(limit)
                if limit.kind == ResourceKind::ModelNodes && limit.phase == ResourcePhase::Emission
        ));
    }
}
