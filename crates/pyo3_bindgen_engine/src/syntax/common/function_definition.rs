use crate::annotation::CallableKind;
use crate::planning::Path;
use crate::typing::into_rs::LoweredType;
use std::rc::Rc;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum MemberKind {
    Callable(CallableKind),
    Getter,
    Setter,
}

#[derive(Debug, Clone)]
pub(crate) enum SignatureResult {
    Lowered(LoweredType),
    /// Constructors emit Self regardless of their Python return annotation.
    Constructor,
    /// Property assignment emits unit; fset's return annotation is not its result.
    Setter,
}

impl SignatureResult {
    /// The lowered Rust result, when this signature has one.
    pub(crate) const fn lowered(&self) -> Option<&LoweredType> {
        match self {
            Self::Lowered(lowered) => Some(lowered),
            Self::Constructor | Self::Setter => None,
        }
    }
}

#[derive(Debug, Clone)]
// These private observations feed the selected-result analysis API.
pub(crate) struct Signature {
    /// Legacy model path. The containing emission supplies the actual bound owner.
    pub(crate) member: Path,
    pub(crate) kind: MemberKind,
    pub(crate) ident: syn::Ident,
    /// Whether the emitted callable requires an instance receiver.
    pub(crate) receiver: bool,
    /// Source overload ordinal, absent for ordinary callables and properties.
    pub(crate) signature_ordinal: Option<usize>,
    /// Finalized parameter order; acquisition facts map this to original ordinals.
    pub(crate) parameters: Vec<(syn::Ident, LoweredType)>,
    pub(crate) result: SignatureResult,
    pub(crate) call_builder: Option<super::super::call_builder::CallShape>,
}

/// Whether an emitted argument type uses argument-position `impl Trait`.
/// This reads the already-lowered parameter type before method emission; Python
/// annotation spellings do not reliably identify anonymous Rust generics.
pub(crate) fn lowered_type_is_impl_trait(lowered: &LoweredType) -> bool {
    lowered.argument_impl_trait
}

#[derive(Debug, Clone)]
pub(crate) enum MemberLocation {
    Module,
    Inherent {
        class: syn::Ident,
        /// Present only for an actual emitted forwarding method.
        delegate: Option<proc_macro2::TokenStream>,
    },
    Trait(syn::Ident),
    TraitImplementation {
        class: syn::Ident,
        trait_ident: syn::Ident,
    },
}

#[derive(Debug, Clone)]
pub(crate) struct EmittedSignature {
    pub(crate) bound_member: Path,
    /// Actual Rust module containing a nested class signature, when it differs from
    /// the owning Python module.
    pub(crate) rust_module: Option<String>,
    /// Existing live hierarchy observation; None when acquisition did not capture it.
    pub(crate) declaring_class: Option<Path>,
    pub(crate) signature: Rc<Signature>,
    pub(crate) locations: Vec<MemberLocation>,
}

impl EmittedSignature {
    pub(crate) fn module(signature: Rc<Signature>) -> Self {
        Self {
            bound_member: signature.member.clone(),
            rust_module: None,
            declaring_class: None,
            signature,
            locations: vec![MemberLocation::Module],
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ExportKind {
    Import,
    Prelude,
}

/// One actual pub-use edge. Module aliases remain finite edges, not expanded paths.
#[derive(Debug, Clone)]
pub(crate) struct ExportDecision {
    pub(crate) origin: Path,
    pub(crate) target: Path,
    pub(crate) kind: ExportKind,
}

#[derive(Debug, Clone)]
pub(crate) struct TypeAliasDecision {
    pub(crate) member: Path,
    pub(crate) ident: syn::Ident,
    pub(crate) rust_type: proc_macro2::TokenStream,
}

#[derive(Debug, Clone)]
pub(crate) struct ModuleSignatures {
    /// The actual sanitized Rust module path already computed by module emission.
    pub(crate) module: Path,
    pub(crate) signatures: Vec<EmittedSignature>,
    /// Builder records retained only for the private semantic-manifest collector.
    ///
    /// These are appended at the successful builder-emission sites, after helper and
    /// entry identifiers have been allocated and `CallShape::emit` has accepted the
    /// finalized signature. Reservations and validation-only ancestor walks do not enter
    /// this list.
    pub(crate) builders: Vec<BuilderDecision>,
    pub(crate) exports: Vec<ExportDecision>,
    pub(crate) type_aliases: Vec<TypeAliasDecision>,
}

#[derive(Debug, Clone)]
pub(crate) struct BuilderDecision {
    /// Python member identity bound by this emitted builder.
    pub(crate) bound_member: Path,
    /// Finalized source signature. The call shape retains Python parameter kinds/defaults.
    pub(crate) signature: Rc<Signature>,
    /// Allocated helper struct identifier.
    pub(crate) type_ident: syn::Ident,
    /// Allocated builder entry function identifier.
    pub(crate) entry_ident: syn::Ident,
    /// Additional Rust namespace segments for a nested class builder.
    pub(crate) rust_module_segments: Vec<String>,
    /// Concrete class owning the entry, or `None` for a module function.
    pub(crate) class: Option<syn::Ident>,
    /// Actual trait/inherent/module exposures emitted for the entry.
    pub(crate) locations: Vec<MemberLocation>,
    /// Allocated setter identifiers, including collision suffixes.
    pub(crate) setters: Vec<syn::Ident>,
    /// Python parameter shape used by the builder, including requiredness after
    /// variadic/default handling.
    pub(crate) parameters: Vec<super::super::call_builder::BuilderParameter>,
    /// Dispatcher used by the actual emitted builder body. Inherited concrete
    /// forwarders retain their rewritten receiver dispatcher here without changing
    /// the shared source signature.
    pub(crate) dispatcher: proc_macro2::TokenStream,
}

#[derive(Clone)]
pub(crate) enum FunctionImplementation {
    Function(proc_macro2::TokenStream, Vec<Rc<Signature>>),
    Method(TraitMethod),
}

impl FunctionImplementation {
    /// Module-level function tokens and signatures, or `None` for a trait method.
    pub(crate) fn into_function(self) -> Option<(proc_macro2::TokenStream, Vec<Rc<Signature>>)> {
        match self {
            Self::Function(generated, observed) => Some((generated, observed)),
            Self::Method(_) => None,
        }
    }

    pub(crate) fn empty_function() -> Self {
        Self::Function(proc_macro2::TokenStream::new(), Vec::new())
    }

    pub(crate) fn empty_method() -> Self {
        Self::Method(TraitMethod::empty())
    }
}

#[derive(Clone, Default)]
pub(crate) struct TraitMethod {
    pub(crate) trait_fn: proc_macro2::TokenStream,
    pub(crate) impl_fn: proc_macro2::TokenStream,
    /// External-IR path only: the data needed to emit an inherent forwarder for
    /// this member on the owning newtype. Empty on the live path and for members
    /// that produce no callable trait method. See [`Forwarder`] and the inherent
    /// forwarder emission in `Class::generate`.
    pub(crate) forwarders: Vec<Forwarder>,
    pub(crate) signatures: Vec<Rc<Signature>>,
}

impl TraitMethod {
    pub(crate) fn empty() -> Self {
        Self::default()
    }
}

/// One inherent `pub fn` to emit on a generated newtype, delegating to a trait
/// method of the same name through UFCS.
///
/// An inherent method takes resolution precedence over every in-scope trait
/// method of the same name for a concrete receiver, so emitting exactly one of
/// these per callable name makes a call unambiguous no matter how many `*Methods`
/// traits the caller imports. The body is pure `<Self as SomeMethods>::ident(...)`
/// and never names the generic root accessor, so it is sound in a concrete impl.
#[derive(Clone)]
pub(crate) struct Forwarder {
    /// The Rust method identifier, identical to the trait method it forwards to.
    pub(crate) ident: syn::Ident,
    /// The parameter list after `&self, py`, e.g. `p_a: T, p_b: U` (may be empty).
    pub(crate) params: proc_macro2::TokenStream,
    /// The forwarded argument list, e.g. `p_a, p_b` (may be empty).
    pub(crate) args: proc_macro2::TokenStream,
    /// The return type inside `::pyo3::PyResult<...>`.
    pub(crate) return_type: proc_macro2::TokenStream,
    /// Shared with its declaration; validation-only copies never enter final results.
    pub(crate) signature: Rc<Signature>,
}
