//! Versioned semantic projection of one selected, finalized emission.
//!
//! This module is deliberately downstream of token generation.  It never resolves a Python
//! annotation, rebuilds a namespace, or uses formatted Rust as an input to lowering.  Source
//! identity and Python calling facts come from the acquired graph/annotation table; the Rust
//! surface comes from the already-finalized token AST.  The latter is a contract collector only:
//! method bodies are discarded, except that public constant expressions are retained as values.

use crate::{
    Config,
    annotation::{CallableKind, CallableObservations},
    emission::{EmissionDecisions, EmittedBindings},
    normalized::NormalizedGraph,
    planning::Path,
    resource::{BudgetTracker, ResourcePhase},
    selection::{
        Cause, Extent, FallbackReason, ReferencedTypes, Request,
        enum_facts::EnumSourceFacts,
        meter::SelectionMeter,
        precision::SelectionPrecision,
        source::{CallableKind as SourceCallableKind, DeclarationKind, SourceSelection},
    },
    syntax::{self, PyEnum},
};
use quote::ToTokens;
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};

mod encoding;

/// Independent bound for the deterministic wire encoding.  The ordinary artifact budget is
/// intentionally not reused as the manifest's byte cap: semantic qualification has its own
/// derived-resource boundary while sharing the operation's wall/RSS tracker.
const MAX_MANIFEST_BYTES: usize = 64 * 1024 * 1024;
const CHECKPOINT_BYTES: usize = 64 * 1024;

/// The private result attached to the winning selected emission.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct SemanticManifest {
    pub(crate) generator_version: &'static str,
    pub(crate) requested: SelectionProfile,
    pub(crate) selected_model: String,
    pub(crate) effective_features: Vec<String>,
    pub(crate) acquisition: AcquisitionCompleteness,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) producer: Option<super::ProducerAssessment>,
    pub(crate) source: SourceIdentity,
    pub(crate) operation_id: Option<String>,
    pub(crate) rust: RustArtifactIdentity,
    pub(crate) interfaces: Vec<RustInterface>,
    pub(crate) wrappers: Vec<WrapperSurface>,
    pub(crate) enums: Vec<EnumSurface>,
    pub(crate) properties: Vec<PropertySurface>,
    pub(crate) callables: Vec<PythonCallable>,
    pub(crate) builders: Vec<BuilderSurface>,
    pub(crate) exports: Vec<ExportSurface>,
    pub(crate) aliases: Vec<TypeAliasSurface>,
    pub(crate) selection: SelectionSurface,
    /// Precision is owned by the separate selection precision module. It remains typed inside
    /// this private artifact so its finite reason vocabulary cannot grow an unmetered JSON hole.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) precision: Option<SelectionPrecision>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct SelectionProfile {
    pub(crate) roots: Vec<String>,
    pub(crate) referenced_types: String,
    pub(crate) config: Config,
    pub(crate) call_builders: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) type_families: Option<BTreeMap<&'static str, u32>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct AcquisitionCompleteness {
    pub(crate) complete: bool,
    pub(crate) source_kind: String,
    pub(crate) provenance: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct SourceIdentity {
    pub(crate) input_hashes: Vec<SourceInputHash>,
    pub(crate) transport_sha256: Option<String>,
    pub(crate) transport_bytes: Option<usize>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct SourceInputHash {
    pub(crate) path: String,
    pub(crate) hash: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct RustArtifactIdentity {
    pub(crate) sha256: String,
    pub(crate) bytes: usize,
}

/// One actual Rust declaration or implementation member.  `signature` deliberately excludes
/// bodies.  `docs` is kept separately so documentation changes are visible without contaminating
/// the callable signature contract.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct RustInterface {
    pub(crate) path: String,
    pub(crate) kind: String,
    pub(crate) visibility: String,
    pub(crate) signature: Option<String>,
    pub(crate) docs: Vec<String>,
    pub(crate) exposure: Vec<String>,
    pub(crate) fields: Vec<RustField>,
    pub(crate) tuple_shape: Option<String>,
    pub(crate) value: Option<String>,
    pub(crate) variants: Vec<RustVariant>,
    pub(crate) derives: Vec<String>,
    pub(crate) repr: Option<String>,
    pub(crate) impl_self: Option<String>,
    pub(crate) impl_trait: Option<String>,
    pub(crate) supertraits: Vec<String>,
    pub(crate) target: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct RustField {
    pub(crate) name: Option<String>,
    pub(crate) visibility: String,
    pub(crate) ty: String,
    pub(crate) docs: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct RustVariant {
    pub(crate) name: String,
    pub(crate) discriminant: Option<String>,
    pub(crate) fields: Vec<RustField>,
    pub(crate) tuple_shape: Option<String>,
    pub(crate) docs: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct WrapperSurface {
    pub(crate) python_path: String,
    pub(crate) rust_path: Option<String>,
    pub(crate) direct_bases: Vec<String>,
    pub(crate) ancestors: Vec<String>,
    pub(crate) hierarchy_complete: Option<bool>,
    pub(crate) actual_supertraits: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct EnumSurface {
    pub(crate) python_path: String,
    pub(crate) rust_path: Option<String>,
    pub(crate) kind: String,
    pub(crate) string_backed: Option<bool>,
    pub(crate) variants: Vec<EnumVariantSurface>,
    pub(crate) aliases: Vec<EnumAliasSurface>,
    pub(crate) value_semantics: String,
    pub(crate) repr: Option<String>,
    pub(crate) ordered: bool,
    pub(crate) source: Option<EnumSourceFacts>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct EnumVariantSurface {
    pub(crate) python_name: String,
    pub(crate) rust_name: String,
    pub(crate) value_repr: String,
    pub(crate) discriminant: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct EnumAliasSurface {
    pub(crate) python_name: String,
    pub(crate) rust_name: String,
    pub(crate) target_python_name: String,
    pub(crate) target_rust_name: String,
    pub(crate) value_repr: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct PropertySurface {
    pub(crate) python_path: String,
    pub(crate) getters: Vec<String>,
    pub(crate) setters: Vec<String>,
    pub(crate) mutable: bool,
    pub(crate) exposures: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct PythonCallable {
    pub(crate) python_path: String,
    pub(crate) kind: String,
    pub(crate) signature_readable: Option<bool>,
    pub(crate) parameters: Vec<PythonParameter>,
    pub(crate) rust_paths: Vec<String>,
    pub(crate) source_member: Option<String>,
    pub(crate) exposures: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct PythonParameter {
    pub(crate) ordinal: usize,
    pub(crate) original_ordinal: Option<usize>,
    pub(crate) python_name: String,
    pub(crate) rust_name: Option<String>,
    pub(crate) kind: String,
    pub(crate) has_default: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct BuilderSurface {
    pub(crate) rust_type: String,
    pub(crate) path: String,
    pub(crate) visibility: String,
    pub(crate) entry_functions: Vec<String>,
    pub(crate) setters: Vec<String>,
    pub(crate) call: Option<String>,
    pub(crate) exposures: Vec<String>,
    pub(crate) python_path: String,
    pub(crate) source_member: String,
    pub(crate) class: Option<String>,
    pub(crate) dispatcher: String,
    pub(crate) parameters: Vec<BuilderParameter>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct BuilderParameter {
    pub(crate) python_name: String,
    pub(crate) kind: String,
    pub(crate) has_default: bool,
    pub(crate) required: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct ExportSurface {
    pub(crate) origin: String,
    pub(crate) target: String,
    pub(crate) kind: String,
    pub(crate) rust_path: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct TypeAliasSurface {
    pub(crate) python_path: Option<String>,
    pub(crate) path: String,
    pub(crate) visibility: String,
    pub(crate) target: String,
    pub(crate) docs: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct SelectionSurface {
    pub(crate) retained: Vec<RetainedSymbol>,
    pub(crate) causes: Vec<SelectionCause>,
    pub(crate) fallbacks: Vec<SelectionFallback>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct RetainedSymbol {
    pub(crate) symbol: String,
    pub(crate) extent: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct SelectionCause {
    pub(crate) symbol: String,
    pub(crate) extent: String,
    pub(crate) cause: String,
    pub(crate) from: Option<String>,
    pub(crate) from_extent: Option<String>,
    pub(crate) edge: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct SelectionFallback {
    pub(crate) source: String,
    pub(crate) target: String,
    pub(crate) reason: String,
}

impl SemanticManifest {
    /// Construct the manifest for one already selected and emitted candidate.
    ///
    /// The caller must invoke this only after adaptive winner selection.  `EmittedBindings`
    /// carries the source selection and the exact final decisions from that candidate; no
    /// candidate-local state is inferred from the other adaptive model.
    pub(crate) fn from_selected(
        emitted: &EmittedBindings,
        request: &Request,
        config: &Config,
        graph: &NormalizedGraph,
        enum_sources: &[EnumSourceFacts],
        policy: &crate::emission::EmissionPolicy,
        budget: &BudgetTracker,
    ) -> crate::Result<Self> {
        let mut meter = ManifestMeter::new(budget);
        meter.checkpoint()?;
        let result = (|| {
            let call_builders = policy.generation_options().call_builders();
            let mut type_families = policy.generation_options().type_families();
            for _ in &type_families {
                meter.node()?;
            }
            let has_type_families = !type_families.is_empty();
            let producer = if let Some(producer) = policy.semantic_producer() {
                meter.charge(5)?;
                Some(producer.clone())
            } else {
                None
            };
            let selection = emitted.selection.as_ref().ok_or_else(|| {
                crate::PyBindgenError::CodegenError(
                    "semantic manifest requires selected source facts".to_owned(),
                )
            })?;

            // Parsing the finalized token tree materializes a second representation. Count the
            // complete token/group shape first so that parse2 has a cooperative model-node bound.
            preflight_tokens(&emitted.generated.tokens, &mut meter)?;
            let ast = syn::parse2::<syn::File>(emitted.generated.tokens.clone())?;
            let mut ast_items = Vec::new();
            collect_items(&ast.items, &[], &mut ast_items, &mut meter)?;
            ast_items.sort_by(|left, right| {
                left.path
                    .cmp(&right.path)
                    .then(left.kind.cmp(&right.kind))
                    .then(left.signature.cmp(&right.signature))
            });

            let rust = rust_identity(emitted.artifact.bytes(), budget)?;
            let roots = sorted_unique(request.roots.iter(), &mut meter)?;
            meter.charge(config.enum_raw_fallback_paths.len())?;
            meter.charge(config.blocklist_names.len())?;
            meter.node()?;
            let mut config_copy = config.clone();
            config_copy.enum_raw_fallback_paths.sort();
            config_copy.enum_raw_fallback_paths.dedup();
            config_copy.blocklist_names.sort();
            config_copy.blocklist_names.dedup();
            let requested = SelectionProfile {
                roots,
                referenced_types: referenced_types_name(request.referenced_types).to_owned(),
                config: config_copy,
                call_builders,
                type_families: has_type_families.then(|| std::mem::take(&mut type_families)),
            };

            let mut interfaces = Vec::new();
            for item in ast_items.iter().filter(|item| item.is_interface()) {
                item.charge_copy(&mut meter)?;
                interfaces.push(item.interface());
            }
            let mut aliases = Vec::new();
            for item in ast_items.iter().filter(|item| item.kind == "type_alias") {
                meter.node()?;
                meter.charge(item.docs.len())?;
                aliases.push(item.type_alias().expect("filtered type alias"));
            }
            let mut alias_sources = BTreeMap::new();
            for module in &emitted.decisions.modules {
                meter.node()?;
                for alias in &module.type_aliases {
                    meter.node()?;
                    alias_sources.insert(
                        format!("{}::{}", module.module.to_rs(), alias.ident),
                        alias.member.to_py(),
                    );
                }
            }
            for alias in &mut aliases {
                meter.node()?;
                alias.python_path = alias_sources.remove(&alias.path);
            }
            if let Some((path, _)) = alias_sources.first_key_value() {
                return Err(missing_surface(path));
            }
            let index = AstIndex::new(&ast_items, &mut meter)?;
            let builders = collect_builders(&index, &emitted.decisions, selection, &mut meter)?;
            let exports = collect_exports(&emitted.decisions, &index, &mut meter)?;
            let properties = collect_properties(&emitted.decisions, &index, &mut meter)?;
            let callables = collect_callables(selection, &emitted.decisions, &index, &mut meter)?;
            let wrappers = collect_wrappers(graph, config, &index, &mut meter)?;
            let enums = collect_enums(
                graph,
                &emitted.generated.report,
                &index,
                selection,
                enum_sources,
                &mut meter,
            )?;
            let selection_surface = collect_selection(selection, &mut meter)?;

            let mut source_hashes = Vec::new();
            for (path, hash) in graph.input_hashes() {
                meter.node()?;
                source_hashes.push(SourceInputHash {
                    path: path.to_py(),
                    hash: hash.clone(),
                });
            }
            source_hashes.sort_by(|left, right| left.path.cmp(&right.path));
            let mut effective_features = Vec::new();
            for feature in crate::analysis::effective_features() {
                meter.node()?;
                effective_features.push(feature.to_owned());
            }
            meter.node()?;
            let selected_model = emitted.selected_model.to_owned();
            let source_kind = graph.source().kind().as_str().to_owned();
            let mut provenance = Vec::new();
            for value in graph.source().provenance() {
                meter.node()?;
                provenance.push(value.to_owned());
            }
            let operation_id = if let Some(value) = emitted.generated.report.operation_id.as_ref() {
                meter.node()?;
                Some(value.clone())
            } else {
                None
            };

            meter.checkpoint()?;
            Ok(Self {
                generator_version: env!("CARGO_PKG_VERSION"),
                requested,
                selected_model,
                effective_features,
                acquisition: AcquisitionCompleteness {
                    complete: graph.completeness().is_complete(),
                    source_kind,
                    provenance,
                },
                producer: if has_type_families {
                    Some(producer.unwrap_or_default())
                } else {
                    producer
                },
                source: SourceIdentity {
                    input_hashes: source_hashes,
                    transport_sha256: graph.source().transport_sha256().map(str::to_owned),
                    transport_bytes: graph.source().transport_bytes(),
                },
                operation_id,
                rust,
                interfaces,
                wrappers,
                enums,
                properties,
                callables,
                builders,
                exports,
                aliases,
                selection: selection_surface,
                precision: None,
            })
        })();
        meter.checkpoint()?;
        result
    }

    /// Attach the separately qualified precision projection without changing any legacy
    /// analysis/report DTO.  The value is produced by the selection precision module.
    pub(crate) fn with_precision(mut self, value: SelectionPrecision) -> Self {
        self.precision = Some(value);
        self
    }
}

fn parameter_kind_name(kind: syntax::function::ParameterKind) -> &'static str {
    use syntax::function::ParameterKind;
    match kind {
        ParameterKind::PositionalOnly => "PositionalOnly",
        ParameterKind::PositionalOrKeyword => "PositionalOrKeyword",
        ParameterKind::VarPositional => "VarPositional",
        ParameterKind::KeywordOnly => "KeywordOnly",
        ParameterKind::VarKeyword => "VarKeyword",
    }
}

fn referenced_types_name(value: ReferencedTypes) -> &'static str {
    match value {
        ReferencedTypes::Include => "include",
        ReferencedTypes::Dynamic => "dynamic",
    }
}

fn sorted_unique<'a>(
    values: impl IntoIterator<Item = &'a String>,
    meter: &mut ManifestMeter<'_>,
) -> crate::Result<Vec<String>> {
    let mut output = Vec::new();
    for value in values {
        meter.node()?;
        output.push(value.clone());
    }
    let mut values = output;
    values.sort();
    values.dedup();
    Ok(values)
}

fn preflight_tokens(
    tokens: &proc_macro2::TokenStream,
    meter: &mut ManifestMeter<'_>,
) -> crate::Result<()> {
    // TokenStream exposes groups as owned child streams. Keep those streams in an explicit stack
    // so adversarial nesting cannot exhaust the Rust call stack. Charge the group before putting
    // its child stream on the stack.
    meter.node()?;
    let mut streams = vec![tokens.clone()];
    while let Some(stream) = streams.pop() {
        for token in stream {
            meter.node()?;
            if let proc_macro2::TokenTree::Group(group) = token {
                streams.push(group.stream());
            }
        }
    }
    Ok(())
}

fn rust_identity(bytes: &[u8], budget: &BudgetTracker) -> crate::Result<RustArtifactIdentity> {
    let mut digest = Sha256::new();
    for chunk in bytes.chunks(CHECKPOINT_BYTES) {
        digest.update(chunk);
        budget.checkpoint_wall(ResourcePhase::Emission)?;
        budget.checkpoint_peak_rss_delta(ResourcePhase::Emission)?;
    }
    Ok(RustArtifactIdentity {
        sha256: format!("{:x}", digest.finalize()),
        bytes: bytes.len(),
    })
}

struct ManifestMeter<'a> {
    inner: SelectionMeter<'a>,
}

impl<'a> ManifestMeter<'a> {
    fn new(budget: &'a BudgetTracker) -> Self {
        Self {
            inner: SelectionMeter::new(budget, ResourcePhase::Emission),
        }
    }

    fn node(&mut self) -> crate::Result<()> {
        self.inner.visit().map_err(Into::into)
    }

    fn charge(&mut self, amount: usize) -> crate::Result<()> {
        let before = self.inner.nodes() / 128;
        self.inner.charge(amount)?;
        if self.inner.nodes() / 128 != before {
            self.inner.checkpoint()?;
        }
        Ok(())
    }

    fn checkpoint(&self) -> crate::Result<()> {
        self.inner.checkpoint().map_err(Into::into)
    }
}

#[derive(Debug, Clone)]
struct AstItem {
    module: String,
    owner_ident: Option<String>,
    trait_ident: Option<String>,
    path: String,
    kind: String,
    ident: Option<String>,
    visibility: String,
    signature: Option<String>,
    docs: Vec<String>,
    exposure: Vec<String>,
    fields: Vec<RustField>,
    tuple_shape: Option<String>,
    value: Option<String>,
    variants: Vec<RustVariant>,
    derives: Vec<String>,
    repr: Option<String>,
    impl_self: Option<String>,
    impl_trait: Option<String>,
    supertraits: Vec<String>,
    target: Option<String>,
}

impl AstItem {
    fn is_interface(&self) -> bool {
        match self.kind.as_str() {
            // Trait members have inherited visibility in syn but are public when their trait is
            // public.  The enclosing trait path is retained in `exposure`.
            "trait_fn" | "trait_const" | "trait_type" | "impl" => true,
            "impl_fn" | "impl_const" | "impl_type" => {
                self.visibility != "private" || self.impl_trait.is_some()
            }
            "module" | "trait" | "fn" | "struct" | "enum" | "const" | "static" | "type_alias" => {
                self.visibility != "private"
            }
            _ => false,
        }
    }

    fn charge_copy(&self, meter: &mut ManifestMeter<'_>) -> crate::Result<()> {
        meter.node()?;
        for amount in [
            self.docs.len(),
            self.exposure.len(),
            self.fields.len(),
            self.variants.len(),
            self.derives.len(),
            self.supertraits.len(),
        ] {
            meter.charge(amount)?;
        }
        for field in &self.fields {
            meter.charge(field.docs.len())?;
        }
        for variant in &self.variants {
            meter.charge(variant.docs.len())?;
            meter.charge(variant.fields.len())?;
            for field in &variant.fields {
                meter.charge(field.docs.len())?;
            }
        }
        Ok(())
    }

    fn interface(&self) -> RustInterface {
        RustInterface {
            path: self.path.clone(),
            kind: self.kind.clone(),
            visibility: self.visibility.clone(),
            signature: self.signature.clone(),
            docs: self.docs.clone(),
            exposure: self.exposure.clone(),
            fields: self.fields.clone(),
            tuple_shape: self.tuple_shape.clone(),
            value: self.value.clone(),
            variants: self.variants.clone(),
            derives: self.derives.clone(),
            repr: self.repr.clone(),
            impl_self: self.impl_self.clone(),
            impl_trait: self.impl_trait.clone(),
            supertraits: self.supertraits.clone(),
            target: self.target.clone(),
        }
    }

    fn type_alias(&self) -> Option<TypeAliasSurface> {
        (self.kind == "type_alias").then(|| TypeAliasSurface {
            python_path: None,
            path: self.path.clone(),
            visibility: self.visibility.clone(),
            target: self.target.clone().unwrap_or_default(),
            docs: self.docs.clone(),
        })
    }
}

/// Index finalized Rust syntax by exact namespace and owner, without source resolution.
type OwnerMembers<'a> = BTreeMap<&'a str, BTreeMap<&'a str, Vec<&'a AstItem>>>;

struct AstIndex<'a> {
    by_path: BTreeMap<&'a str, Vec<&'a AstItem>>,
    members: BTreeMap<&'a str, OwnerMembers<'a>>,
}

impl<'a> AstIndex<'a> {
    fn new(items: &'a [AstItem], meter: &mut ManifestMeter<'_>) -> crate::Result<Self> {
        let mut result = Self {
            by_path: BTreeMap::new(),
            members: BTreeMap::new(),
        };
        for item in items {
            meter.node()?;
            result.by_path.entry(&item.path).or_default().push(item);
            if let (Some(owner), Some(ident)) = (&item.owner_ident, &item.ident) {
                meter.node()?;
                result
                    .members
                    .entry(&item.module)
                    .or_default()
                    .entry(owner)
                    .or_default()
                    .entry(ident)
                    .or_default()
                    .push(item);
            }
        }
        Ok(result)
    }

    fn get(&self, kind: &str, path: &str) -> Option<&'a AstItem> {
        self.by_path
            .get(path)?
            .iter()
            .copied()
            .find(|item| item.kind == kind)
    }

    fn members(&self, module: &str, owner: &str, ident: &str) -> &[&'a AstItem] {
        self.members
            .get(module)
            .and_then(|owners| owners.get(owner))
            .and_then(|names| names.get(ident))
            .map_or(&[], Vec::as_slice)
    }
}

fn collect_items(
    items: &[syn::Item],
    module_path: &[String],
    output: &mut Vec<AstItem>,
    meter: &mut ManifestMeter<'_>,
) -> crate::Result<()> {
    for item in items {
        meter.node()?;
        meter.charge(module_path.len())?;
        charge_item_surface(item, meter)?;
        match item {
            syn::Item::Mod(item_mod) => {
                let path = append_path(module_path, item_mod.ident.to_string());
                output.push(AstItem {
                    module: module_path.join("::"),
                    owner_ident: None,
                    trait_ident: None,
                    path: path.join("::"),
                    kind: "module".to_owned(),
                    ident: Some(item_mod.ident.to_string()),
                    visibility: visibility(&item_mod.vis),
                    signature: Some(tokens(&item_mod.ident)),
                    docs: docs(&item_mod.attrs),
                    exposure: vec!["module".to_owned()],
                    fields: Vec::new(),
                    tuple_shape: None,
                    value: None,
                    variants: Vec::new(),
                    derives: Vec::new(),
                    repr: None,
                    impl_self: None,
                    impl_trait: None,
                    supertraits: Vec::new(),
                    target: None,
                });
                if let Some((_, children)) = &item_mod.content {
                    collect_items(children, &path, output, meter)?;
                }
            }
            syn::Item::Fn(function) => output.push(item_function(
                module_path,
                &function.sig,
                &function.vis,
                &function.attrs,
            )),
            syn::Item::Struct(item_struct) => {
                output.push(item_struct_surface(module_path, item_struct))
            }
            syn::Item::Enum(item_enum) => output.push(item_enum_surface(module_path, item_enum)),
            syn::Item::Trait(item_trait) => {
                let path = append_path(module_path, item_trait.ident.to_string());
                output.push(AstItem {
                    module: module_path.join("::"),
                    owner_ident: None,
                    trait_ident: None,
                    path: path.join("::"),
                    kind: "trait".to_owned(),
                    ident: Some(item_trait.ident.to_string()),
                    visibility: visibility(&item_trait.vis),
                    signature: Some(trait_header(item_trait)),
                    docs: docs(&item_trait.attrs),
                    exposure: vec![format!("trait {}", item_trait.ident)],
                    fields: Vec::new(),
                    tuple_shape: None,
                    value: None,
                    variants: Vec::new(),
                    derives: derives(&item_trait.attrs),
                    repr: repr(&item_trait.attrs),
                    impl_self: None,
                    impl_trait: None,
                    supertraits: item_trait.supertraits.iter().map(tokens).collect(),
                    target: None,
                });
                let trait_path = path.join("::");
                for trait_item in &item_trait.items {
                    collect_trait_item(module_path, &trait_path, trait_item, output, meter)?;
                }
            }
            syn::Item::Impl(item_impl) => {
                collect_impl_item(module_path, item_impl, output, meter)?;
            }
            syn::Item::Const(item_const) => {
                output.push(item_const_surface(module_path, item_const))
            }
            syn::Item::Static(item_static) => output.push(AstItem {
                module: module_path.join("::"),
                owner_ident: None,
                trait_ident: None,
                path: qualified(module_path, item_static.ident.to_string()),
                kind: "static".to_owned(),
                ident: Some(item_static.ident.to_string()),
                visibility: visibility(&item_static.vis),
                signature: Some(tokens(&item_static.ty)),
                docs: docs(&item_static.attrs),
                exposure: vec!["module".to_owned()],
                fields: Vec::new(),
                tuple_shape: None,
                value: None,
                variants: Vec::new(),
                derives: Vec::new(),
                repr: None,
                impl_self: None,
                impl_trait: None,
                supertraits: Vec::new(),
                target: None,
            }),
            syn::Item::Type(item_type) => output.push(AstItem {
                module: module_path.join("::"),
                owner_ident: None,
                trait_ident: None,
                path: qualified(module_path, item_type.ident.to_string()),
                kind: "type_alias".to_owned(),
                ident: Some(item_type.ident.to_string()),
                visibility: visibility(&item_type.vis),
                signature: Some(generic_contract(&item_type.generics)),
                docs: docs(&item_type.attrs),
                exposure: vec!["module".to_owned()],
                fields: Vec::new(),
                tuple_shape: None,
                value: None,
                variants: Vec::new(),
                derives: derives(&item_type.attrs),
                repr: repr(&item_type.attrs),
                impl_self: None,
                impl_trait: None,
                supertraits: Vec::new(),
                target: Some(tokens(&item_type.ty)),
            }),
            syn::Item::Use(item_use) => {
                let mut pending = vec![&item_use.tree];
                while let Some(tree) = pending.pop() {
                    meter.node()?;
                    let name = match tree {
                        syn::UseTree::Path(path) => {
                            pending.push(&path.tree);
                            continue;
                        }
                        syn::UseTree::Group(group) => {
                            meter.charge(group.items.len())?;
                            pending.extend(&group.items);
                            continue;
                        }
                        syn::UseTree::Name(name) => name.ident.to_string(),
                        syn::UseTree::Rename(rename) => rename.rename.to_string(),
                        syn::UseTree::Glob(_) => "*".to_owned(),
                    };
                    output.push(AstItem {
                        module: module_path.join("::"),
                        owner_ident: None,
                        trait_ident: None,
                        path: qualified(module_path, &name),
                        kind: "use".to_owned(),
                        ident: None,
                        visibility: visibility(&item_use.vis),
                        signature: Some(tokens(&item_use.tree)),
                        docs: docs(&item_use.attrs),
                        exposure: vec!["export".to_owned()],
                        fields: Vec::new(),
                        tuple_shape: None,
                        value: None,
                        variants: Vec::new(),
                        derives: Vec::new(),
                        repr: None,
                        impl_self: None,
                        impl_trait: None,
                        supertraits: Vec::new(),
                        target: Some(tokens(&item_use.tree)),
                    });
                }
            }
            _ => {}
        }
    }
    Ok(())
}

/// Precharge the variable-sized interface collections before constructing them. Token-tree
/// preflight separately bounds syntax parsing; these charges cover the derived copies.
fn charge_fields(fields: &syn::Fields, meter: &mut ManifestMeter<'_>) -> crate::Result<()> {
    meter.charge(fields.len())?;
    for field in fields {
        meter.charge(field.attrs.len())?;
    }
    Ok(())
}

fn charge_item_surface(item: &syn::Item, meter: &mut ManifestMeter<'_>) -> crate::Result<()> {
    let attrs = match item {
        syn::Item::Mod(item) => &item.attrs,
        syn::Item::Fn(item) => &item.attrs,
        syn::Item::Struct(item) => {
            charge_fields(&item.fields, meter)?;
            &item.attrs
        }
        syn::Item::Enum(item) => {
            meter.charge(item.variants.len())?;
            for variant in &item.variants {
                meter.charge(variant.attrs.len())?;
                charge_fields(&variant.fields, meter)?;
            }
            &item.attrs
        }
        syn::Item::Trait(item) => {
            meter.charge(item.supertraits.len())?;
            &item.attrs
        }
        syn::Item::Impl(item) => &item.attrs,
        syn::Item::Const(item) => &item.attrs,
        syn::Item::Static(item) => &item.attrs,
        syn::Item::Type(item) => &item.attrs,
        syn::Item::Use(item) => &item.attrs,
        _ => return Ok(()),
    };
    meter.charge(attrs.len())
}

fn collect_trait_item(
    module_path: &[String],
    trait_path: &str,
    item: &syn::TraitItem,
    output: &mut Vec<AstItem>,
    meter: &mut ManifestMeter<'_>,
) -> crate::Result<()> {
    meter.node()?;
    let attrs = match item {
        syn::TraitItem::Fn(item) => &item.attrs,
        syn::TraitItem::Const(item) => &item.attrs,
        syn::TraitItem::Type(item) => &item.attrs,
        _ => return Ok(()),
    };
    meter.charge(attrs.len())?;
    match item {
        syn::TraitItem::Fn(function) => {
            let mut item = item_function(
                module_path,
                &function.sig,
                &syn::Visibility::Inherited,
                &function.attrs,
            );
            item.path = format!("{trait_path}::{}", function.sig.ident);
            item.kind = "trait_fn".to_owned();
            item.exposure = vec![format!("trait {trait_path}")];
            output.push(item);
        }
        syn::TraitItem::Const(item_const) => {
            let mut item = trait_const_surface(module_path, item_const);
            item.path = format!("{trait_path}::{}", item_const.ident);
            item.kind = "trait_const".to_owned();
            item.exposure = vec![format!("trait {trait_path}")];
            output.push(item);
        }
        syn::TraitItem::Type(item_type) => {
            let ident = &item_type.ident;
            let generics = &item_type.generics;
            let where_clause = &item_type.generics.where_clause;
            let colon = &item_type.colon_token;
            let bounds = &item_type.bounds;
            let default = item_type
                .default
                .as_ref()
                .map(|(equal, ty)| quote::quote!(#equal #ty));
            output.push(AstItem {
                module: module_path.join("::"),
                owner_ident: None,
                trait_ident: None,
                path: format!("{trait_path}::{}", item_type.ident),
                kind: "trait_type".to_owned(),
                ident: Some(item_type.ident.to_string()),
                visibility: "private".to_owned(),
                signature: Some(tokens(
                    &quote::quote!(type #ident #generics #colon #bounds #default #where_clause),
                )),
                docs: docs(&item_type.attrs),
                exposure: vec![format!("trait {trait_path}")],
                fields: Vec::new(),
                tuple_shape: None,
                value: None,
                variants: Vec::new(),
                derives: Vec::new(),
                repr: None,
                impl_self: None,
                impl_trait: None,
                supertraits: Vec::new(),
                target: item_type.default.as_ref().map(|(_, ty)| tokens(ty)),
            });
        }
        _ => {}
    }
    Ok(())
}

fn collect_impl_item(
    module_path: &[String],
    item_impl: &syn::ItemImpl,
    output: &mut Vec<AstItem>,
    meter: &mut ManifestMeter<'_>,
) -> crate::Result<()> {
    let first = output.len();
    let self_type = tokens(&item_impl.self_ty);
    let trait_path = item_impl.trait_.as_ref().map(|(_, path, _)| tokens(path));
    let impl_label = trait_path.as_ref().map_or_else(
        || format!("inherent impl {self_type}"),
        |path| format!("impl {path} for {self_type}"),
    );
    output.push(AstItem {
        module: module_path.join("::"),
        owner_ident: None,
        trait_ident: None,
        path: format!("{}::<impl {self_type}>", qualified(module_path, "")),
        kind: "impl".to_owned(),
        ident: None,
        visibility: "private".to_owned(),
        signature: Some(impl_header(item_impl)),
        docs: docs(&item_impl.attrs),
        exposure: vec![impl_label.clone()],
        fields: Vec::new(),
        tuple_shape: None,
        value: None,
        variants: Vec::new(),
        derives: Vec::new(),
        repr: None,
        impl_self: Some(self_type.clone()),
        impl_trait: trait_path.clone(),
        supertraits: Vec::new(),
        target: None,
    });
    for impl_item in &item_impl.items {
        meter.node()?;
        let attrs = match impl_item {
            syn::ImplItem::Fn(item) => &item.attrs,
            syn::ImplItem::Const(item) => &item.attrs,
            syn::ImplItem::Type(item) => &item.attrs,
            _ => continue,
        };
        meter.charge(attrs.len())?;
        match impl_item {
            syn::ImplItem::Fn(function) => {
                let path = format!(
                    "{}::{self_type}::{}",
                    qualified(module_path, ""),
                    function.sig.ident
                );
                output.push(AstItem {
                    module: module_path.join("::"),
                    owner_ident: None,
                    trait_ident: None,
                    path,
                    kind: "impl_fn".to_owned(),
                    ident: Some(function.sig.ident.to_string()),
                    visibility: visibility(&function.vis),
                    signature: Some(tokens(&function.sig)),
                    docs: docs(&function.attrs),
                    exposure: vec![impl_label.clone()],
                    fields: Vec::new(),
                    tuple_shape: None,
                    value: None,
                    variants: Vec::new(),
                    derives: Vec::new(),
                    repr: None,
                    impl_self: Some(self_type.clone()),
                    impl_trait: trait_path.clone(),
                    supertraits: Vec::new(),
                    target: None,
                });
            }
            syn::ImplItem::Const(item_const) => {
                let mut value = impl_const_surface(module_path, item_const);
                value.path = format!(
                    "{}::{self_type}::{}",
                    qualified(module_path, ""),
                    item_const.ident
                );
                value.kind = "impl_const".to_owned();
                value.exposure = vec![impl_label.clone()];
                value.impl_self = Some(self_type.clone());
                value.impl_trait = trait_path.clone();
                output.push(value);
            }
            syn::ImplItem::Type(item_type) => output.push(AstItem {
                module: module_path.join("::"),
                owner_ident: None,
                trait_ident: None,
                path: format!(
                    "{}::{self_type}::{}",
                    qualified(module_path, ""),
                    item_type.ident
                ),
                kind: "impl_type".to_owned(),
                ident: Some(item_type.ident.to_string()),
                visibility: visibility(&item_type.vis),
                signature: Some(generic_contract(&item_type.generics)),
                docs: docs(&item_type.attrs),
                exposure: vec![impl_label.clone()],
                fields: Vec::new(),
                tuple_shape: None,
                value: None,
                variants: Vec::new(),
                derives: Vec::new(),
                repr: None,
                impl_self: Some(self_type.clone()),
                impl_trait: trait_path.clone(),
                supertraits: Vec::new(),
                target: Some(tokens(&item_type.ty)),
            }),
            _ => {}
        }
    }
    let owner = match item_impl.self_ty.as_ref() {
        syn::Type::Path(path) => path
            .path
            .segments
            .last()
            .map(|segment| segment.ident.to_string()),
        _ => None,
    };
    let trait_ident = item_impl
        .trait_
        .as_ref()
        .and_then(|(_, path, _)| path.segments.last())
        .map(|segment| segment.ident.to_string());
    for item in &mut output[first..] {
        item.owner_ident.clone_from(&owner);
        item.trait_ident.clone_from(&trait_ident);
    }
    Ok(())
}

fn trait_const_surface(module_path: &[String], item: &syn::TraitItemConst) -> AstItem {
    AstItem {
        module: module_path.join("::"),
        owner_ident: None,
        trait_ident: None,
        path: qualified(module_path, item.ident.to_string()),
        kind: "trait_const".to_owned(),
        ident: Some(item.ident.to_string()),
        visibility: "private".to_owned(),
        signature: Some(format!("const {}: {}", item.ident, tokens(&item.ty))),
        docs: docs(&item.attrs),
        exposure: vec!["trait".to_owned()],
        fields: Vec::new(),
        tuple_shape: None,
        value: item.default.as_ref().map(|(_, expr)| tokens(expr)),
        variants: Vec::new(),
        derives: Vec::new(),
        repr: None,
        impl_self: None,
        impl_trait: None,
        supertraits: Vec::new(),
        target: None,
    }
}

fn impl_const_surface(module_path: &[String], item: &syn::ImplItemConst) -> AstItem {
    AstItem {
        module: module_path.join("::"),
        owner_ident: None,
        trait_ident: None,
        path: qualified(module_path, item.ident.to_string()),
        kind: "impl_const".to_owned(),
        ident: Some(item.ident.to_string()),
        visibility: visibility(&item.vis),
        signature: Some(format!("const {}: {}", item.ident, tokens(&item.ty))),
        docs: docs(&item.attrs),
        exposure: vec!["impl".to_owned()],
        fields: Vec::new(),
        tuple_shape: None,
        value: Some(tokens(&item.expr)),
        variants: Vec::new(),
        derives: Vec::new(),
        repr: None,
        impl_self: None,
        impl_trait: None,
        supertraits: Vec::new(),
        target: None,
    }
}

fn item_function(
    module_path: &[String],
    signature: &syn::Signature,
    vis: &syn::Visibility,
    attrs: &[syn::Attribute],
) -> AstItem {
    AstItem {
        module: module_path.join("::"),
        owner_ident: None,
        trait_ident: None,
        path: qualified(module_path, signature.ident.to_string()),
        kind: "fn".to_owned(),
        ident: Some(signature.ident.to_string()),
        visibility: visibility(vis),
        signature: Some(tokens(signature)),
        docs: docs(attrs),
        exposure: vec!["module".to_owned()],
        fields: Vec::new(),
        tuple_shape: None,
        value: None,
        variants: Vec::new(),
        derives: Vec::new(),
        repr: None,
        impl_self: None,
        impl_trait: None,
        supertraits: Vec::new(),
        target: None,
    }
}

fn item_struct_surface(module_path: &[String], item: &syn::ItemStruct) -> AstItem {
    let (fields, tuple_shape) = fields(&item.fields);
    AstItem {
        module: module_path.join("::"),
        owner_ident: None,
        trait_ident: None,
        path: qualified(module_path, item.ident.to_string()),
        kind: "struct".to_owned(),
        ident: Some(item.ident.to_string()),
        visibility: visibility(&item.vis),
        signature: Some(format!(
            "struct {}{}",
            item.ident,
            generic_contract(&item.generics)
        )),
        docs: docs(&item.attrs),
        exposure: vec!["type".to_owned()],
        fields,
        tuple_shape,
        value: None,
        variants: Vec::new(),
        derives: derives(&item.attrs),
        repr: repr(&item.attrs),
        impl_self: None,
        impl_trait: None,
        supertraits: Vec::new(),
        target: None,
    }
}

fn item_enum_surface(module_path: &[String], item: &syn::ItemEnum) -> AstItem {
    AstItem {
        module: module_path.join("::"),
        owner_ident: None,
        trait_ident: None,
        path: qualified(module_path, item.ident.to_string()),
        kind: "enum".to_owned(),
        ident: Some(item.ident.to_string()),
        visibility: visibility(&item.vis),
        signature: Some(format!(
            "enum {}{}",
            item.ident,
            generic_contract(&item.generics)
        )),
        docs: docs(&item.attrs),
        exposure: vec!["type".to_owned()],
        fields: Vec::new(),
        tuple_shape: None,
        value: None,
        variants: item
            .variants
            .iter()
            .map(|variant| {
                let (fields, tuple_shape) = fields(&variant.fields);
                RustVariant {
                    name: variant.ident.to_string(),
                    discriminant: variant.discriminant.as_ref().map(|(_, expr)| tokens(expr)),
                    fields,
                    tuple_shape,
                    docs: docs(&variant.attrs),
                }
            })
            .collect(),
        derives: derives(&item.attrs),
        repr: repr(&item.attrs),
        impl_self: None,
        impl_trait: None,
        supertraits: Vec::new(),
        target: None,
    }
}

fn item_const_surface(module_path: &[String], item: &syn::ItemConst) -> AstItem {
    AstItem {
        module: module_path.join("::"),
        owner_ident: None,
        trait_ident: None,
        path: qualified(module_path, item.ident.to_string()),
        kind: "const".to_owned(),
        ident: Some(item.ident.to_string()),
        visibility: visibility(&item.vis),
        signature: Some(format!("const {}: {}", item.ident, tokens(&item.ty))),
        docs: docs(&item.attrs),
        exposure: vec!["module".to_owned()],
        fields: Vec::new(),
        tuple_shape: None,
        value: Some(tokens(&item.expr)),
        variants: Vec::new(),
        derives: Vec::new(),
        repr: None,
        impl_self: None,
        impl_trait: None,
        supertraits: Vec::new(),
        target: None,
    }
}

fn fields(fields: &syn::Fields) -> (Vec<RustField>, Option<String>) {
    match fields {
        syn::Fields::Named(fields) => (
            fields
                .named
                .iter()
                .map(|field| RustField {
                    name: field.ident.as_ref().map(ToString::to_string),
                    visibility: visibility(&field.vis),
                    ty: tokens(&field.ty),
                    docs: docs(&field.attrs),
                })
                .collect(),
            Some("named".to_owned()),
        ),
        syn::Fields::Unnamed(fields) => (
            fields
                .unnamed
                .iter()
                .map(|field| RustField {
                    name: None,
                    visibility: visibility(&field.vis),
                    ty: tokens(&field.ty),
                    docs: docs(&field.attrs),
                })
                .collect(),
            Some("tuple".to_owned()),
        ),
        syn::Fields::Unit => (Vec::new(), Some("unit".to_owned())),
    }
}

fn collect_builders(
    items: &AstIndex<'_>,
    decisions: &EmissionDecisions,
    _source: &SourceSelection,
    meter: &mut ManifestMeter<'_>,
) -> crate::Result<Vec<BuilderSurface>> {
    let mut builders = BTreeMap::<String, BuilderSurface>::new();
    for module in &decisions.modules {
        meter.node()?;
        for decision in &module.builders {
            meter.node()?;
            let rust_module = module.module.concat(&Path::from(
                decision
                    .rust_module_segments
                    .iter()
                    .map(|segment| crate::planning::Ident::from_rs(segment))
                    .collect::<Vec<_>>()
                    .as_slice(),
            ));
            let module_path = rust_module.to_rs();
            let rust_type = decision.type_ident.to_string();
            let path = format!("{module_path}::{rust_type}");
            let item = items
                .get("struct", &path)
                .ok_or_else(|| missing_surface(&path))?;
            let (entry_functions, exposures) = actual_callable_surface(
                &rust_module,
                &decision.entry_ident.to_string(),
                &decision.locations,
                items,
                meter,
            )?;
            let mut setters = Vec::new();
            for setter in &decision.setters {
                meter.node()?;
                let name = setter.to_string();
                require_inherent(items, &module_path, &rust_type, &name, meter)?;
                setters.push(name);
            }
            setters.sort();
            let call = require_inherent(items, &module_path, &rust_type, "call", meter)?;
            let mut parameters = Vec::new();
            for parameter in &decision.parameters {
                meter.node()?;
                parameters.push(BuilderParameter {
                    python_name: parameter.python_name.clone(),
                    kind: parameter_kind_name(parameter.kind).to_owned(),
                    has_default: parameter.has_default,
                    required: parameter.required,
                });
            }
            let surface = BuilderSurface {
                rust_type,
                path: path.clone(),
                visibility: item.visibility.clone(),
                entry_functions,
                setters,
                call: Some(call.path.clone()),
                exposures,
                python_path: decision.bound_member.to_py(),
                source_member: decision.signature.member.to_py(),
                class: decision.class.as_ref().map(ToString::to_string),
                dispatcher: decision.dispatcher.to_string(),
                parameters,
            };
            match builders.entry(path.clone()) {
                std::collections::btree_map::Entry::Vacant(entry) => {
                    entry.insert(surface);
                }
                std::collections::btree_map::Entry::Occupied(entry) => {
                    if entry.get() != &surface {
                        return Err(missing_surface(&format!("conflicting builder {path}")));
                    }
                }
            }
        }
    }
    meter.charge(builders.len())?;
    Ok(builders.into_values().collect())
}

fn missing_surface(path: &str) -> crate::PyBindgenError {
    crate::PyBindgenError::CodegenError(format!(
        "semantic observation has no matching Rust interface: {path}"
    ))
}

fn require_inherent<'a>(
    items: &AstIndex<'a>,
    module: &str,
    owner: &str,
    ident: &str,
    meter: &mut ManifestMeter<'_>,
) -> crate::Result<&'a AstItem> {
    for item in items.members(module, owner, ident) {
        meter.node()?;
        if item.kind == "impl_fn" && item.impl_trait.is_none() {
            return Ok(item);
        }
    }
    Err(missing_surface(&format!("{module}::{owner}::{ident}")))
}

fn collect_exports(
    decisions: &EmissionDecisions,
    items: &AstIndex<'_>,
    meter: &mut ManifestMeter<'_>,
) -> crate::Result<Vec<ExportSurface>> {
    let mut exports = Vec::new();
    for module in &decisions.modules {
        meter.node()?;
        for export in &module.exports {
            meter.node()?;
            exports.push(ExportSurface {
                origin: export.origin.to_py(),
                target: export.target.to_py(),
                kind: match export.kind {
                    syntax::common::function_definition::ExportKind::Import => "import",
                    syntax::common::function_definition::ExportKind::Prelude => "prelude",
                }
                .to_owned(),
                rust_path: Some(
                    items
                        .get("use", &export.target.to_rs())
                        .ok_or_else(|| missing_surface(&export.target.to_rs()))?
                        .path
                        .clone(),
                ),
            });
        }
    }
    exports.sort_by(|left, right| {
        left.origin
            .cmp(&right.origin)
            .then(left.target.cmp(&right.target))
            .then(left.kind.cmp(&right.kind))
    });
    exports.dedup();
    Ok(exports)
}

fn collect_properties(
    decisions: &EmissionDecisions,
    items: &AstIndex<'_>,
    meter: &mut ManifestMeter<'_>,
) -> crate::Result<Vec<PropertySurface>> {
    let mut properties = BTreeMap::<String, PropertySurface>::new();
    for module in &decisions.modules {
        meter.node()?;
        for observed in &module.signatures {
            let signature = &observed.signature;
            let accessor = match signature.kind {
                syntax::common::function_definition::MemberKind::Getter => "getter",
                syntax::common::function_definition::MemberKind::Setter => "setter",
                syntax::common::function_definition::MemberKind::Callable(_) => continue,
            };
            meter.node()?;
            let path = observed.bound_member.to_py();
            let entry = properties
                .entry(path.clone())
                .or_insert_with(|| PropertySurface {
                    python_path: path.clone(),
                    getters: Vec::new(),
                    setters: Vec::new(),
                    mutable: false,
                    exposures: Vec::new(),
                });
            let (paths, exposures) = actual_callable_surface(
                &observed
                    .rust_module
                    .as_deref()
                    .map(Path::from_rs)
                    .unwrap_or_else(|| module.module.clone()),
                &signature.ident.to_string(),
                &observed.locations,
                items,
                meter,
            )?;
            meter.charge(paths.len())?;
            if accessor == "getter" {
                entry.getters.extend(paths);
            } else {
                entry.setters.extend(paths);
                entry.mutable = true;
            }
            meter.charge(exposures.len())?;
            entry.exposures.extend(exposures);
        }
    }
    meter.charge(properties.len())?;
    let mut result = properties.into_values().collect::<Vec<_>>();
    for property in &mut result {
        property.getters.sort();
        property.getters.dedup();
        property.setters.sort();
        property.setters.dedup();
        property.exposures.sort();
        property.exposures.dedup();
    }
    Ok(result)
}

fn collect_callables(
    source: &SourceSelection,
    decisions: &EmissionDecisions,
    items: &AstIndex<'_>,
    meter: &mut ManifestMeter<'_>,
) -> crate::Result<Vec<PythonCallable>> {
    let facts = &decisions.annotations;
    let mut callables = BTreeMap::<(String, String), PythonCallable>::new();
    for module in &decisions.modules {
        meter.node()?;
        for observed in &module.signatures {
            let signature = &observed.signature;
            let syntax::common::function_definition::MemberKind::Callable(kind) = signature.kind
            else {
                continue;
            };
            meter.node()?;
            let annotation_kind = match kind {
                CallableKind::Function => crate::annotation::CallableKind::Function,
                CallableKind::Method => crate::annotation::CallableKind::Method,
                CallableKind::Closure => crate::annotation::CallableKind::Closure,
            };
            let path = signature.member.to_py();
            let observation = if facts.retain_ir_selection {
                facts.get_emitted_callable(observed, annotation_kind)
            } else {
                facts
                    .get_callable(&path, annotation_kind)
                    .or_else(|| facts.get_callable(&observed.bound_member.to_py(), annotation_kind))
            };
            let surface_kind = source_callable_kind(
                source,
                kind,
                &path,
                &observed.bound_member.to_py(),
                observed
                    .declaring_class
                    .as_ref()
                    .map(|owner| format!("{}.{}", owner.to_py(), signature.member.name().as_py())),
                meter,
            )?;
            let (rust_paths, exposures) = actual_callable_surface(
                &observed
                    .rust_module
                    .as_deref()
                    .map(Path::from_rs)
                    .unwrap_or_else(|| module.module.clone()),
                &signature.ident.to_string(),
                &observed.locations,
                items,
                meter,
            )?;
            let bound_path = observed.bound_member.to_py();
            let key = (bound_path.clone(), surface_kind.to_owned());
            let entry = callables.entry(key).or_insert_with(|| PythonCallable {
                python_path: bound_path,
                kind: surface_kind.to_owned(),
                signature_readable: observation.map(|value| value.signature_readable),
                parameters: Vec::new(),
                rust_paths: Vec::new(),
                source_member: observation.map(|value| {
                    crate::analysis::canonical_member(facts, observed, &value.source_member).0
                }),
                exposures: Vec::new(),
            });
            for value in rust_paths {
                if !entry.rust_paths.contains(&value) {
                    entry.rust_paths.push(value);
                }
            }
            for value in exposures {
                if !entry.exposures.contains(&value) {
                    entry.exposures.push(value);
                }
            }
            if entry.source_member.is_none() {
                entry.source_member = observation.map(|value| {
                    crate::analysis::canonical_member(facts, observed, &value.source_member).0
                });
            }
            if let Some(observation) = observation {
                entry.parameters = python_parameters(observation, signature, meter)?;
            }
        }
    }
    for callable in callables.values_mut() {
        callable.rust_paths.sort();
        callable.rust_paths.dedup();
        callable.exposures.sort();
        callable.exposures.dedup();
    }
    meter.charge(callables.len())?;
    Ok(callables.into_values().collect())
}

fn python_parameters(
    observation: &CallableObservations,
    signature: &syntax::common::function_definition::Signature,
    meter: &mut ManifestMeter<'_>,
) -> crate::Result<Vec<PythonParameter>> {
    let mut by_original = BTreeMap::new();
    for (index, binding) in observation.bindings.iter().enumerate() {
        meter.node()?;
        if let Some(original) = binding.original {
            by_original.insert(original, index);
        }
    }
    let mut output = Vec::new();
    for (original_ordinal, parameter) in observation.parameters.iter().enumerate() {
        meter.node()?;
        output.push(PythonParameter {
            ordinal: output.len(),
            original_ordinal: Some(original_ordinal),
            python_name: parameter.python_name.clone(),
            rust_name: by_original
                .get(&original_ordinal)
                .and_then(|index| signature.parameters.get(*index))
                .map(|(ident, _)| ident.to_string()),
            kind: parameter_kind_name(parameter.kind).to_owned(),
            has_default: parameter.has_default,
        });
    }
    for (index, binding) in observation.bindings.iter().enumerate() {
        meter.node()?;
        if binding.original.is_some() {
            continue;
        }
        output.push(PythonParameter {
            ordinal: output.len(),
            original_ordinal: None,
            python_name: binding.python_name.clone(),
            rust_name: signature
                .parameters
                .get(index)
                .map(|(ident, _)| ident.to_string()),
            kind: "synthetic".to_owned(),
            has_default: false,
        });
    }
    Ok(output)
}

fn collect_wrappers(
    graph: &NormalizedGraph,
    config: &Config,
    items: &AstIndex<'_>,
    meter: &mut ManifestMeter<'_>,
) -> crate::Result<Vec<WrapperSurface>> {
    let mut wrappers = Vec::new();
    let mut pending = Vec::new();
    meter.charge(graph.modules().len())?;
    pending.extend(graph.modules());
    while let Some(module) = pending.pop() {
        meter.node()?;
        for class in &module.classes {
            meter.node()?;
            let Some((rust_path, _)) = module.emitted_rust_path(&class.name, config) else {
                continue;
            };
            let rust_path = rust_path.to_rs();
            if items.get("struct", &rust_path).is_none() {
                continue;
            }
            let trait_path = format!("{rust_path}Methods");
            let mut actual_supertraits = if let Some(item) = items.get("trait", &trait_path) {
                meter.charge(item.supertraits.len())?;
                item.supertraits.clone()
            } else {
                Vec::new()
            };
            actual_supertraits.sort();
            actual_supertraits.dedup();
            let hierarchy = graph
                .annotations()
                .selection()
                .and_then(|facts| facts.hierarchies.get(&class.name));
            let (direct, ancestors, complete) = if let Some(hierarchy) = hierarchy {
                (
                    &hierarchy.direct_bases,
                    &hierarchy.mro,
                    Some(hierarchy.complete),
                )
            } else {
                (
                    &class.direct_base_classes,
                    &class.base_classes,
                    (graph.source().kind().as_str() == "external_ir").then_some(true),
                )
            };
            meter.charge(direct.len())?;
            meter.charge(ancestors.len())?;
            wrappers.push(WrapperSurface {
                python_path: class.name.to_py(),
                rust_path: Some(rust_path),
                direct_bases: direct.iter().map(Path::to_py).collect(),
                ancestors: ancestors.iter().map(Path::to_py).collect(),
                hierarchy_complete: complete,
                actual_supertraits,
            });
        }
        meter.charge(module.submodules.len())?;
        pending.extend(&module.submodules);
    }
    wrappers.sort_by(|left, right| left.python_path.cmp(&right.python_path));
    Ok(wrappers)
}

fn collect_enums(
    graph: &NormalizedGraph,
    report: &crate::report::GenerationReport,
    items: &AstIndex<'_>,
    source: &SourceSelection,
    enum_sources: &[EnumSourceFacts],
    meter: &mut ManifestMeter<'_>,
) -> crate::Result<Vec<EnumSurface>> {
    let mut reports = BTreeMap::new();
    for module in &report.modules {
        meter.node()?;
        for value in &module.enums {
            meter.node()?;
            reports.insert(value.name.as_str(), value);
        }
    }
    let mut source_facts = BTreeMap::new();
    for fact in enum_sources {
        meter.node()?;
        source_facts.insert(fact.name.as_str(), fact);
    }
    let mut output = Vec::new();
    let mut names = BTreeSet::new();
    let mut pending = Vec::new();
    meter.charge(graph.modules().len())?;
    pending.extend(graph.modules());
    while let Some(module) = pending.pop() {
        meter.node()?;
        for py_enum in &module.enums {
            meter.node()?;
            let name = py_enum.name.to_py();
            if let Some(report) = reports.get(name.as_str()) {
                meter.node()?;
                names.insert(name);
                output.push(enum_surface(py_enum, report, items, &source_facts, meter)?);
            }
        }
        meter.charge(module.submodules.len())?;
        pending.extend(&module.submodules);
    }
    for declaration in source.inventory.declarations() {
        meter.node()?;
        let classified_enum = graph
            .annotations()
            .selection()
            .is_some_and(|facts| facts.enum_headers.contains(&declaration.path));
        if declaration.kind != DeclarationKind::Enum && !classified_enum {
            continue;
        }
        let name = declaration.path.to_py();
        if !source.selection.retained.contains_key(&name) || names.contains(&name) {
            continue;
        }
        let Some(path) =
            syntax::naming::rust_path(&declaration.path, syntax::naming::SymbolKind::Class)
                .map(|path| path.to_rs())
        else {
            continue;
        };
        if let Some(item) = items.get("struct", &path) {
            meter.node()?;
            output.push(EnumSurface {
                python_path: name.clone(),
                rust_path: Some(item.path.clone()),
                kind: "unknown".to_owned(),
                string_backed: None,
                variants: Vec::new(),
                aliases: Vec::new(),
                value_semantics: "class_wrapper".to_owned(),
                repr: item.repr.clone(),
                ordered: item.derives.iter().any(|derive| derive == "Ord"),
                source: enum_source(&name, &source_facts, meter)?,
            });
        }
    }
    output.sort_by(|left, right| left.python_path.cmp(&right.python_path));
    Ok(output)
}

fn enum_source(
    name: &str,
    source_facts: &BTreeMap<&str, &EnumSourceFacts>,
    meter: &mut ManifestMeter<'_>,
) -> crate::Result<Option<EnumSourceFacts>> {
    if let Some(fact) = source_facts.get(name) {
        meter.node()?;
        meter.charge(fact.variants.len())?;
        meter.charge(fact.aliases.len())?;
        Ok(Some((*fact).clone()))
    } else {
        Ok(None)
    }
}

fn enum_surface(
    py_enum: &PyEnum,
    report: &crate::report::EnumReport,
    items: &AstIndex<'_>,
    source_facts: &BTreeMap<&str, &EnumSourceFacts>,
    meter: &mut ManifestMeter<'_>,
) -> crate::Result<EnumSurface> {
    let python_path = py_enum.name.to_py();
    let rust_path = syntax::naming::rust_path(&py_enum.name, syntax::naming::SymbolKind::Enum)
        .map(|path| path.to_rs())
        .ok_or_else(|| missing_surface(&python_path))?;
    let ast = items
        .get("enum", &rust_path)
        .or_else(|| items.get("struct", &rust_path))
        .ok_or_else(|| missing_surface(&rust_path))?;
    let mut discriminants = BTreeMap::new();
    for variant in &ast.variants {
        meter.node()?;
        discriminants.insert(variant.name.as_str(), variant.discriminant.as_ref());
    }
    let mut variants = Vec::new();
    for variant in &report.variants {
        meter.node()?;
        variants.push(EnumVariantSurface {
            python_name: variant.python_name.clone(),
            rust_name: variant.rust_name.clone(),
            value_repr: variant.value_repr.clone(),
            discriminant: discriminants
                .get(variant.rust_name.as_str())
                .copied()
                .flatten()
                .cloned(),
        });
    }
    let mut aliases = Vec::new();
    for alias in &report.aliases {
        meter.node()?;
        aliases.push(EnumAliasSurface {
            python_name: alias.python_name.clone(),
            rust_name: alias.rust_name.clone(),
            target_python_name: alias.target_python_name.clone(),
            target_rust_name: alias.target_rust_name.clone(),
            value_repr: alias.value_repr.clone(),
        });
    }
    let value_semantics = if matches!(report.kind.as_str(), "Flag" | "IntFlag") {
        "flag_value_newtype"
    } else if ast.kind == "enum" {
        "named_enum"
    } else {
        "class_wrapper"
    };
    Ok(EnumSurface {
        source: enum_source(&python_path, source_facts, meter)?,
        python_path,
        rust_path: Some(ast.path.clone()),
        kind: report.kind.clone(),
        string_backed: Some(py_enum.is_string_backed()),
        variants,
        aliases,
        value_semantics: value_semantics.to_owned(),
        repr: ast.repr.clone(),
        ordered: ast.derives.iter().any(|derive| derive == "Ord"),
    })
}

fn collect_selection(
    source: &SourceSelection,
    meter: &mut ManifestMeter<'_>,
) -> crate::Result<SelectionSurface> {
    let mut retained = Vec::new();
    for (symbol, extent) in &source.selection.retained {
        meter.node()?;
        retained.push(RetainedSymbol {
            symbol: symbol.clone(),
            extent: extent_name(*extent).to_owned(),
        });
    }
    let mut causes = Vec::new();
    for (visit, cause) in &source.selection.causes {
        meter.node()?;
        let (cause_name, from, from_extent, edge) = match cause {
            Cause::Root => ("root".to_owned(), None, None, None),
            Cause::Dependency { from, kind } => (
                "dependency".to_owned(),
                Some(from.symbol.clone()),
                Some(extent_name(from.extent).to_owned()),
                Some(kind.code().to_owned()),
            ),
        };
        causes.push(SelectionCause {
            symbol: visit.symbol.clone(),
            extent: extent_name(visit.extent).to_owned(),
            cause: cause_name,
            from,
            from_extent,
            edge,
        });
    }
    let mut fallbacks = Vec::new();
    for fallback in &source.selection.fallbacks {
        meter.node()?;
        fallbacks.push(SelectionFallback {
            source: fallback.source.clone(),
            target: fallback.target.clone(),
            reason: fallback_reason_name(fallback.reason).to_owned(),
        });
    }
    Ok(SelectionSurface {
        retained,
        causes,
        fallbacks,
    })
}

fn extent_name(extent: Extent) -> &'static str {
    match extent {
        Extent::Structure => "structure",
        Extent::Surface => "surface",
    }
}

fn fallback_reason_name(reason: FallbackReason) -> &'static str {
    match reason {
        FallbackReason::NotSelected => "not_selected",
        FallbackReason::Disabled => "disabled",
    }
}

fn source_callable_kind(
    source: &SourceSelection,
    fallback: CallableKind,
    path: &str,
    bound_path: &str,
    declaring_member: Option<String>,
    meter: &mut ManifestMeter<'_>,
) -> crate::Result<&'static str> {
    for name in [Some(bound_path), Some(path), declaring_member.as_deref()]
        .into_iter()
        .flatten()
    {
        meter.node()?;
        let Some(declaration) = source.inventory.declaration(name) else {
            continue;
        };
        let kind = match declaration.kind {
            DeclarationKind::Function(kind) | DeclarationKind::Method(kind) => kind,
            _ => continue,
        };
        return Ok(match kind {
            SourceCallableKind::Function => "function",
            SourceCallableKind::Closure => "closure",
            SourceCallableKind::Instance => "instance_method",
            SourceCallableKind::Class => "class_method",
            SourceCallableKind::Static => "static_method",
            SourceCallableKind::Constructor => "constructor",
            SourceCallableKind::Callable => "callable",
            SourceCallableKind::Unknown => "unknown",
        });
    }
    Ok(match fallback {
        CallableKind::Function => "function",
        CallableKind::Method => "method",
        CallableKind::Closure => "closure",
    })
}

fn actual_callable_surface(
    module: &Path,
    ident: &str,
    locations: &[syntax::common::function_definition::MemberLocation],
    items: &AstIndex<'_>,
    meter: &mut ManifestMeter<'_>,
) -> crate::Result<(Vec<String>, Vec<String>)> {
    use syntax::common::function_definition::MemberLocation;
    let module_path = module.to_rs();
    let mut paths = Vec::new();
    let mut exposures = Vec::new();
    for location in locations {
        meter.node()?;
        let item = match location {
            MemberLocation::Module => items.get("fn", &format!("{module_path}::{ident}")),
            MemberLocation::Trait(trait_ident) => items.get(
                "trait_fn",
                &format!("{module_path}::{trait_ident}::{ident}"),
            ),
            MemberLocation::Inherent { class, .. } => Some(require_inherent(
                items,
                &module_path,
                &class.to_string(),
                ident,
                meter,
            )?),
            MemberLocation::TraitImplementation { class, trait_ident } => {
                let mut found = None;
                for item in items.members(&module_path, &class.to_string(), ident) {
                    meter.node()?;
                    if item.kind == "impl_fn"
                        && item.trait_ident.as_deref() == Some(trait_ident.to_string().as_str())
                    {
                        found = Some(*item);
                        break;
                    }
                }
                found
            }
        }
        .ok_or_else(|| {
            missing_surface(&format!(
                "{module_path}::{ident} at {}",
                location_name(location)
            ))
        })?;
        meter.node()?;
        paths.push(item.path.clone());
        exposures.push(location_name(location));
    }
    paths.sort();
    paths.dedup();
    exposures.sort();
    exposures.dedup();
    Ok((paths, exposures))
}

fn location_name(location: &syntax::common::function_definition::MemberLocation) -> String {
    use syntax::common::function_definition::MemberLocation;
    match location {
        MemberLocation::Module => "module".to_owned(),
        MemberLocation::Inherent { class, .. } => format!("inherent::{class}"),
        MemberLocation::Trait(trait_ident) => format!("trait::{trait_ident}"),
        MemberLocation::TraitImplementation { class, trait_ident } => {
            format!("impl::{class}::{trait_ident}")
        }
    }
}

fn qualified(module_path: &[String], name: impl AsRef<str>) -> String {
    let name = name.as_ref();
    if module_path.is_empty() {
        name.to_owned()
    } else if name.is_empty() {
        module_path.join("::")
    } else {
        format!("{}::{name}", module_path.join("::"))
    }
}

fn append_path(path: &[String], segment: String) -> Vec<String> {
    let mut output = path.to_vec();
    output.push(segment);
    output
}

fn trait_header(item: &syn::ItemTrait) -> String {
    let (unsafety, auto_token, ident, generics, colon, bounds, where_clause) = (
        &item.unsafety,
        &item.auto_token,
        &item.ident,
        &item.generics,
        &item.colon_token,
        &item.supertraits,
        &item.generics.where_clause,
    );
    tokens(
        &quote::quote!(#unsafety #auto_token trait #ident #generics #colon #bounds #where_clause),
    )
}

fn impl_header(item: &syn::ItemImpl) -> String {
    let (defaultness, unsafety, generics, self_ty, where_clause) = (
        &item.defaultness,
        &item.unsafety,
        &item.generics,
        &item.self_ty,
        &item.generics.where_clause,
    );
    let trait_path = item
        .trait_
        .as_ref()
        .map(|(bang, path, for_token)| quote::quote!(#bang #path #for_token));
    tokens(&quote::quote!(#defaultness #unsafety impl #generics #trait_path #self_ty #where_clause))
}

fn generic_contract(generics: &syn::Generics) -> String {
    let where_clause = &generics.where_clause;
    tokens(&quote::quote!(#generics #where_clause))
}

fn tokens(value: &impl ToTokens) -> String {
    value.to_token_stream().to_string()
}

fn visibility(value: &syn::Visibility) -> String {
    let value = tokens(value);
    if value.is_empty() {
        "private".to_owned()
    } else {
        value
    }
}

fn docs(attrs: &[syn::Attribute]) -> Vec<String> {
    attrs
        .iter()
        .filter(|attribute| attribute.path().is_ident("doc"))
        .filter_map(|attribute| match &attribute.meta {
            syn::Meta::NameValue(value) => match &value.value {
                syn::Expr::Lit(expression) => match &expression.lit {
                    syn::Lit::Str(value) => Some(value.value()),
                    _ => None,
                },
                _ => None,
            },
            _ => None,
        })
        .collect()
}

fn derives(attrs: &[syn::Attribute]) -> Vec<String> {
    let mut output = Vec::new();
    for attribute in attrs {
        if !attribute.path().is_ident("derive") {
            continue;
        }
        let Ok(values) = attribute.parse_args_with(
            syn::punctuated::Punctuated::<syn::Path, syn::Token![,]>::parse_terminated,
        ) else {
            continue;
        };
        output.extend(values.into_iter().map(|value| tokens(&value)));
    }
    output.sort();
    output.dedup();
    output
}

fn repr(attrs: &[syn::Attribute]) -> Option<String> {
    attrs
        .iter()
        .find(|attribute| attribute.path().is_ident("repr"))
        .map(|attribute| {
            let value = tokens(&attribute.meta);
            value
                .strip_prefix("repr")
                .unwrap_or(&value)
                .trim()
                .trim_start_matches('(')
                .trim_end_matches(')')
                .trim()
                .to_owned()
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::resource::GenerationBudget;

    #[test]
    fn ast_contract_omits_function_bodies_but_keeps_public_const_values() {
        let budget = BudgetTracker::new(GenerationBudget {
            max_peak_rss_delta_bytes: None,
            ..GenerationBudget::default()
        });
        let mut meter = ManifestMeter::new(&budget);
        let file = syn::parse_file(
            r#"
            pub fn value<'py>(py: ::pyo3::Python<'py>, x: i32) -> i32 { if x == 1 { 2 } else { 3 } }
            pub const ANSWER: i32 = 42;
            "#,
        )
        .unwrap();
        let mut items = Vec::new();
        collect_items(&file.items, &[], &mut items, &mut meter).unwrap();
        let function = items.iter().find(|item| item.kind == "fn").unwrap();
        assert_eq!(
            function.signature.as_deref(),
            Some("fn value < 'py > (py : :: pyo3 :: Python < 'py > , x : i32) -> i32")
        );
        assert!(!function.signature.as_deref().unwrap().contains("if x"));
        let constant = items.iter().find(|item| item.kind == "const").unwrap();
        assert_eq!(constant.value.as_deref(), Some("42"));
    }

    #[test]
    fn ast_contract_retains_where_clauses_unsafety_and_associated_type_bounds() {
        let file = syn::parse_file(
            r#"
            pub struct Wrapper<T> where T: Copy { value: T }
            pub enum Choice<T> where T: Clone { Value(T) }
            pub type Alias<T> where T: Copy = Wrapper<T>;
            pub unsafe trait Contract<T> where T: Send {
                /// separate docs
                type Value<'a>: Clone = &'a T where Self: 'a;
            }
            unsafe impl<T> Contract<T> for Wrapper<T> where T: Copy + Send {
                type Value<'a> = &'a T where Self: 'a;
            }
        "#,
        )
        .unwrap();
        let budget = BudgetTracker::new(GenerationBudget {
            max_peak_rss_delta_bytes: None,
            ..GenerationBudget::default()
        });
        let mut meter = ManifestMeter::new(&budget);
        let mut items = Vec::new();
        collect_items(&file.items, &[], &mut items, &mut meter).unwrap();
        for kind in [
            "struct",
            "enum",
            "type_alias",
            "trait",
            "impl",
            "trait_type",
            "impl_type",
        ] {
            let item = items.iter().find(|item| item.kind == kind).unwrap();
            assert!(
                item.signature.as_deref().unwrap().contains("where"),
                "{kind}"
            );
        }
        for kind in ["trait", "impl"] {
            assert!(
                items
                    .iter()
                    .find(|item| item.kind == kind)
                    .unwrap()
                    .signature
                    .as_deref()
                    .unwrap()
                    .starts_with("unsafe ")
            );
        }
        let associated = items.iter().find(|item| item.kind == "trait_type").unwrap();
        let signature = associated.signature.as_deref().unwrap();
        assert!(signature.contains(": Clone"));
        assert!(signature.contains("= & 'a T"));
        assert!(!signature.contains("separate docs"));
        assert_eq!(associated.docs, [" separate docs"]);
        assert_eq!(associated.target.as_deref(), Some("& 'a T"));
    }

    #[test]
    fn empty_semantic_surface_has_a_canonical_encoding() {
        let budget = BudgetTracker::new(GenerationBudget {
            max_peak_rss_delta_bytes: None,
            ..GenerationBudget::default()
        });
        let manifest = SemanticManifest {
            generator_version: env!("CARGO_PKG_VERSION"),
            requested: SelectionProfile {
                roots: vec!["x".to_owned()],
                referenced_types: "include".to_owned(),
                config: Config::default(),
                call_builders: false,
                type_families: None,
            },
            selected_model: "single".to_owned(),
            effective_features: Vec::new(),
            acquisition: AcquisitionCompleteness {
                complete: true,
                source_kind: "external_ir".to_owned(),
                provenance: vec!["test".to_owned()],
            },
            producer: None,
            source: SourceIdentity {
                input_hashes: Vec::new(),
                transport_sha256: None,
                transport_bytes: None,
            },
            operation_id: Some("op:test".to_owned()),
            rust: RustArtifactIdentity {
                sha256: "00".repeat(32),
                bytes: 0,
            },
            interfaces: Vec::new(),
            wrappers: Vec::new(),
            enums: Vec::new(),
            properties: Vec::new(),
            callables: Vec::new(),
            builders: Vec::new(),
            exports: Vec::new(),
            aliases: Vec::new(),
            selection: SelectionSurface {
                retained: Vec::new(),
                causes: Vec::new(),
                fallbacks: Vec::new(),
            },
            precision: None,
        };
        assert_ne!((manifest.canonical_bytes(&budget).unwrap()).len(), 0);
    }
}
