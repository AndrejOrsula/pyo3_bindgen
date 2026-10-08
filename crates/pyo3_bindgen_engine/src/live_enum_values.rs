//! Bounded, opt-in acquisition of primitive enum member values.
//!
//! The caller supplies the ordered `__members__` snapshot and the value it already read for
//! each member. This leaf never invokes enum constructors or formats Python objects, and it
//! leaves open-enum policy to the caller.

use crate::{
    enum_metadata::{
        EnumFamily, EnumMember, EnumStorage, EnumValue, EnumValueEntry, FlagBoundary,
        FlagClassKind, MetadataSupport,
    },
    runtime_sentinels::{self, StdlibModule},
};
use pyo3::{
    exceptions::PyAttributeError,
    prelude::*,
    types::{PyInt, PyType},
};
use rustc_hash::{FxHashMap, FxHashSet};

const MAX_PATH_BYTES: usize = 4_096;
const MAX_MEMBER_NAME_BYTES: usize = 4_096;
const MAX_MEMBERS: usize = 100_000;

/// The opted-in interpretation requested by the live caller.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RequestedFamily {
    FlagBits,
    OpenInteger,
}

/// Standard enum shape observed from the snapshotted `enum` module.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum EnumClassShape {
    NotEnum,
    Enum,
    Flag(FlagClassKind),
}

/// Why a requested metadata family could not be represented without changing Python semantics.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum UnsupportedReason {
    NotEnum,
    FamilyClassMismatch,
    NonPrimitiveValue,
    IntegerOutOfRange,
    MixedIntegerRange,
    InvalidFlagBoundary,
    AliasValueMismatch,
    InvalidMemberName,
}

/// A bounded dimension that prevented complete acquisition.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum EnumValueLimit {
    PathBytes,
    MemberCount,
    MemberNameBytes,
}

/// One already-acquired ordered `__members__` item.
///
/// `member` identity distinguishes aliases from named combinations; `value` is the primitive
/// object already read by the ordinary enum parser. Keeping both handles alive also makes the
/// identity test safe for the full collection pass.
pub(crate) struct LiveEnumMember<'py> {
    pub(crate) name: String,
    pub(crate) member: Bound<'py, PyAny>,
    pub(crate) value: Bound<'py, PyAny>,
}

/// Complete result for one requested live enum family.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum LiveEnumValuesResult {
    Recognized {
        shape: EnumClassShape,
        entry: EnumValueEntry,
    },
    Unsupported {
        shape: EnumClassShape,
        reason: UnsupportedReason,
    },
    /// Python access or exact primitive extraction failed. Exception text is intentionally not
    /// retained because it is arbitrary user-controlled data.
    Unreadable,
    /// Acquisition is all-or-nothing: callers must not use a prefix of an oversized group.
    OverLimit {
        limit: EnumValueLimit,
        observed: usize,
        maximum: usize,
    },
}

/// Collect primitive enum facts from one caller-owned ordered member snapshot.
///
/// The caller must supply each member's primitive `.value` obtained during the existing enum
/// pass. This function never re-reads `.value`, invokes a constructor, calls `repr`/`str`, or
/// consults `_missing_`. `requested` is an explicit opt-in decision; class shape and values are
/// checked here, while open-enum detection remains caller-owned.
pub(crate) fn collect_live_enum_values<'py>(
    class: &Bound<'py, PyType>,
    path: &str,
    ordered_members: &[LiveEnumMember<'py>],
    requested: RequestedFamily,
) -> LiveEnumValuesResult {
    if path.len() > MAX_PATH_BYTES {
        return over_limit(EnumValueLimit::PathBytes, path.len(), MAX_PATH_BYTES);
    }
    if ordered_members.len() > MAX_MEMBERS {
        return over_limit(
            EnumValueLimit::MemberCount,
            ordered_members.len(),
            MAX_MEMBERS,
        );
    }
    for member in ordered_members {
        if member.name.len() > MAX_MEMBER_NAME_BYTES {
            return over_limit(
                EnumValueLimit::MemberNameBytes,
                member.name.len(),
                MAX_MEMBER_NAME_BYTES,
            );
        }
    }

    match collect(class, path, ordered_members, requested) {
        Ok(Ok((shape, entry))) => LiveEnumValuesResult::Recognized { shape, entry },
        Ok(Err(CollectFailure::Unsupported(shape, reason))) => {
            LiveEnumValuesResult::Unsupported { shape, reason }
        }
        Err(_) => LiveEnumValuesResult::Unreadable,
    }
}

enum CollectFailure {
    Unsupported(EnumClassShape, UnsupportedReason),
}

fn collect<'py>(
    class: &Bound<'py, PyType>,
    path: &str,
    ordered_members: &[LiveEnumMember<'py>],
    requested: RequestedFamily,
) -> PyResult<Result<(EnumClassShape, EnumValueEntry), CollectFailure>> {
    let shape = class_shape(class)?;
    if shape == EnumClassShape::NotEnum {
        return unsupported(shape, UnsupportedReason::NotEnum);
    }
    if (requested == RequestedFamily::FlagBits) != matches!(shape, EnumClassShape::Flag(_)) {
        return unsupported(shape, UnsupportedReason::FamilyClassMismatch);
    }
    if ordered_members.is_empty() {
        return unsupported(shape, UnsupportedReason::NonPrimitiveValue);
    }

    let boundary = match shape {
        EnumClassShape::Flag(_) => match flag_boundary(class)? {
            Ok(boundary) => Some(boundary),
            Err(reason) => return unsupported(shape, reason),
        },
        EnumClassShape::NotEnum | EnumClassShape::Enum => None,
    };

    let mut members = Vec::with_capacity(ordered_members.len());
    let mut canonical_by_identity = FxHashMap::<usize, (String, EnumValue)>::default();
    let mut member_names = FxHashSet::default();
    let mut all_i64 = true;
    let mut all_u64 = true;
    let mut any_i64 = false;

    for item in ordered_members {
        if item.name.is_empty() {
            return unsupported(shape, UnsupportedReason::InvalidMemberName);
        }
        if !member_names.insert(item.name.as_str()) {
            return unsupported(shape, UnsupportedReason::InvalidMemberName);
        }
        let identity = item.member.as_ptr() as usize;
        let value = match requested {
            RequestedFamily::FlagBits => match exact_unsigned(&item.value)? {
                Some(value) => EnumValue::Integer {
                    negative: false,
                    magnitude: value,
                },
                None if item.value.is_exact_instance_of::<PyInt>() => {
                    return unsupported(shape, UnsupportedReason::IntegerOutOfRange);
                }
                None => return unsupported(shape, UnsupportedReason::NonPrimitiveValue),
            },
            RequestedFamily::OpenInteger => match exact_integer(&item.value)? {
                Some((value, i64_value, u64_value)) => {
                    all_i64 &= i64_value.is_some();
                    all_u64 &= u64_value.is_some();
                    any_i64 |= i64_value.is_some();
                    value
                }
                None if item.value.is_exact_instance_of::<PyInt>() => {
                    return unsupported(shape, UnsupportedReason::IntegerOutOfRange);
                }
                None => return unsupported(shape, UnsupportedReason::NonPrimitiveValue),
            },
        };

        let alias_of =
            if let Some((canonical_name, canonical_value)) = canonical_by_identity.get(&identity) {
                if canonical_value != &value {
                    return unsupported(shape, UnsupportedReason::AliasValueMismatch);
                }
                Some(canonical_name.clone())
            } else {
                canonical_by_identity.insert(identity, (item.name.clone(), value.clone()));
                None
            };

        members.push(EnumMember {
            name: item.name.clone(),
            value,
            alias_of,
        });
    }

    let (family, storage, support) = match requested {
        RequestedFamily::FlagBits => {
            let EnumClassShape::Flag(class_kind) = shape else {
                unreachable!("flag request was checked against shape")
            };
            let boundary = boundary.expect("flag shape has a boundary");
            let support = if matches!(boundary, FlagBoundary::Conform | FlagBoundary::Eject) {
                MetadataSupport::UnsupportedBoundary
            } else {
                MetadataSupport::Supported
            };
            (
                EnumFamily::FlagBits {
                    class_kind,
                    boundary,
                },
                EnumStorage::U64,
                support,
            )
        }
        RequestedFamily::OpenInteger => {
            let storage = if all_i64 {
                EnumStorage::I64
            } else if all_u64 {
                EnumStorage::U64
            } else if any_i64 {
                return unsupported(shape, UnsupportedReason::MixedIntegerRange);
            } else {
                return unsupported(shape, UnsupportedReason::IntegerOutOfRange);
            };
            (EnumFamily::OpenInteger, storage, MetadataSupport::Supported)
        }
    };

    Ok(Ok((
        shape,
        EnumValueEntry {
            path: path.to_owned(),
            family,
            storage,
            members,
            support,
        },
    )))
}

fn unsupported<T>(
    shape: EnumClassShape,
    reason: UnsupportedReason,
) -> PyResult<Result<T, CollectFailure>> {
    Ok(Err(CollectFailure::Unsupported(shape, reason)))
}

fn class_shape(class: &Bound<'_, PyType>) -> PyResult<EnumClassShape> {
    let py = class.py();
    let enum_type = runtime_sentinels::attr(py, StdlibModule::Enum, "Enum")?;
    if !class.is_subclass(enum_type.as_any())? {
        return Ok(EnumClassShape::NotEnum);
    }
    // IntFlag is a Flag subclass, so test it first to preserve the requested shape.
    if let Some(int_flag) = runtime_sentinels::optional_attr(py, StdlibModule::Enum, "IntFlag")? {
        if class.is_subclass(int_flag.as_any())? {
            return Ok(EnumClassShape::Flag(FlagClassKind::IntFlag));
        }
    }
    if let Some(flag) = runtime_sentinels::optional_attr(py, StdlibModule::Enum, "Flag")? {
        if class.is_subclass(flag.as_any())? {
            return Ok(EnumClassShape::Flag(FlagClassKind::Flag));
        }
    }
    Ok(EnumClassShape::Enum)
}

fn flag_boundary(class: &Bound<'_, PyType>) -> PyResult<Result<FlagBoundary, UnsupportedReason>> {
    let py = class.py();
    let boundary = match class.getattr(pyo3::intern!(py, "_boundary_")) {
        Ok(boundary) => boundary,
        Err(error) if error.is_instance_of::<PyAttributeError>(py) => {
            let any_standard_boundary = ["STRICT", "KEEP", "CONFORM", "EJECT"]
                .into_iter()
                .try_fold(false, |found, name| {
                    Ok::<_, PyErr>(
                        found
                            || runtime_sentinels::optional_attr(py, StdlibModule::Enum, name)?
                                .is_some(),
                    )
                })?;
            return Ok(if any_standard_boundary {
                Err(UnsupportedReason::InvalidFlagBoundary)
            } else {
                Ok(FlagBoundary::Legacy)
            });
        }
        Err(error) => return Err(error),
    };

    for (name, value) in [
        ("STRICT", FlagBoundary::Strict),
        ("KEEP", FlagBoundary::Keep),
        ("CONFORM", FlagBoundary::Conform),
        ("EJECT", FlagBoundary::Eject),
    ] {
        if runtime_sentinels::optional_attr(py, StdlibModule::Enum, name)?
            .is_some_and(|sentinel| boundary.is(&sentinel))
        {
            return Ok(Ok(value));
        }
    }
    Ok(Err(UnsupportedReason::InvalidFlagBoundary))
}

fn exact_unsigned(value: &Bound<'_, PyAny>) -> PyResult<Option<u64>> {
    if !value.is_exact_instance_of::<PyInt>() {
        return Ok(None);
    }
    Ok(value.extract::<u64>().ok())
}

type ExactInteger = (EnumValue, Option<i64>, Option<u64>);

fn exact_integer(value: &Bound<'_, PyAny>) -> PyResult<Option<ExactInteger>> {
    if !value.is_exact_instance_of::<PyInt>() {
        return Ok(None);
    }
    let i64_value = value.extract::<i64>().ok();
    let u64_value = value.extract::<u64>().ok();
    let primitive = if let Some(n) = i64_value {
        EnumValue::Integer {
            negative: n < 0,
            magnitude: n.unsigned_abs(),
        }
    } else if let Some(n) = u64_value {
        EnumValue::Integer {
            negative: false,
            magnitude: n,
        }
    } else {
        return Ok(None);
    };
    Ok(Some((primitive, i64_value, u64_value)))
}

fn over_limit(limit: EnumValueLimit, observed: usize, maximum: usize) -> LiveEnumValuesResult {
    LiveEnumValuesResult::OverLimit {
        limit,
        observed,
        maximum,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::CString;

    fn inspect(source: &str, requested: RequestedFamily) -> PyResult<LiveEnumValuesResult> {
        Python::initialize();
        Python::attach(|py| {
            let globals = pyo3::types::PyDict::new(py);
            py.run(
                CString::new(source).unwrap().as_c_str(),
                Some(&globals),
                None,
            )?;
            let class = globals
                .get_item("E")?
                .expect("test enum exists")
                .cast_into::<PyType>()?;
            let members_map = class
                .getattr(pyo3::intern!(py, "__members__"))?
                .call_method0(pyo3::intern!(py, "items"))?;
            let mut members = Vec::new();
            for item in members_map.try_iter()? {
                let (name, member) = item.and_then(|item| {
                    let tuple = item.cast_into::<pyo3::types::PyTuple>()?;
                    Ok((tuple.get_item(0)?.extract::<String>()?, tuple.get_item(1)?))
                })?;
                let value = member.getattr(pyo3::intern!(py, "value"))?;
                members.push(LiveEnumMember {
                    name,
                    member,
                    value,
                });
            }
            Ok(collect_live_enum_values(
                &class, "sample.E", &members, requested,
            ))
        })
    }

    #[test]
    fn integer_aliases_use_member_identity_and_select_storage() {
        let result = inspect(
            "from enum import IntEnum\nclass E(IntEnum):\n A = -2\n ALIAS = -2\n B = 3",
            RequestedFamily::OpenInteger,
        )
        .unwrap();
        let LiveEnumValuesResult::Recognized { entry, .. } = result else {
            panic!("unexpected result: {result:?}");
        };
        assert_eq!(entry.storage, EnumStorage::I64);
        assert_eq!(entry.members[1].alias_of.as_deref(), Some("A"));
    }

    #[test]
    fn unsigned_open_integer_values_preserve_u64_and_reject_mixed_ranges() {
        let result = inspect(
            "from enum import Enum\nclass E(Enum):\n A = 2**63\n B = 2**64 - 1",
            RequestedFamily::OpenInteger,
        )
        .unwrap();
        let LiveEnumValuesResult::Recognized { entry, .. } = result else {
            panic!("unexpected result: {result:?}");
        };
        assert_eq!(entry.storage, EnumStorage::U64);
        assert_eq!(
            entry.members[1].value,
            EnumValue::Integer {
                negative: false,
                magnitude: u64::MAX
            }
        );

        let result = inspect(
            "from enum import Enum\nclass E(Enum):\n A = -1\n B = 2**63",
            RequestedFamily::OpenInteger,
        )
        .unwrap();
        assert!(matches!(
            result,
            LiveEnumValuesResult::Unsupported {
                reason: UnsupportedReason::MixedIntegerRange,
                ..
            }
        ));

        let result = inspect(
            "from enum import Enum\nclass E(Enum):\n A = 2**64",
            RequestedFamily::OpenInteger,
        )
        .unwrap();
        assert!(matches!(
            result,
            LiveEnumValuesResult::Unsupported {
                reason: UnsupportedReason::IntegerOutOfRange,
                ..
            }
        ));
    }

    #[test]
    fn flag_boundaries_and_named_combinations_are_retained() {
        let result = inspect(
            "from enum import IntFlag\nclass E(IntFlag):\n A = 1\n B = 2\n AB = 3",
            RequestedFamily::FlagBits,
        )
        .unwrap();
        let LiveEnumValuesResult::Recognized { entry, .. } = result else {
            panic!("unexpected result: {result:?}");
        };
        assert!(matches!(
            entry.family,
            EnumFamily::FlagBits {
                boundary: FlagBoundary::Legacy | FlagBoundary::Keep,
                ..
            }
        ));
        assert_eq!(entry.members.len(), 3);
        assert!(entry.members.iter().all(|member| member.alias_of.is_none()));
    }

    #[test]
    fn unsupported_flag_boundaries_remain_recognized_fallbacks() {
        let result = inspect(
            "import enum\nif hasattr(enum, 'CONFORM'):\n class E(enum.IntFlag, boundary=enum.CONFORM):\n  A = 1\nelse:\n class E(enum.IntFlag):\n  A = 1",
            RequestedFamily::FlagBits,
        )
        .unwrap();
        let LiveEnumValuesResult::Recognized { entry, .. } = result else {
            panic!("unexpected result: {result:?}");
        };
        let expected_support = if matches!(
            entry.family,
            EnumFamily::FlagBits {
                boundary: FlagBoundary::Conform,
                ..
            }
        ) {
            MetadataSupport::UnsupportedBoundary
        } else {
            MetadataSupport::Supported
        };
        assert_eq!(entry.support, expected_support);

        let result = inspect(
            "from enum import IntFlag\nclass E(IntFlag):\n A = -1",
            RequestedFamily::FlagBits,
        )
        .unwrap();
        assert!(matches!(
            result,
            LiveEnumValuesResult::Unsupported {
                reason: UnsupportedReason::IntegerOutOfRange,
                ..
            }
        ));
    }

    #[test]
    fn bool_and_integer_subclasses_are_not_accepted_as_exact_integers() {
        let result = inspect(
            "from enum import Enum\nclass E(Enum):\n A = True",
            RequestedFamily::OpenInteger,
        )
        .unwrap();
        assert!(matches!(
            result,
            LiveEnumValuesResult::Unsupported {
                reason: UnsupportedReason::NonPrimitiveValue,
                ..
            }
        ));
    }

    #[test]
    fn path_and_member_limits_reject_whole_group() {
        Python::initialize();
        Python::attach(|py| {
            let class = py
                .import(pyo3::intern!(py, "enum"))
                .and_then(|module| module.getattr(pyo3::intern!(py, "Enum")))
                .unwrap()
                .cast_into::<PyType>()
                .unwrap();
            assert!(matches!(
                collect_live_enum_values(
                    &class,
                    &"x".repeat(MAX_PATH_BYTES + 1),
                    &[],
                    RequestedFamily::OpenInteger
                ),
                LiveEnumValuesResult::OverLimit {
                    limit: EnumValueLimit::PathBytes,
                    ..
                }
            ));
            let dummy = py.None().into_bound(py);
            let mut too_many = Vec::with_capacity(MAX_MEMBERS + 1);
            for _ in 0..=MAX_MEMBERS {
                too_many.push(LiveEnumMember {
                    name: "X".to_owned(),
                    member: dummy.clone(),
                    value: dummy.clone(),
                });
            }
            assert!(matches!(
                collect_live_enum_values(
                    &class,
                    "sample.E",
                    &too_many,
                    RequestedFamily::OpenInteger
                ),
                LiveEnumValuesResult::OverLimit {
                    limit: EnumValueLimit::MemberCount,
                    ..
                }
            ));
        });
    }
}
