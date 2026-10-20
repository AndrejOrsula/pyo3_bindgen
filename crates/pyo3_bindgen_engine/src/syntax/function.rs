use super::{Ident, Path};
use crate::{
    annotation::{CallableKind, CallableObservations},
    planning::Type,
};

mod annotations;
mod generate;
mod ir;
mod parameters;
mod parse;
mod signature;
#[cfg(test)]
mod tests;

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

pub(crate) fn literal_spelling_has_local_shadow(
    spelling: &str,
    local_types: &super::LocalTypes,
) -> bool {
    let mut chars = spelling.char_indices().peekable();
    let mut quote = None;
    let mut escaped = false;
    let mut previous_non_whitespace = None;
    while let Some((index, character)) = chars.next() {
        if let Some(active_quote) = quote {
            if escaped {
                escaped = false;
            } else if character == '\\' {
                escaped = true;
            } else if character == active_quote {
                quote = None;
            }
            continue;
        }
        if matches!(character, '\'' | '"') {
            quote = Some(character);
            previous_non_whitespace = Some(character);
            continue;
        }
        if character == '_' || character.is_alphabetic() {
            let start = index;
            let mut end = index + character.len_utf8();
            while let Some((next_index, next)) =
                chars.next_if(|(_, next)| *next == '_' || next.is_alphanumeric())
            {
                end = next_index + next.len_utf8();
            }
            let token = &spelling[start..end];
            let followed_by_dot =
                spelling[end..].chars().find(|next| !next.is_whitespace()) == Some('.');
            let unqualified = previous_non_whitespace != Some('.') && !followed_by_dot;
            if unqualified
                && matches!(
                    token,
                    "Literal" | "Union" | "Optional" | "int" | "bool" | "str"
                )
                && local_types.get(&Path::from_py(token)).is_some()
            {
                return true;
            }
            previous_non_whitespace = token.chars().last();
        } else if !character.is_whitespace() {
            previous_non_whitespace = Some(character);
        }
    }
    false
}

impl Function {
    pub(crate) fn annotation_kind(&self) -> CallableKind {
        match self.typ {
            FunctionType::Function => CallableKind::Function,
            FunctionType::Closure => CallableKind::Closure,
            FunctionType::Method { .. } => CallableKind::Method,
        }
    }

    pub(crate) fn resource_shape(&self) -> crate::resource::StructuralResources {
        let (return_nodes, return_depth) = self.return_annotation.resource_shape();
        let mut resources = crate::resource::StructuralResources {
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

#[derive(Debug, Clone, serde::Serialize)]
pub(super) struct Parameter {
    pub(super) name: Ident,
    pub(super) kind: ParameterKind,
    pub(super) annotation: Type,
    pub(super) has_default: bool,
}

impl PartialEq for Parameter {
    fn eq(&self, other: &Self) -> bool {
        self.name == other.name
            && self.kind == other.kind
            && self.annotation == other.annotation
            && self.has_default == other.has_default
    }
}

impl Eq for Parameter {}

impl std::hash::Hash for Parameter {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.name.hash(state);
        self.kind.hash(state);
        self.annotation.hash(state);
        self.has_default.hash(state);
    }
}

impl FunctionType {
    /// Resolve a generic [`crate::schema::FunctionKindIr`] into a [`FunctionType`],
    /// supplying the owning class path for methods (ignored for free functions).
    pub(crate) fn from_ir_kind(
        kind: &crate::schema::FunctionKindIr,
        class_path: Option<&Path>,
    ) -> Self {
        use crate::schema::{FunctionKindIr, MethodKindIr};
        match kind {
            FunctionKindIr::Function => Self::Function,
            FunctionKindIr::Closure => Self::Closure,
            FunctionKindIr::Method { method_type } => Self::Method {
                class_path: class_path.cloned().unwrap_or_default(),
                typ: match method_type {
                    MethodKindIr::Instance => MethodType::InstanceMethod,
                    MethodKindIr::Class => MethodType::ClassMethod,
                    MethodKindIr::Static => MethodType::StaticMethod,
                    MethodKindIr::Constructor => MethodType::Constructor,
                    MethodKindIr::Callable => MethodType::Callable,
                    MethodKindIr::Unknown => MethodType::Unknown,
                },
            },
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize)]
pub(crate) enum ParameterKind {
    PositionalOnly,
    PositionalOrKeyword,
    VarPositional,
    KeywordOnly,
    VarKeyword,
}

impl TryFrom<u8> for ParameterKind {
    type Error = crate::PyBindgenError;

    fn try_from(kind: u8) -> Result<Self, Self::Error> {
        match kind {
            0 => Ok(Self::PositionalOnly),
            1 => Ok(Self::PositionalOrKeyword),
            2 => Ok(Self::VarPositional),
            3 => Ok(Self::KeywordOnly),
            4 => Ok(Self::VarKeyword),
            other => Err(crate::PyBindgenError::CodegenError(format!(
                "unsupported Python parameter kind {other} reported by `inspect.Parameter.kind`; \
                 expected 0-4 (positional-only, positional-or-keyword, var-positional, \
                 keyword-only, var-keyword). This can happen with a custom `__signature__`."
            ))),
        }
    }
}

impl From<crate::schema::ParameterKindIr> for ParameterKind {
    fn from(kind: crate::schema::ParameterKindIr) -> Self {
        use crate::schema::ParameterKindIr;
        match kind {
            ParameterKindIr::PositionalOnly => Self::PositionalOnly,
            ParameterKindIr::PositionalOrKeyword => Self::PositionalOrKeyword,
            ParameterKindIr::VarPositional => Self::VarPositional,
            ParameterKindIr::KeywordOnly => Self::KeywordOnly,
            ParameterKindIr::VarKeyword => Self::VarKeyword,
        }
    }
}
