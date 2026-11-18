use super::{Ident, Path};
use crate::annotation::{CallableKind, CallableObservations};
use crate::typing::Type;

mod annotations;
mod generate;
mod ir;
mod parameters;
mod parse;
mod signature;
#[cfg(test)]
mod tests;

use crate::resource::StructuralResources;
pub(crate) use parse::literal_spelling_has_local_shadow;

#[derive(Debug, Clone, PartialEq, Eq, Hash, serde::Serialize)]
pub(crate) struct Function {
    pub(crate) name: Path,
    pub(crate) typ: FunctionType,
    pub(super) parameters: Vec<Parameter>,
    pub(super) return_annotation: Type,
    pub(super) docstring: Option<String>,
}

#[derive(Clone)]
pub(crate) struct FunctionGenerationPolicy<'a> {
    pub(crate) call_builders: bool,
    pub(crate) explicit_none: bool,
    pub(crate) observations: Option<&'a CallableObservations>,
    pub(crate) signature_ordinal: Option<usize>,
    pub(crate) rust_name_override: Option<syn::Ident>,
    /// Opt-in emission-only raw coroutine handle result for metadata-marked IR callables.
    pub(crate) async_return_handle: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum CallableObjectProjection {
    Disabled,
    Enabled,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, serde::Serialize)]
pub(crate) enum FunctionType {
    Function,
    Method { class_path: Path, typ: MethodType },
    Closure,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, serde::Serialize)]
pub(crate) enum MethodType {
    InstanceMethod,
    ClassMethod,
    StaticMethod,
    Constructor,
    Callable,
    Unknown,
}

/// The safe suffix for a parameter's `p_`-prefixed local Rust binding: the
/// parameter's Rust-side spelling (`Ident::as_rs`) with any `r#` keyword-escape
/// prefix stripped. Always derived from `as_rs()`, never `as_py()`, so a
/// diverging Python-name override (see `Ident::with_rs_override`, used for a
/// keyword-only parameter literally named `_`) cannot leak into -- or break the
/// collision-avoidance uniqueness of -- the generated local variable name.
fn param_binding_suffix(name: &Ident) -> &str {
    name.as_rs().strip_prefix("r#").unwrap_or(name.as_rs())
}

impl Function {
    pub(crate) fn annotation_kind(&self) -> CallableKind {
        match self.typ {
            FunctionType::Function => CallableKind::Function,
            FunctionType::Closure => CallableKind::Closure,
            FunctionType::Method { .. } => CallableKind::Method,
        }
    }

    pub(crate) fn resource_shape(&self) -> StructuralResources {
        let (return_nodes, return_depth) = self.return_annotation.resource_shape();
        let mut resources = StructuralResources {
            definitions: 1,
            recursion_depth: return_depth,
            model_nodes: 1 + return_nodes,
        };
        for parameter in &self.parameters {
            let (nodes, depth) = parameter.annotation.resource_shape();
            resources.model_nodes += 1 + nodes;
            resources.recursion_depth = resources.recursion_depth.max(depth);
        }
        resources
    }

    /// Python object path resolved when this callable is emitted.
    pub(crate) fn import_path(&self) -> Path {
        match &self.typ {
            FunctionType::Function | FunctionType::Closure => self
                .name
                .parent()
                .expect("a module-level function path includes its module"),
            FunctionType::Method { class_path, .. } => class_path.clone(),
        }
    }

    /// Whether this function's signature (parameters or return) references a
    /// collection-protocol type that lowers to the generic `PyCollection<T>` wrapper.
    pub(crate) fn mentions_collection(&self) -> bool {
        self.return_annotation.mentions_collection()
            || self
                .parameters
                .iter()
                .any(|param| param.annotation.mentions_collection())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, serde::Serialize)]
pub(super) struct Parameter {
    pub(super) name: Ident,
    pub(super) kind: ParameterKind,
    pub(super) annotation: Type,
    pub(super) has_default: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize)]
pub(crate) enum ParameterKind {
    PositionalOnly,
    PositionalOrKeyword,
    VarPositional,
    KeywordOnly,
    VarKeyword,
}
