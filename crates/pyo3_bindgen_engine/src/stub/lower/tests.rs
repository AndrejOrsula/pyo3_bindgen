use super::annotations::replace_identifier_bounded;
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
