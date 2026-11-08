use super::annotations::{canonical_name, is_identifier, replace_identifier_bounded};
use super::retain_later;
use std::cell::Cell;
use std::collections::BTreeMap;

thread_local! {
    pub(super) static NAME_PROBES: Cell<u64> = const { Cell::new(0) };
}

/// The former placement: each declaration scanned every earlier retained name.
fn scanned(names: &[String]) -> (Vec<(String, usize)>, u64) {
    let mut items = Vec::<(String, usize)>::new();
    let mut comparisons = 0;
    let ordered_names = names.iter().enumerate();
    for (order, name) in ordered_names {
        let position = items.iter().position(|(previous, _)| {
            comparisons += 1;
            previous == name
        });
        match position {
            Some(index) => items[index] = (name.clone(), order),
            None => items.push((name.clone(), order)),
        }
    }
    (items, comparisons)
}

fn indexed(names: &[String]) -> (Vec<(String, usize)>, Vec<bool>, u64) {
    let mut items = Vec::new();
    let mut slots = BTreeMap::new();
    NAME_PROBES.with(|probes| probes.set(0));
    let replaced = names
        .iter()
        .enumerate()
        .map(|(order, name)| {
            retain_later(&mut items, &mut slots, name.clone(), (name.clone(), order))
        })
        .collect();
    (items, replaced, NAME_PROBES.with(Cell::get))
}

#[test]
fn declarations_are_placed_by_one_name_probe_with_first_slot_last_value() {
    let counts = [2_048, 4_096].map(|count| {
        let names: Vec<String> = (0..count).map(|index| format!("name{index}")).collect();
        let (items, comparisons) = scanned(&names);
        let (indexed_items, replaced, probes) = indexed(&names);
        assert_eq!(indexed_items, items);
        assert!(replaced.iter().all(|replaced| !replaced));
        (comparisons, probes)
    });
    // Distinct names cost the scan `n * (n - 1) / 2` comparisons and the index `n` probes.
    assert_eq!(counts, [(2_096_128, 2_048), (8_386_560, 4_096)]);

    let names = ["b", "a", "b", "c", "a", "b"].map(String::from);
    let (items, replaced, probes) = indexed(&names);
    assert_eq!(items, scanned(&names).0);
    assert_eq!(
        items,
        [
            ("b".to_owned(), 5),
            ("a".to_owned(), 4),
            ("c".to_owned(), 3)
        ]
    );
    assert_eq!(replaced, [false, false, true, false, true, true]);
    assert_eq!(probes, 6);
}

#[test]
fn annotation_alias_replacement_skips_dotted_segments_and_string_literals() {
    assert_eq!(
        replace_identifier_bounded(
            "torch.Tensor | Tensor | Literal['Tensor'] | r\"Tensor\"",
            "Tensor",
            "torch.Tensor",
            128,
        ),
        Some("torch.Tensor | torch.Tensor | Literal['Tensor'] | r\"Tensor\"".to_owned())
    );
    assert_eq!(
        replace_identifier_bounded("ÑTensor | Tensoré | Tensor", "Tensor", "torch.Tensor", 128),
        Some("ÑTensor | Tensoré | torch.Tensor".to_owned())
    );
    assert_eq!(
        replace_identifier_bounded("(pkg. # Tensor\n Tensor)", "Tensor", "other.Type", 128),
        Some("(pkg. # Tensor\n Tensor)".to_owned())
    );
}

#[test]
fn annotation_import_names_preserve_exact_and_dotted_boundaries() {
    let imports = BTreeMap::from([("Type".to_owned(), "package.Item".to_owned())]);
    for (source, expected) in [
        ("Type", "package.Item"),
        ("Type.Member", "package.Item.Member"),
        ("TypeOther", "TypeOther"),
        ("Other.Type", "Other.Type"),
    ] {
        assert_eq!(canonical_name(source, &imports), expected, "{source}");
    }
}

#[test]
fn annotation_binding_names_require_ascii_identifiers() {
    for (name, expected) in [
        ("", false),
        ("_", true),
        ("Type", true),
        ("Type1", true),
        ("_1", true),
        ("1Type", false),
        ("1", false),
        ("Type-", false),
        ("Type.Name", false),
        ("Typeé", false),
    ] {
        assert_eq!(is_identifier(name), expected, "{name:?}");
    }
}

#[test]
fn annotation_replacement_limits_include_trailing_punctuation() {
    type Case = (&'static str, usize, Option<&'static str>);
    let cases: &[Case] = &[
        ("Tensor[]", 0, None),
        ("Tensor[]", 1, None),
        ("Tensor[]", 2, None),
        ("Tensor[]", 3, Some("T[]")),
        ("Tensor[]", 4, Some("T[]")),
        ("", 0, Some("")),
    ];
    for &(source, limit, expected) in cases {
        assert_eq!(
            replace_identifier_bounded(source, "Tensor", "T", limit).as_deref(),
            expected,
            "{source:?}, limit {limit}",
        );
    }
}

#[test]
fn annotation_token_replacement_preserves_opaque_atoms() {
    type Case = (&'static str, &'static str, &'static str);
    let cases: &[Case] = &[
        ("single quotes", "'Tensor' | Tensor", "'Tensor' | Bound"),
        ("double quotes", "\"Tensor\" | Tensor", "\"Tensor\" | Bound"),
        (
            "spaces inside quotes",
            "' Tensor ' | Tensor",
            "' Tensor ' | Bound",
        ),
        (
            "triple single quotes",
            "''' ' Tensor ' ''' | Tensor",
            "''' ' Tensor ' ''' | Bound",
        ),
        (
            "triple double quotes",
            "\"\"\" \" Tensor \" \"\"\" | Tensor",
            "\"\"\" \" Tensor \" \"\"\" | Bound",
        ),
        (
            "escaped single quote",
            "'\\'Tensor' | Tensor",
            "'\\'Tensor' | Bound",
        ),
        (
            "escaped double quote",
            "\"\\\"Tensor\" | Tensor",
            "\"\\\"Tensor\" | Bound",
        ),
        (
            "escaped unicode",
            "'\\éTensor' | Tensor",
            "'\\éTensor' | Bound",
        ),
        (
            "escaped triple delimiter",
            "'''\\''' Tensor''' | Tensor",
            "'''\\''' Tensor''' | Bound",
        ),
        ("unterminated quote", "Tensor | 'Tensor", "Bound | 'Tensor"),
        ("unterminated escape", "Tensor | 'tail\\", "Bound | 'tail\\"),
        ("comment at EOF", "Tensor # Tensor", "Bound # Tensor"),
        (
            "comment before newline",
            "(Tensor # Tensor\n | Tensor)",
            "(Bound # Tensor\n | Bound)",
        ),
        (
            "attribute and local name",
            "pkg.Tensor | Tensor",
            "pkg.Tensor | Bound",
        ),
        (
            "unicode and local name",
            "Tensoré | éTensor | Tensor",
            "Tensoré | éTensor | Bound",
        ),
    ];
    for &(case, source, expected) in cases {
        assert_eq!(
            replace_identifier_bounded(source, "Tensor", "Bound", 256).as_deref(),
            Some(expected),
            "{case}: {source:?}",
        );
    }
}

#[test]
fn annotation_string_prefixes_are_names_only_without_a_following_quote() {
    for prefix in ["r", "u", "b", "f", "br", "rb", "fr", "rf", "R", "Br", "RF"] {
        for quote in ["'", "\""] {
            let source = format!("{prefix} | {prefix}{quote}{prefix}{quote} | {prefix}");
            let expected = format!("Bound | {prefix}{quote}{prefix}{quote} | Bound");
            assert_eq!(
                replace_identifier_bounded(&source, prefix, "Bound", 256),
                Some(expected),
                "{source}",
            );
        }
    }
}
