//! Precision policy over canonical positions from the selected emission.

use super::{AnalyzedArtifact, GenerationAnalysis, Reason};
use crate::resource::{BudgetTracker, ResourceKind, ResourcePhase};
use crate::{GeneratedArtifactFailure, GenerationReport, PyBindgenError, Result};
use std::collections::BTreeMap;
use std::fmt::{Display, Formatter};
use std::sync::Arc;
use std::{error, fmt, result};

/// Validated selection and inclusive limit for an opt-in precision operation.
#[derive(Debug, Clone, PartialEq, Eq)]
#[must_use]
pub struct PrecisionPolicy {
    maximum: usize,
    reasons: Vec<Reason>,
    default_reasons: bool,
    symbols: Vec<String>,
}

impl PrecisionPolicy {
    /// Allow at most this many positions bearing any selected reason.
    /// Initially select every fallback reason, excluding intentional `Any`.
    pub fn new(maximum: usize) -> Self {
        Self {
            maximum,
            reasons: Self::default_reasons(),
            default_reasons: true,
            symbols: Vec::new(),
        }
    }

    fn default_reasons() -> Vec<Reason> {
        let mut reasons = vec![
            Reason::MissingAnnotation,
            Reason::UnreadableAnnotation,
            Reason::UninspectedAnnotation,
            Reason::UntrustedAnnotation,
            Reason::InvalidAnnotation,
            Reason::MissingTypeInformation,
            Reason::DynamicAnnotation,
            Reason::UnresolvedReference,
            Reason::KnownTypeUnavailable,
            Reason::TypeVariable,
            Reason::NonRuntimeProtocol,
            Reason::UnsupportedUnion,
            Reason::NoneDynamic,
            Reason::UnsupportedBuiltin,
            Reason::AsyncHandle,
            Reason::DictionaryUnhashableKey,
            Reason::DictionaryDynamicValue,
            Reason::SetElementErased,
            Reason::FrozenSetElementErased,
            Reason::TupleElementsErased,
            Reason::CollectionWrapperUnavailable,
            Reason::NumpyUntyped,
            Reason::LocalArgumentsErased,
            Reason::CallableSignatureErased,
            Reason::IpAddressWidened,
            Reason::LiteralUnionAmbiguous,
            Reason::LiteralUnionLimit,
            Reason::LiteralUnionUnsupported,
        ];
        reasons.sort_by_key(|reason| reason.code());
        reasons
    }

    /// Replace the nonempty reason set. Intentional `Any` may be selected explicitly;
    /// direct mappings and structural results are not precision reasons.
    ///
    /// # Errors
    ///
    /// Returns an error if the set is empty or contains a reason that is not a fallback or
    /// `explicit_any` reason.
    pub fn with_reasons(
        mut self,
        reasons: impl IntoIterator<Item = Reason>,
    ) -> result::Result<Self, PrecisionConfigError> {
        let mut reasons: Vec<_> = reasons.into_iter().collect();
        if reasons.is_empty()
            || reasons
                .iter()
                .any(|reason| !reason.is_fallback() && *reason != Reason::ExplicitAny)
        {
            return Err(PrecisionConfigError::new(
                "select at least one fallback or explicit_any reason",
            ));
        }
        reasons.sort_by_key(|reason| reason.code());
        reasons.dedup();
        self.reasons = reasons;
        self.default_reasons = false;
        Ok(self)
    }

    pub(crate) fn resolve_for_options(
        mut self,
        options: &crate::GenerationOptions,
    ) -> result::Result<Self, PrecisionConfigError> {
        let literal_union_reasons = [
            Reason::LiteralUnionAmbiguous,
            Reason::LiteralUnionLimit,
            Reason::LiteralUnionUnsupported,
        ];
        if self.default_reasons {
            self.reasons = Self::default_reasons();
            if !options.literal_unions() {
                self.reasons
                    .retain(|reason| !literal_union_reasons.contains(reason));
            }
        } else if !options.literal_unions() {
            if let Some(reason) = self
                .reasons
                .iter()
                .find(|reason| literal_union_reasons.contains(reason))
            {
                return Err(PrecisionConfigError::new(format!(
                    "{} precision reason requires literal-union mappings to be enabled",
                    reason.code()
                )));
            }
        }
        Ok(self)
    }

    /// Replace the nonempty filter set: exact canonical member paths, `prefix.*`
    /// descendants, or `*`. Every explicit filter must match an emitted source symbol.
    /// Rust names and bound/re-export aliases are not canonical source identities.
    ///
    /// # Errors
    ///
    /// Returns an error if the filter set is empty or contains an invalid filter.
    pub fn with_symbols<I, S>(mut self, symbols: I) -> result::Result<Self, PrecisionConfigError>
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        let mut symbols: Vec<String> = symbols.into_iter().map(Into::into).collect();
        if symbols.is_empty() {
            return Err(PrecisionConfigError::new(
                "an explicit symbol filter list cannot be empty",
            ));
        }
        for symbol in &symbols {
            if symbol == "*" {
                continue;
            }
            let literal = symbol.strip_suffix(".*").unwrap_or(symbol);
            if literal.split('.').any(str::is_empty)
                || literal.chars().any(|value| {
                    value.is_control()
                        || value.is_whitespace()
                        || matches!(value, '*' | '?' | '[' | ']' | '\\')
                })
            {
                return Err(PrecisionConfigError::new(format!(
                    "invalid canonical symbol filter: {symbol:?}"
                )));
            }
        }
        symbols.sort();
        symbols.dedup();
        self.symbols = symbols;
        Ok(self)
    }

    /// Inclusive maximum; zero requires no positions with selected reasons.
    #[must_use]
    pub const fn maximum(&self) -> usize {
        self.maximum
    }
    /// Selected reasons, sorted by stable code and deduplicated.
    #[must_use]
    pub fn reasons(&self) -> &[Reason] {
        &self.reasons
    }
    /// Sorted explicit patterns; empty means the implicit unfiltered scope.
    #[must_use]
    pub fn symbols(&self) -> &[String] {
        &self.symbols
    }

    pub(crate) fn identity(&self) -> PrecisionIdentity<'_> {
        PrecisionIdentity {
            maximum: self.maximum,
            reasons: self.reasons.iter().map(|reason| reason.code()).collect(),
            symbols: &self.symbols,
        }
    }
}

#[derive(serde::Serialize)]
pub(crate) struct PrecisionIdentity<'a> {
    maximum: usize,
    reasons: Vec<&'static str>,
    symbols: &'a [String],
}

/// Invalid policy input, before generation or Python acquisition.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("Invalid precision policy: {message}")]
pub struct PrecisionConfigError {
    message: String,
}

impl PrecisionConfigError {
    fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }
    /// Stable machine-readable configuration failure code.
    #[must_use]
    pub const fn code(&self) -> &'static str {
        "invalid_precision_policy"
    }
}

/// Counts of canonical positions in the selected explanation scope.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrecisionAssessment {
    policy: Arc<PrecisionPolicy>,
    positions: usize,
    fallback_positions: usize,
    explicit_any_positions: usize,
    matching_positions: usize,
}

impl PrecisionAssessment {
    /// The validated policy used by this operation.
    #[must_use = "the policy states which positions this assessment checked"]
    pub fn policy(&self) -> &PrecisionPolicy {
        &self.policy
    }
    /// Canonical positions in the explanation scope.
    #[must_use]
    pub const fn positions(&self) -> usize {
        self.positions
    }
    /// Positions bearing any actual fallback, independent of selected reasons.
    #[must_use]
    pub const fn fallback_positions(&self) -> usize {
        self.fallback_positions
    }
    /// Positions with distinguishable intentional Any in an emitted direction.
    /// This category may overlap fallback positions containing other components.
    #[must_use]
    pub const fn explicit_any_positions(&self) -> usize {
        self.explicit_any_positions
    }
    /// Positions bearing at least one policy-selected reason in an emitted direction.
    #[must_use]
    pub const fn matching_positions(&self) -> usize {
        self.matching_positions
    }

    pub(crate) fn evaluate(
        analysis: &GenerationAnalysis,
        policy: Arc<PrecisionPolicy>,
        budget: &BudgetTracker,
    ) -> Result<Self> {
        let mut work = WorkMeter { budget, visits: 0 };
        work.checkpoint()?;
        let mut assessment = Self {
            policy,
            positions: analysis.positions().len(),
            fallback_positions: 0,
            explicit_any_positions: 0,
            matching_positions: 0,
        };
        for position in analysis.positions() {
            let (mut fallback, mut explicit_any, mut matching) = (false, false, false);
            for mapping in position.mappings() {
                for component in mapping.components() {
                    work.visit()?;
                    for reason in component.reasons(mapping.direction()) {
                        fallback |= reason.is_fallback();
                        explicit_any |= *reason == Reason::ExplicitAny;
                        matching |= assessment.policy.reasons.contains(reason);
                    }
                }
            }
            assessment.fallback_positions += usize::from(fallback);
            assessment.explicit_any_positions += usize::from(explicit_any);
            assessment.matching_positions += usize::from(matching);
        }
        work.checkpoint()?;
        Ok(assessment)
    }
}

/// An analyzed artifact whose selected canonical positions satisfy its policy.
#[derive(Debug, Clone)]
#[must_use]
pub struct PrecisionArtifact {
    analyzed: AnalyzedArtifact,
    assessment: PrecisionAssessment,
}

impl PrecisionArtifact {
    pub(crate) const fn new(analyzed: AnalyzedArtifact, assessment: PrecisionAssessment) -> Self {
        Self {
            analyzed,
            assessment,
        }
    }
    /// Canonical Rust, ordinary report, and scoped explanations.
    #[must_use]
    pub const fn analyzed(&self) -> &AnalyzedArtifact {
        &self.analyzed
    }
    /// Canonical counts and the policy that was satisfied.
    #[must_use]
    pub const fn assessment(&self) -> &PrecisionAssessment {
        &self.assessment
    }
    /// Take ownership without rerunning generation or precision assessment.
    #[must_use]
    pub fn into_parts(self) -> (AnalyzedArtifact, PrecisionAssessment) {
        (self.analyzed, self.assessment)
    }
}

/// Typed failure boundary for the additive precision operation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum PrecisionFailureKind {
    /// The underlying binding generation operation failed.
    Generation,
    /// The precision policy has invalid feature-dependent configuration.
    InvalidPolicy,
    /// No emitted canonical source symbols matched the selected filters.
    EmptySelection,
    /// The selected positions exceeded the configured precision maximum.
    LimitExceeded,
}

impl PrecisionFailureKind {
    /// Stable machine-readable failure code.
    #[must_use]
    pub const fn code(self) -> &'static str {
        match self {
            Self::Generation => "generation_failed",
            Self::InvalidPolicy => "invalid_precision_policy",
            Self::EmptySelection => "precision_empty_selection",
            Self::LimitExceeded => "precision_limit_exceeded",
        }
    }
}

/// Generation failure or rejected precision, without a publishable artifact.
#[derive(Debug)]
#[must_use]
pub struct PrecisionFailure {
    inner: FailureData,
}

#[derive(Debug)]
enum FailureData {
    Generation(GeneratedArtifactFailure),
    Configuration(Box<ConfigurationFailure>),
    Policy(Box<PolicyFailure>),
}

#[derive(Debug)]
struct ConfigurationFailure {
    error: PrecisionConfigError,
    report: GenerationReport,
}

#[derive(Debug)]
struct PolicyFailure {
    kind: PrecisionFailureKind,
    report: GenerationReport,
    analysis: GenerationAnalysis,
    assessment: PrecisionAssessment,
    unmatched: Vec<String>,
}

impl PrecisionFailure {
    pub(crate) const fn generation(failure: GeneratedArtifactFailure) -> Self {
        Self {
            inner: FailureData::Generation(failure),
        }
    }
    pub(crate) fn invalid_policy(error: PrecisionConfigError) -> Self {
        Self {
            inner: FailureData::Configuration(Box::new(ConfigurationFailure {
                error,
                report: GenerationReport::empty(),
            })),
        }
    }
    pub(crate) fn policy(
        kind: PrecisionFailureKind,
        report: GenerationReport,
        analysis: GenerationAnalysis,
        assessment: PrecisionAssessment,
        unmatched: Vec<String>,
    ) -> Self {
        Self {
            inner: FailureData::Policy(Box::new(PolicyFailure {
                kind,
                report,
                analysis,
                assessment,
                unmatched,
            })),
        }
    }
    /// Typed cause, separate from discovery completeness.
    pub fn kind(&self) -> PrecisionFailureKind {
        match &self.inner {
            FailureData::Generation(_) => PrecisionFailureKind::Generation,
            FailureData::Configuration(_) => PrecisionFailureKind::InvalidPolicy,
            FailureData::Policy(value) => value.kind,
        }
    }
    /// Stable machine-readable failure code.
    pub fn code(&self) -> &'static str {
        self.kind().code()
    }
    /// Available generation report; policy rejection preserves discovery completeness.
    pub fn report(&self) -> &GenerationReport {
        match &self.inner {
            FailureData::Generation(value) => value.report(),
            FailureData::Configuration(value) => &value.report,
            FailureData::Policy(value) => &value.report,
        }
    }
    /// The existing typed error for a failure before precision rejection.
    pub fn generation_error(&self) -> Option<&PyBindgenError> {
        match &self.inner {
            FailureData::Generation(value) => Some(value.error()),
            FailureData::Configuration(_) | FailureData::Policy(_) => None,
        }
    }
    /// Invalid feature-dependent policy configuration, when rejected before generation.
    pub fn configuration_error(&self) -> Option<&PrecisionConfigError> {
        match &self.inner {
            FailureData::Configuration(value) => Some(&value.error),
            FailureData::Generation(_) | FailureData::Policy(_) => None,
        }
    }
    /// Scoped explanations when generation succeeded but precision was rejected.
    pub fn analysis(&self) -> Option<&GenerationAnalysis> {
        match &self.inner {
            FailureData::Generation(_) | FailureData::Configuration(_) => None,
            FailureData::Policy(value) => Some(&value.analysis),
        }
    }
    /// Counts computed before a policy rejection.
    pub fn assessment(&self) -> Option<&PrecisionAssessment> {
        match &self.inner {
            FailureData::Generation(_) | FailureData::Configuration(_) => None,
            FailureData::Policy(value) => Some(&value.assessment),
        }
    }
    /// Sorted explicit filters matching no emitted canonical source symbol.
    pub fn unmatched_symbols(&self) -> &[String] {
        match &self.inner {
            FailureData::Generation(_) | FailureData::Configuration(_) => &[],
            FailureData::Policy(value) => &value.unmatched,
        }
    }
}

impl Display for PrecisionFailure {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        match &self.inner {
            FailureData::Generation(value) => value.fmt(formatter),
            FailureData::Configuration(value) => value.error.fmt(formatter),
            FailureData::Policy(value) if value.kind == PrecisionFailureKind::EmptySelection => {
                write!(
                    formatter,
                    "precision symbol filters matched no emitted canonical symbol: {}",
                    value.unmatched.join(", ")
                )
            }
            FailureData::Policy(value) => write!(
                formatter,
                "precision limit exceeded: {} matching positions; maximum {}",
                value.assessment.matching_positions, value.assessment.policy.maximum
            ),
        }
    }
}

impl error::Error for PrecisionFailure {
    fn source(&self) -> Option<&(dyn error::Error + 'static)> {
        match &self.inner {
            FailureData::Generation(value) => Some(value.error()),
            FailureData::Configuration(value) => Some(&value.error),
            FailureData::Policy(_) => None,
        }
    }
}

struct WorkMeter<'a> {
    budget: &'a BudgetTracker,
    visits: usize,
}
impl WorkMeter<'_> {
    fn checkpoint(&self) -> Result<()> {
        self.budget.checkpoint_wall(ResourcePhase::Emission)?;
        self.budget
            .checkpoint_peak_rss_delta(ResourcePhase::Emission)
    }
    fn visit(&mut self) -> Result<()> {
        self.visits += 1;
        if self.visits == 128 {
            self.visits = 0;
            self.checkpoint()?;
        }
        Ok(())
    }
}

pub(crate) struct SymbolSelection<'a> {
    policy: Option<&'a PrecisionPolicy>,
    patterns: SymbolPatterns<'a>,
    matched: Vec<bool>,
    work: WorkMeter<'a>,
}

/// Pattern indexes by form; each pattern is distinct, so each key names one policy index.
#[derive(Default)]
struct SymbolPatterns<'a> {
    every: Option<usize>,
    exact: BTreeMap<&'a str, usize>,
    descendants: BTreeMap<&'a str, usize>,
}

impl<'a> SymbolSelection<'a> {
    pub(crate) fn new(
        policy: Option<&'a PrecisionPolicy>,
        budget: &'a BudgetTracker,
    ) -> Result<Self> {
        let mut work = WorkMeter { budget, visits: 0 };
        let count = policy.map_or(0, |policy| policy.symbols.len());
        let mut patterns = SymbolPatterns::default();
        if let Some(policy) = policy {
            work.checkpoint()?;
            budget.check_whole_resource(
                ResourceKind::ModelNodes,
                ResourcePhase::Emission,
                count as u128,
            )?;
            for (index, pattern) in policy.symbols.iter().enumerate() {
                work.visit()?;
                if pattern == "*" {
                    patterns.every = Some(index);
                } else if let Some(prefix) = pattern.strip_suffix(".*") {
                    patterns.descendants.insert(prefix, index);
                } else {
                    patterns.exact.insert(pattern, index);
                }
            }
        }
        Ok(Self {
            policy,
            patterns,
            matched: vec![false; count],
            work,
        })
    }
    /// Probes the symbol itself and each dotted ancestor, never the whole pattern list.
    pub(crate) fn matches(&mut self, symbol: &str) -> Result<bool> {
        let Some(policy) = self.policy else {
            return Ok(true);
        };
        self.work.visit()?;
        if policy.symbols.is_empty() {
            return Ok(true);
        }
        let SymbolPatterns {
            every,
            exact,
            descendants,
        } = &self.patterns;
        let mut hits = Vec::from_iter(*every);
        hits.extend(probe(&mut self.work, exact, symbol)?);
        for (dot, _) in symbol.match_indices('.') {
            hits.extend(probe(&mut self.work, descendants, &symbol[..dot])?);
        }
        for &index in &hits {
            self.matched[index] = true;
        }
        Ok(!hits.is_empty())
    }
    pub(crate) fn finish(mut self) -> Result<Vec<String>> {
        let Some(policy) = self.policy else {
            return Ok(Vec::new());
        };
        let mut unmatched = Vec::new();
        for (pattern, matched) in policy.symbols.iter().zip(self.matched) {
            self.work.visit()?;
            if !matched {
                unmatched.push(pattern.clone());
            }
        }
        self.work.checkpoint()?;
        Ok(unmatched)
    }
}

fn probe(
    work: &mut WorkMeter<'_>,
    index: &BTreeMap<&str, usize>,
    key: &str,
) -> Result<Option<usize>> {
    work.visit()?;
    #[cfg(test)]
    tests::PATTERN_PROBES.with(|probes| probes.set(probes.get() + 1));
    Ok(index.get(key).copied())
}

#[cfg(test)]
mod tests {
    use super::{PrecisionPolicy, SymbolSelection};
    use crate::GenerationBudget;
    use crate::resource::BudgetTracker;
    use std::cell::Cell;

    thread_local! {
        pub(super) static PATTERN_PROBES: Cell<u64> = const { Cell::new(0) };
    }

    /// The former selection: every symbol compared against every pattern.
    fn scanned(policy: &PrecisionPolicy, symbols: &[String]) -> (Vec<bool>, Vec<String>, u64) {
        let mut matched = vec![false; policy.symbols.len()];
        let mut probes = 0;
        let selected = symbols
            .iter()
            .map(|symbol| {
                let mut selected = false;
                for (index, pattern) in policy.symbols.iter().enumerate() {
                    probes += 1;
                    let matches = if pattern == "*" {
                        true
                    } else if let Some(prefix) = pattern.strip_suffix(".*") {
                        symbol
                            .strip_prefix(prefix)
                            .is_some_and(|suffix| suffix.starts_with('.'))
                    } else {
                        pattern == symbol
                    };
                    matched[index] |= matches;
                    selected |= matches;
                }
                selected
            })
            .collect();
        let unmatched = policy
            .symbols
            .iter()
            .zip(matched)
            .filter(|(_, matched)| !matched)
            .map(|(pattern, _)| pattern.clone())
            .collect();
        (selected, unmatched, probes)
    }

    fn indexed(policy: &PrecisionPolicy, symbols: &[String]) -> (Vec<bool>, Vec<String>, u64) {
        let budget = BudgetTracker::new(GenerationBudget::default());
        let mut selection = SymbolSelection::new(Some(policy), &budget).unwrap();
        PATTERN_PROBES.with(|probes| probes.set(0));
        let selected = symbols
            .iter()
            .map(|symbol| selection.matches(symbol).unwrap())
            .collect();
        let probes = PATTERN_PROBES.with(Cell::get);
        (selected, selection.finish().unwrap(), probes)
    }

    fn policy(patterns: &[&str]) -> PrecisionPolicy {
        PrecisionPolicy::new(0)
            .with_symbols(patterns.iter().copied())
            .unwrap()
    }

    #[test]
    fn symbol_filters_probe_the_symbol_and_its_ancestors_instead_of_every_pattern() {
        let counts = [64, 128].map(|count| {
            let patterns: Vec<String> = (0..count)
                .flat_map(|index| [format!("pkg.m{index}.f"), format!("pkg.d{index}.*")])
                .collect();
            let policy = PrecisionPolicy::new(0).with_symbols(patterns).unwrap();
            let symbols: Vec<String> = (0..count)
                .flat_map(|index| {
                    [
                        format!("pkg.m{index}.f"),
                        format!("pkg.d{index}.x.y"),
                        format!("pkg.miss{index}"),
                    ]
                })
                .collect();
            let (selected, unmatched, scanned_probes) = scanned(&policy, &symbols);
            let (indexed_selected, indexed_unmatched, indexed_probes) = indexed(&policy, &symbols);
            assert_eq!(indexed_selected, selected);
            assert_eq!(indexed_unmatched, unmatched);
            assert_eq!(unmatched, Vec::<String>::new());
            (scanned_probes, indexed_probes)
        });
        // The scan grows with symbols times patterns; probes grow with symbols times depth.
        assert_eq!(counts, [(6 * 64 * 64, 9 * 64), (6 * 128 * 128, 9 * 128)]);
    }

    #[test]
    fn indexed_filters_keep_exact_descendant_and_global_semantics() {
        let symbols = [
            "pkg.a",
            "pkg.abc",
            "pkg.a.x",
            "pkg.ab.c.d",
            "other",
            "pkg.b.",
        ]
        .map(String::from);
        for patterns in [
            &["pkg.a", "pkg.a.*", "pkg.ab.*", "pkg.b", "pkg.b.*", "pkg.zz"][..],
            &["*", "pkg.abc", "pkg.c.*"],
            &["pkg.*"],
        ] {
            let policy = policy(patterns);
            let (selected, unmatched, _) = scanned(&policy, &symbols);
            let (indexed_selected, indexed_unmatched, _) = indexed(&policy, &symbols);
            assert_eq!(indexed_selected, selected, "{patterns:?}");
            assert_eq!(indexed_unmatched, unmatched, "{patterns:?}");
        }
        let (selected, unmatched, _) = indexed(
            &policy(&["pkg.a", "pkg.a.*", "pkg.ab.*", "pkg.b", "pkg.zz"]),
            &symbols,
        );
        assert_eq!(selected, [true, false, true, true, false, false]);
        assert_eq!(unmatched, ["pkg.b", "pkg.zz"]);
    }
}
