//! Static planning and Rust type emission for typed `NumPy` array annotations.
//!
//! This module deliberately has no dependency on Python or on annotation acquisition. The
//! caller is responsible for supplying a normalized annotation spelling and for preserving local
//! type precedence before invoking this planner.

use proc_macro2::TokenStream;
use quote::{format_ident, quote};

/// The position in which a typed array is emitted.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum TypePosition {
    /// A result or other owned Python handle.
    Owned,
    /// A direct function parameter, represented as a borrowed Python handle.
    Borrowed,
}

/// A statically known `NumPy` element type.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Scalar {
    Bool,
    I8,
    I16,
    I32,
    I64,
    U8,
    U16,
    U32,
    U64,
    F32,
    F64,
}

/// Why an annotation could not be lowered to a typed, fixed-rank array.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Fallback {
    FeatureDisabled,
    UnsupportedAnnotation,
    UnknownDtype,
    UnknownRank,
    UnsupportedRank,
    UnsupportedShape,
}

/// A dtype/rank mapping for one static `numpy.ndarray` annotation.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct TypedArrayPlan {
    pub(crate) scalar: Scalar,
    pub(crate) rank: u8,
}

impl TypedArrayPlan {
    /// Emit `Bound<'py, numpy::PyArrayN<T>>`, or its borrowed parameter form.
    #[must_use]
    pub(crate) fn emit(self, position: TypePosition) -> TokenStream {
        let rank = format_ident!("PyArray{}", self.rank);
        let scalar = match self.scalar {
            Scalar::Bool => quote!(::core::primitive::bool),
            Scalar::I8 => quote!(::core::primitive::i8),
            Scalar::I16 => quote!(::core::primitive::i16),
            Scalar::I32 => quote!(::core::primitive::i32),
            Scalar::I64 => quote!(::core::primitive::i64),
            Scalar::U8 => quote!(::core::primitive::u8),
            Scalar::U16 => quote!(::core::primitive::u16),
            Scalar::U32 => quote!(::core::primitive::u32),
            Scalar::U64 => quote!(::core::primitive::u64),
            Scalar::F32 => quote!(::core::primitive::f32),
            Scalar::F64 => quote!(::core::primitive::f64),
        };
        match position {
            TypePosition::Owned => quote!(::pyo3::Bound<'py, ::numpy::#rank<#scalar>>),
            TypePosition::Borrowed => quote!(&::pyo3::Bound<'py, ::numpy::#rank<#scalar>>),
        }
    }
}

/// Resolve a normalized static `NumPy` annotation, or explain why it must use the existing
/// fallback. This parser intentionally recognizes only the fully qualified canonical spelling;
/// namespace and alias normalization belongs to the acquisition/integration layer.
pub(crate) fn plan_static(
    annotation: &str,
    feature_enabled: bool,
) -> Result<TypedArrayPlan, Fallback> {
    if !feature_enabled {
        return Err(Fallback::FeatureDisabled);
    }

    let Some((base, arguments)) = generic(annotation.trim()) else {
        return Err(Fallback::UnsupportedAnnotation);
    };
    if base != "numpy.ndarray" {
        return Err(Fallback::UnsupportedAnnotation);
    }
    let arguments = split_top_level(arguments).ok_or(Fallback::UnsupportedAnnotation)?;
    if arguments.len() != 2 {
        return Err(Fallback::UnsupportedAnnotation);
    }

    let rank = parse_shape(arguments[0])?;
    let Some((dtype_base, dtype_args)) = generic(arguments[1]) else {
        return Err(Fallback::UnknownDtype);
    };
    if dtype_base != "numpy.dtype" {
        return Err(Fallback::UnknownDtype);
    }
    let dtype_args = split_top_level(dtype_args).ok_or(Fallback::UnknownDtype)?;
    if dtype_args.len() != 1 {
        return Err(Fallback::UnknownDtype);
    }
    let scalar = parse_scalar(dtype_args[0]).ok_or(Fallback::UnknownDtype)?;
    Ok(TypedArrayPlan { scalar, rank })
}

#[must_use]
fn parse_scalar(source: &str) -> Option<Scalar> {
    Some(match source.trim() {
        "numpy.bool_" => Scalar::Bool,
        "numpy.int8" => Scalar::I8,
        "numpy.int16" => Scalar::I16,
        "numpy.int32" => Scalar::I32,
        "numpy.int64" => Scalar::I64,
        "numpy.uint8" => Scalar::U8,
        "numpy.uint16" => Scalar::U16,
        "numpy.uint32" => Scalar::U32,
        "numpy.uint64" => Scalar::U64,
        "numpy.float32" => Scalar::F32,
        "numpy.float64" => Scalar::F64,
        _ => return None,
    })
}

fn parse_shape(source: &str) -> Result<u8, Fallback> {
    let Some((base, arguments)) = generic(source.trim()) else {
        return Err(Fallback::UnknownRank);
    };
    if base != "tuple" && base != "typing.Tuple" {
        return Err(Fallback::UnknownRank);
    }
    let dimensions = arguments.trim();
    if dimensions.is_empty() || dimensions == "..." {
        return Err(Fallback::UnknownRank);
    }
    // Python spells the fixed zero-dimensional shape as tuple[()].
    if dimensions == "()" {
        return Ok(0);
    }
    let dimensions = dimensions.strip_suffix(',').unwrap_or(dimensions).trim();
    let entries = split_top_level(dimensions).ok_or(Fallback::UnsupportedShape)?;
    if entries.is_empty() {
        return Err(Fallback::UnknownRank);
    }
    if entries.iter().any(|entry| !is_dimension(entry)) {
        return Err(Fallback::UnknownRank);
    }
    if entries.len() > 6 {
        return Err(Fallback::UnsupportedRank);
    }
    u8::try_from(entries.len()).map_err(|_| Fallback::UnsupportedRank)
}

#[must_use]
fn is_dimension(source: &str) -> bool {
    let source = source.trim();
    if source == "int" || source == "builtins.int" {
        return true;
    }
    if source.bytes().all(|byte| byte.is_ascii_digit()) && !source.is_empty() {
        return true;
    }
    let Some((base, arguments)) = generic(source) else {
        return false;
    };
    if base != "Literal" && base != "typing.Literal" {
        return false;
    }
    let Some(arguments) = split_top_level(arguments) else {
        return false;
    };
    !arguments.is_empty()
        && arguments.iter().all(|value| {
            let value = value.trim();
            !value.is_empty() && value.bytes().all(|byte| byte.is_ascii_digit())
        })
}

#[must_use]
fn generic(source: &str) -> Option<(&str, &str)> {
    let source = source.trim();
    let open = source.find('[')?;
    if !source.ends_with(']') {
        return None;
    }
    let base = source[..open].trim();
    if base.is_empty() {
        return None;
    }
    let arguments = &source[open + 1..source.len() - 1];
    // Ensure the final bracket closes this generic, not a nested subexpression.
    if matching_close(source, open)? != source.len() - 1 {
        return None;
    }
    Some((base, arguments))
}

#[must_use]
fn matching_close(source: &str, open: usize) -> Option<usize> {
    let mut depth = 0usize;
    let indexed_bytes_from_open = source.bytes().enumerate().skip(open);
    for (index, byte) in indexed_bytes_from_open {
        match byte {
            b'[' => depth += 1,
            b']' => {
                depth = depth.checked_sub(1)?;
                if depth == 0 {
                    return Some(index);
                }
            }
            _ => {}
        }
    }
    None
}

#[must_use]
fn split_top_level(source: &str) -> Option<Vec<&str>> {
    let mut parts = Vec::new();
    let mut depth = 0usize;
    let mut start = 0usize;
    for (index, byte) in source.bytes().enumerate() {
        match byte {
            b'[' | b'(' => depth += 1,
            b']' | b')' => {
                depth = depth.checked_sub(1)?;
            }
            b',' if depth == 0 => {
                let part = source[start..index].trim();
                if part.is_empty() {
                    return None;
                }
                parts.push(part);
                start = index + 1;
            }
            _ => {}
        }
    }
    if depth != 0 {
        return None;
    }
    let tail = source[start..].trim();
    if !tail.is_empty() {
        parts.push(tail);
    }
    Some(parts)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plans_canonical_dtype_and_fixed_tuple_ranks() {
        let plan = plan_static(
            "numpy.ndarray[tuple[int, Literal[3]], numpy.dtype[numpy.float32]]",
            true,
        )
        .unwrap();
        assert_eq!(
            plan,
            TypedArrayPlan {
                scalar: Scalar::F32,
                rank: 2
            }
        );
        assert_eq!(
            plan.emit(TypePosition::Owned).to_string(),
            ":: pyo3 :: Bound < 'py , :: numpy :: PyArray2 < :: core :: primitive :: f32 >>"
        );
        assert_eq!(
            plan.emit(TypePosition::Borrowed).to_string(),
            "& :: pyo3 :: Bound < 'py , :: numpy :: PyArray2 < :: core :: primitive :: f32 >>"
        );
        assert_eq!(
            plan_static(
                "numpy.ndarray[typing.Tuple[Literal[2], Literal[3],], numpy.dtype[numpy.float32]]",
                true,
            )
            .unwrap()
            .rank,
            2
        );
    }

    #[test]
    fn supports_zero_through_six_dimensions_and_scalar_set() {
        for (shape, rank) in [
            ("tuple[()]", 0),
            ("tuple[int]", 1),
            ("tuple[int, int]", 2),
            ("tuple[int, int, int]", 3),
            ("tuple[int, int, int, int]", 4),
            ("tuple[int, int, int, int, int]", 5),
            ("tuple[int, int, int, int, int, int]", 6),
        ] {
            let source = format!("numpy.ndarray[{shape}, numpy.dtype[numpy.int8]]");
            assert_eq!(plan_static(&source, true).unwrap().rank, rank);
        }
        for dtype in [
            "bool_", "int8", "int16", "int32", "int64", "uint8", "uint16", "uint32", "uint64",
            "float32", "float64",
        ] {
            let source = format!("numpy.ndarray[tuple[int], numpy.dtype[numpy.{dtype}]]");
            assert!(plan_static(&source, true).is_ok(), "{dtype}");
        }
    }

    #[test]
    fn reports_fallback_for_disabled_unknown_and_unsupported_facts() {
        let known = "numpy.ndarray[tuple[int], numpy.dtype[numpy.float32]]";
        assert_eq!(plan_static(known, false), Err(Fallback::FeatureDisabled));
        assert_eq!(
            plan_static(
                "numpy.ndarray[tuple[int], numpy.dtype[numpy.complex64]]",
                true
            ),
            Err(Fallback::UnknownDtype)
        );
        assert_eq!(
            plan_static(
                "numpy.ndarray[tuple[int, ...], numpy.dtype[numpy.float32]]",
                true
            ),
            Err(Fallback::UnknownRank)
        );
        assert_eq!(
            plan_static(
                "numpy.ndarray[tuple[int, int, int, int, int, int, int], numpy.dtype[numpy.float32]]",
                true
            ),
            Err(Fallback::UnsupportedRank)
        );
        assert_eq!(
            plan_static(
                "numpy.ndarray[tuple[int], numpy.dtype[numpy.float32]]",
                true
            )
            .unwrap()
            .rank,
            1
        );
        assert_eq!(
            plan_static("numpy.typing.NDArray[numpy.float32]", true),
            Err(Fallback::UnsupportedAnnotation)
        );
    }
}
