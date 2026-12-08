//! JSON escape sequences in scanned text (ADR 0005 item 5).
//!
//! Raw JSON (a streamed `partial_json`, an NDJSON body, JSON text inside a string) holds
//! escapes such as `\n`. The letter of an escape is a word character, so a key right after
//! `\n` has no `\b` before it and the built-ins miss it. [`shadow`] is the text with every
//! JSON escape replaced by spaces of the same length: scanned too, it shows what the
//! escapes stand for as separators, and its offsets are the text's.
//!
//! The functions here read backslashes from the start of the text, so the text must not
//! start inside an escape sequence.

use std::ops::Range;

const HEX_DIGITS: usize = 4;

/// The escape sequences in `text`: a backslash and the character it escapes; for `\u`, up
/// to four hex digits as well. One cut off at the end of `text` is reported as far as it
/// goes.
pub fn sequences(text: &str) -> impl Iterator<Item = Range<usize>> + '_ {
    let bytes = text.as_bytes();
    let mut at = 0;
    std::iter::from_fn(move || {
        let start = at + bytes[at..].iter().position(|b| *b == b'\\')?;
        let mut end = start + 1;
        if let Some(c) = text[end..].chars().next() {
            end += c.len_utf8();
            if c == 'u' {
                end += bytes[end..]
                    .iter()
                    .take(HEX_DIGITS)
                    .take_while(|b| b.is_ascii_hexdigit())
                    .count();
            }
        }
        at = end;
        Some(start..end)
    })
}

fn is_json_escape(text: &str, seq: &Range<usize>) -> bool {
    matches!(
        text.as_bytes().get(seq.start + 1),
        Some(b'"' | b'\\' | b'/' | b'b' | b'f' | b'n' | b'r' | b't' | b'u')
    )
}

/// `text` with every JSON escape sequence replaced by spaces; `None` when it has none.
pub fn shadow(text: &str) -> Option<String> {
    let mut out: Option<Vec<u8>> = None;
    for seq in sequences(text).filter(|s| is_json_escape(text, s)) {
        let bytes = out.get_or_insert_with(|| text.as_bytes().to_vec());
        bytes[seq].fill(b' ');
    }
    out.map(|b| String::from_utf8(b).expect("only ASCII bytes were replaced"))
}

/// `span` widened so that it neither starts nor ends inside an escape sequence.
pub fn widen(text: &str, span: Range<usize>) -> Range<usize> {
    let (mut start, mut end) = (span.start, span.end);
    for seq in sequences(text) {
        if seq.start >= end {
            break;
        }
        if seq.start < start && start < seq.end {
            start = seq.start;
        }
        if seq.start < end && end < seq.end {
            end = seq.end;
        }
    }
    start..end
}

/// The first position at or after `i` that is not inside an escape sequence.
pub fn boundary_after(text: &str, i: usize) -> usize {
    sequences(text)
        .take_while(|seq| seq.start < i)
        .find(|seq| i < seq.end)
        .map_or(i, |seq| seq.end)
}

/// The length of an escape sequence cut off at the end of `text`: a lone backslash, or
/// `\u` with fewer than four hex digits. 0 when there is none.
pub fn cut_off_tail(text: &str) -> usize {
    match sequences(text).last() {
        Some(seq) if seq.end == text.len() => {
            let len = seq.len();
            let short_u = text.as_bytes().get(seq.start + 1) == Some(&b'u') && len < 6;
            if len == 1 || short_u { len } else { 0 }
        }
        _ => 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escape_sequences() {
        let text = r#"a\nb\\c\u00e9d\"\u12"#;
        let seqs: Vec<_> = sequences(text).collect();
        assert_eq!(seqs, [1..3, 4..6, 7..13, 14..16, 16..20]);
        assert_eq!(shadow(text).unwrap(), "a  b  c      d      ");
        assert_eq!(shadow("plain"), None);
        assert_eq!(shadow(r"C:\Users").as_deref(), None);
        assert_eq!(cut_off_tail(text), 4);
        assert_eq!(cut_off_tail(r"x\"), 1);
        assert_eq!(cut_off_tail(r"x\\"), 0);
        assert_eq!(cut_off_tail(r"x\u0041"), 0);
        assert_eq!(cut_off_tail(r"x\n"), 0);
    }

    #[test]
    fn widening_and_boundaries() {
        let hay = r#"ab\"cd\u00e9f"#;
        assert_eq!(widen(hay, 3..5), 2..5);
        assert_eq!(widen(hay, 0..3), 0..4);
        assert_eq!(widen(hay, 0..8), 0..12);
        assert_eq!(widen(hay, 9..13), 6..13);
        assert_eq!(widen(hay, 0..2), 0..2);
        assert_eq!(boundary_after(hay, 3), 4);
        assert_eq!(boundary_after(hay, 4), 4);
        assert_eq!(boundary_after(hay, 7), 12);
    }
}
