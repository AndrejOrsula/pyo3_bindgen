//! Exact normalization for JSON Schema integer spellings.
//!
//! serde's `deserialize_any` delivers decimal/exponent numbers as `f64`, losing
//! the source token. Normalize only mathematically integral, nonnegative values
//! that fit `u64` before handing the document to existing typed readers.

use std::{iter, str};

/// Most bytes normalization may add to a document. Readers check their byte limits on the
/// input, so an exponent spelling such as `1e19` (4 bytes, 20 once expanded) must not let a
/// document grow without bound before node limits apply. Past this budget, a spelling that
/// would grow stays as written and is rejected as a non-integer.
const MAX_GROWTH_BYTES: usize = 1 << 20;

#[must_use = "use the normalized JSON bytes when parsing integral number spellings"]
pub(crate) fn normalize_integral_numbers(input: &[u8]) -> Vec<u8> {
    let mut output = Vec::with_capacity(input.len());
    let mut growth = 0_usize;
    let mut cursor = 0;
    let mut in_string = false;
    let mut escaped = false;

    while cursor < input.len() {
        let byte = input[cursor];
        if in_string {
            output.push(byte);
            cursor += 1;
            if escaped {
                escaped = false;
            } else if byte == b'\\' {
                escaped = true;
            } else if byte == b'"' {
                in_string = false;
            }
            continue;
        }
        if byte == b'"' {
            in_string = true;
            output.push(byte);
            cursor += 1;
            continue;
        }
        if byte.is_ascii_digit() || byte == b'-' {
            let start = cursor;
            while cursor < input.len()
                && matches!(
                    input[cursor],
                    b'0'..=b'9' | b'-' | b'+' | b'.' | b'e' | b'E'
                )
            {
                cursor += 1;
            }
            let token = &input[start..cursor];
            let replacement = unsigned_integer(token)
                .map(|integer| integer.to_string())
                .filter(|integer| {
                    let added = integer.len().saturating_sub(token.len());
                    if growth + added > MAX_GROWTH_BYTES {
                        return false;
                    }
                    growth += added;
                    true
                });
            if let Some(integer) = replacement {
                output.extend_from_slice(integer.as_bytes());
            } else {
                output.extend_from_slice(&input[start..cursor]);
            }
            continue;
        }
        output.push(byte);
        cursor += 1;
    }
    output
}

fn unsigned_integer(raw: &[u8]) -> Option<u64> {
    let raw = str::from_utf8(raw).ok()?;
    let magnitude = raw.strip_prefix('-').unwrap_or(raw);
    let (mantissa, exponent) = match magnitude.find(['e', 'E']) {
        Some(index) => (&magnitude[..index], &magnitude[index + 1..]),
        None => (magnitude, "0"),
    };
    let (whole, fraction) = mantissa
        .split_once('.')
        .map_or((mantissa, ""), |(whole, fraction)| (whole, fraction));
    if whole.is_empty()
        || !whole.bytes().all(|byte| byte.is_ascii_digit())
        || !fraction.bytes().all(|byte| byte.is_ascii_digit())
        || (whole.len() > 1 && whole.starts_with('0'))
    {
        return None;
    }
    let mut digits = String::with_capacity(whole.len() + fraction.len());
    digits.push_str(whole);
    digits.push_str(fraction);
    if digits.bytes().all(|byte| byte == b'0') {
        return Some(0);
    }
    if raw.starts_with('-') {
        return None;
    }
    let exponent = exponent.parse::<i64>().ok()?;
    let shift = exponent.checked_sub(i64::try_from(fraction.len()).ok()?)?;
    let significant = digits.trim_start_matches('0');
    if shift >= 0 {
        let zeroes = usize::try_from(shift).ok()?;
        if significant.len().checked_add(zeroes)? > 20 {
            return None;
        }
        let mut integer = significant.to_owned();
        integer.extend(iter::repeat_n('0', zeroes));
        integer.parse().ok()
    } else {
        let discarded = usize::try_from(shift.unsigned_abs()).ok()?;
        if discarded > digits.len() {
            return None;
        }
        let retained = digits.len() - discarded;
        if !digits.as_bytes()[retained..]
            .iter()
            .all(|byte| *byte == b'0')
        {
            return None;
        }
        let integer = digits[..retained].trim_start_matches('0');
        if integer.is_empty() {
            Some(0)
        } else {
            integer.parse().ok()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exact_integer_spellings_normalize_without_float_rounding() {
        for (source, expected) in [
            (b"1.0".as_slice(), b"1".as_slice()),
            (b"1e0", b"1"),
            (b"12.30e1", b"123"),
            (b"18446744073709551615.0", b"18446744073709551615"),
            (b"0.000e999", b"0"),
            (b"-0.0", b"0"),
            (b"-0e999999999999999999999", b"0"),
        ] {
            assert_eq!(normalize_integral_numbers(source), expected);
        }
    }

    #[test]
    fn fractions_near_integers_negative_and_overflow_stay_unmodified() {
        for source in [
            b"1.5".as_slice(),
            b"1.0000000000000001",
            b"-1.0",
            b"18446744073709551616.0",
            b"1e999999999999999999999",
        ] {
            assert_eq!(normalize_integral_numbers(source), source);
        }
    }

    #[test]
    fn expansion_stops_at_the_growth_budget() {
        // Each `1e19` grows by 16 bytes; the budget admits exactly 65,536 expansions.
        let count = MAX_GROWTH_BYTES / 16 + 1;
        let input = format!("[{}]", vec!["1e19"; count].join(","));
        let output = normalize_integral_numbers(input.as_bytes());
        assert_eq!(output.len(), input.len() + MAX_GROWTH_BYTES);
        assert!(output.ends_with(b",1e19]"));
        // Spellings that do not grow are still normalized past the budget.
        let shrinking = format!("{},1.0]", &input[..input.len() - 1]);
        assert!(normalize_integral_numbers(shrinking.as_bytes()).ends_with(b",1e19,1]"));
    }

    #[test]
    fn strings_are_not_rewritten_as_numbers() {
        assert_eq!(
            normalize_integral_numbers(br#"{"number":"1.0","n":1e0}"#),
            br#"{"number":"1.0","n":1}"#
        );
    }
}
