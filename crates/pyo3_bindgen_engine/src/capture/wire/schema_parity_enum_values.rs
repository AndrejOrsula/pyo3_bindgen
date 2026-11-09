//! Family-tagged enum-value payloads emitted by capture, including aliases and signed values.
use super::capture_fixture;
use crate::enum_metadata::{
    EnumFamily, EnumMember, EnumStorage, EnumValue, EnumValueEntry, FlagBoundary, FlagClassKind,
    MetadataSupport,
};
use crate::schema_parity_support::schema as schema_support;
use crate::{EnumAliasIr, EnumIr, EnumKindIr, EnumVariantIr};
use std::collections::BTreeMap;

fn entry(index: usize, family: EnumFamily, storage: EnumStorage) -> EnumValueEntry {
    let value = match storage {
        EnumStorage::U64 => EnumValue::Integer {
            negative: false,
            magnitude: 1,
        },
        EnumStorage::I64 => EnumValue::Integer {
            negative: true,
            magnitude: 1,
        },
        EnumStorage::String => EnumValue::String("member".into()),
    };
    EnumValueEntry {
        path: format!("parity.Enum{index}"),
        family,
        storage,
        support: MetadataSupport::Supported,
        members: vec![
            EnumMember {
                name: "A".into(),
                value: value.clone(),
                alias_of: None,
            },
            EnumMember {
                name: "ALIAS".into(),
                value,
                alias_of: Some("A".into()),
            },
        ],
    }
}

fn ir(entry: &EnumValueEntry) -> EnumIr {
    let (kind, is_flag, is_open, string_backed) = match &entry.family {
        EnumFamily::FlagBits {
            class_kind,
            boundary,
        } => {
            match boundary {
                FlagBoundary::Legacy
                | FlagBoundary::Strict
                | FlagBoundary::Conform
                | FlagBoundary::Eject
                | FlagBoundary::Keep => {}
            }
            (
                match class_kind {
                    FlagClassKind::Flag => EnumKindIr::Enum,
                    FlagClassKind::IntFlag => EnumKindIr::IntEnum,
                },
                true,
                false,
                false,
            )
        }
        EnumFamily::OpenInteger => (EnumKindIr::IntEnum, false, true, false),
        EnumFamily::OpenString => (EnumKindIr::StrEnum, false, true, true),
    };
    EnumIr {
        name: entry.path.clone(),
        kind,
        variants: vec![EnumVariantIr {
            py_name: "A".into(),
            value_repr: "1".into(),
        }],
        aliases: vec![EnumAliasIr {
            py_name: "ALIAS".into(),
            target_py_name: "A".into(),
            value_repr: "1".into(),
        }],
        docstring: Some("Enum".into()),
        is_flag,
        is_open,
        string_backed,
        plain_mirror: false,
    }
}

fn entries() -> Vec<EnumValueEntry> {
    let mut entries = Vec::new();
    for class_kind in [FlagClassKind::Flag, FlagClassKind::IntFlag] {
        for boundary in [
            FlagBoundary::Legacy,
            FlagBoundary::Strict,
            FlagBoundary::Conform,
            FlagBoundary::Eject,
            FlagBoundary::Keep,
        ] {
            entries.push(entry(
                entries.len(),
                EnumFamily::FlagBits {
                    class_kind,
                    boundary,
                },
                EnumStorage::U64,
            ));
        }
    }
    entries.push(entry(
        entries.len(),
        EnumFamily::OpenInteger,
        EnumStorage::U64,
    ));
    entries.push(entry(
        entries.len(),
        EnumFamily::OpenInteger,
        EnumStorage::I64,
    ));
    entries.push(entry(
        entries.len(),
        EnumFamily::OpenString,
        EnumStorage::String,
    ));
    entries
}

#[test]
fn enum_values_wire_parity() {
    let entries = entries();
    let mut projection = capture_fixture::projection();
    let mut module = capture_fixture::module();
    module.enums = entries.iter().map(ir).collect();
    projection.schema.modules.push(module);
    let entries = entries
        .into_iter()
        .map(|entry| (entry.path.clone(), entry))
        .collect::<BTreeMap<_, _>>();
    let document = capture_fixture::extension(projection, entries, "pyo3_bindgen.enum_values");

    schema_support::check(
        include_str!("../../../../../schemas/enum_values.json"),
        &[document],
        "/$defs/members/items",
        &[],
    );
}
