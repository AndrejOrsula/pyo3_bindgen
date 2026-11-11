use super::{for_each_annotation_identifier, replace_annotation_tokens};
use std::collections::BTreeMap;

#[test]
fn identifier_visits_preserve_order_and_utf8_byte_ranges() {
    let source = "1e5 | pkg. # ignored\n Tensor | 'Tensor' | Tensoré | Tensor";
    let mut visited = Vec::new();
    assert_eq!(
        for_each_annotation_identifier(source, |token, start, end| {
            assert_eq!(&source[start..end], token);
            visited.push((token.to_owned(), start, end));
            Some(())
        }),
        Some(())
    );
    let expected: Vec<_> = ["1e5", "pkg", "Tensoré", "Tensor"]
        .into_iter()
        .map(|token| {
            let start = source.rfind(token).expect("token occurs in source");
            (token.to_owned(), start, start + token.len())
        })
        .collect();
    assert_eq!(visited, expected);
}

#[test]
fn a_rejected_identifier_stops_visiting_immediately() {
    let mut visited = Vec::new();
    assert_eq!(
        for_each_annotation_identifier("First | Second | Third", |token, _, _| {
            visited.push(token.to_owned());
            (token != "Second").then_some(())
        }),
        None
    );
    assert_eq!(visited, ["First", "Second"]);
}

#[test]
fn replacement_failures_preserve_the_exact_work_charge() {
    let replacements = BTreeMap::from([("A".to_owned(), "Expanded".to_owned())]);
    for (source, limit, initial_work, expected_work, expected) in [
        ("A | B", Some(3), 7, 6, None),
        ("A | B", Some(30), 0, 0, None),
        ("A | B", Some(30), 1, 0, None),
        ("A | B", None, 7, 6, None),
        ("[]", None, 7, 7, None),
        ("A | B", Some(30), 7, 5, Some("Expanded | B")),
    ] {
        let mut work = initial_work;
        assert_eq!(
            replace_annotation_tokens(source, &replacements, limit, &mut work).as_deref(),
            expected,
            "{source}, {limit:?}, {initial_work}"
        );
        assert_eq!(work, expected_work);
    }
}
