//! Exhaustive shared callable and parameter vocabulary for producer wire fixtures.
use super::{FunctionKindIr, MethodKindIr, ParameterKindIr};

pub fn method_name(kind: MethodKindIr) -> &'static str {
    match kind {
        MethodKindIr::Instance => "instance",
        MethodKindIr::Class => "class",
        MethodKindIr::Static => "static",
        MethodKindIr::Constructor => "constructor",
        MethodKindIr::Callable => "callable",
        MethodKindIr::Unknown => "unknown",
    }
}

pub fn function_name(kind: &FunctionKindIr) -> &'static str {
    match kind {
        FunctionKindIr::Function => "function",
        FunctionKindIr::Closure => "closure",
        FunctionKindIr::Method { method_type } => method_name(*method_type),
    }
}

pub fn kinds() -> Vec<FunctionKindIr> {
    let mut kinds = vec![FunctionKindIr::Function, FunctionKindIr::Closure];
    kinds.extend(
        [
            MethodKindIr::Instance,
            MethodKindIr::Class,
            MethodKindIr::Static,
            MethodKindIr::Constructor,
            MethodKindIr::Callable,
        ]
        .into_iter()
        .map(|method_type| FunctionKindIr::Method { method_type }),
    );
    kinds
}

pub fn parameter_kinds() -> [ParameterKindIr; 5] {
    [
        ParameterKindIr::PositionalOnly,
        ParameterKindIr::PositionalOrKeyword,
        ParameterKindIr::VarPositional,
        ParameterKindIr::KeywordOnly,
        ParameterKindIr::VarKeyword,
    ]
}

pub fn parameter_name(kind: ParameterKindIr) -> &'static str {
    match kind {
        ParameterKindIr::PositionalOnly => "positional_only",
        ParameterKindIr::PositionalOrKeyword => "positional_or_keyword",
        ParameterKindIr::VarPositional => "var_positional",
        ParameterKindIr::KeywordOnly => "keyword_only",
        ParameterKindIr::VarKeyword => "var_keyword",
    }
}
