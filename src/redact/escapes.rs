//! JSON escape sequences in scanned text (ADR 0005 item 5).
//!
//! Raw JSON (a streamed `partial_json`, an NDJSON body, JSON text inside a string) holds
//! escapes such as `\n` and `\u0067`, which hide a secret from a pattern in two ways:
//!
//! - The letter of an escape is a word character, so a key right after `\n` has no `\b`
//!   before it. [`shadow`] is the text with every JSON escape replaced by spaces of the
//!   same length: its offsets are the text's.
//! - An escape can stand for a character of the secret. [`Readings`] holds the text with
//!   its escapes decoded, and maps offsets in it back to the text. JSON nested in JSON
//!   strings is escaped once per string, so the text is decoded up to [`MAX_DEPTH`]
//!   times.
//!
//! The functions here read backslashes from the start of the text, so the text must not
//! start inside an escape sequence.

use std::borrow::Cow;
use std::ops::Range;

/// How many times a text's escapes are decoded (ADR 0005 item 5).
pub const MAX_DEPTH: usize = 3;

/// The longest text a [`Meter`] can hold back per depth: a surrogate pair's, less a byte.
const MAX_PENDING: usize = 2 * UNIT - 1;

/// How far past a window [`Meter`] and [`tail_start`] must look: a regex's lookahead, and
/// an unfinished escape sequence at each depth, whose bytes may count on the wrong side
/// of a cut.
pub const MARGIN: usize = 8 + MAX_DEPTH * MAX_PENDING;

/// The length of `\uXXXX`.
const UNIT: usize = 6;

const HEX_DIGITS: usize = 4;

/// The escape sequences in `text`: a backslash and the character it escapes; for `\u`, up
/// to four hex digits as well, and a surrogate pair's two `\u`s are one sequence. One cut
/// off at the end of `text` is reported as far as it goes.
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
        if is_high_surrogate(&bytes[start..end])
            && utf16_unit(&bytes[end..]).is_some_and(|u| (0xDC00..0xE000).contains(&u))
        {
            end += UNIT;
        }
        at = end;
        Some(start..end)
    })
}

/// The UTF-16 code unit of the `\uXXXX` that `bytes` starts with.
fn utf16_unit(bytes: &[u8]) -> Option<u16> {
    let digits = bytes.strip_prefix(b"\\u")?.get(..HEX_DIGITS)?;
    digits.iter().try_fold(0, |unit, d| {
        Some(unit * 16 + char::from(*d).to_digit(16)? as u16)
    })
}

fn is_high_surrogate(sequence: &[u8]) -> bool {
    utf16_unit(sequence).is_some_and(|u| (0xD800..0xDC00).contains(&u))
}

/// The character a whole JSON escape sequence stands for; U+FFFD for a lone surrogate.
fn decode_sequence(sequence: &str) -> Option<char> {
    let bytes = sequence.as_bytes();
    Some(match bytes.get(1)? {
        c @ (b'"' | b'\\' | b'/') => char::from(*c),
        b'b' => '\u{8}',
        b'f' => '\u{c}',
        b'n' => '\n',
        b'r' => '\r',
        b't' => '\t',
        b'u' => {
            let units = [Some(utf16_unit(bytes)?), utf16_unit(&bytes[UNIT..])];
            char::decode_utf16(units.into_iter().flatten())
                .next()?
                .unwrap_or(char::REPLACEMENT_CHARACTER)
        }
        _ => return None,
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

/// A text with its JSON escapes decoded once.
#[derive(Debug)]
struct Decoded {
    text: String,
    /// Each decoded sequence's range in the original and in `text`, in order.
    sequences: Vec<(Range<usize>, Range<usize>)>,
}

/// `text` with its JSON escapes decoded once; `None` when it has none. Malformed ones are
/// left as they are.
fn decode(text: &str) -> Option<Decoded> {
    let mut out = Decoded {
        text: String::new(),
        sequences: Vec::new(),
    };
    let mut copied = 0;
    for seq in sequences(text) {
        let Some(c) = decode_sequence(&text[seq.clone()]) else {
            continue;
        };
        out.text.push_str(&text[copied..seq.start]);
        let start = out.text.len();
        out.text.push(c);
        copied = seq.end;
        out.sequences.push((seq, start..out.text.len()));
    }
    if out.sequences.is_empty() {
        return None;
    }
    out.text.push_str(&text[copied..]);
    Some(out)
}

impl Decoded {
    /// The offset in the original of the character at `at` in the decoded text.
    fn to_original(&self, at: usize) -> usize {
        let i = self.sequences.partition_point(|(_, d)| d.end <= at);
        match i.checked_sub(1).map(|i| &self.sequences[i]) {
            Some((original, decoded)) => original.end + (at - decoded.end),
            None => at,
        }
    }

    /// The offset in the decoded text of the first character at or after `at` in the
    /// original.
    fn to_decoded(&self, at: usize) -> usize {
        let i = self.sequences.partition_point(|(o, _)| o.start < at);
        match i.checked_sub(1).map(|i| &self.sequences[i]) {
            Some((original, decoded)) => decoded.end + at.saturating_sub(original.end),
            None => at,
        }
    }
}

/// A text as it reads with its JSON escapes decoded: once, then again while the result
/// still holds escapes, up to [`MAX_DEPTH`] times.
#[derive(Debug)]
pub struct Readings(Vec<Decoded>);

impl Readings {
    pub fn of(text: &str) -> Readings {
        let mut readings: Vec<Decoded> = Vec::new();
        while readings.len() < MAX_DEPTH
            && let Some(next) = decode(readings.last().map_or(text, |d| &d.text))
        {
            readings.push(next);
        }
        Readings(readings)
    }

    /// Each reading, with how many times it was decoded.
    pub fn iter(&self) -> impl Iterator<Item = (usize, &str)> {
        (1..).zip(self.0.iter().map(|d| d.text.as_str()))
    }

    /// The offset in the text of the character at `at` in the reading decoded `depth`
    /// times. The offset is never inside an escape sequence the reading decoded.
    pub fn to_text(&self, depth: usize, at: usize) -> usize {
        let outward = self.0[..depth].iter().rev();
        outward.fold(at, |at, d| d.to_original(at))
    }

    /// The offset in the reading decoded `depth` times of the first character that does
    /// not start before `at` in the text.
    pub fn from_text(&self, depth: usize, at: usize) -> usize {
        self.0[..depth].iter().fold(at, |at, d| d.to_decoded(at))
    }
}

/// `text` with its escapes decoded `depth` times.
pub fn read(text: &str, depth: usize) -> Cow<'_, str> {
    let mut out = Cow::Borrowed(text);
    for _ in 0..depth {
        match decode(&out) {
            Some(d) => out = Cow::Owned(d.text),
            None => break,
        }
    }
    out
}

/// Where the last `bytes` of `text` start, counted with its escapes decoded
/// [`MAX_DEPTH`] times: between two sequences at every depth.
pub fn tail_start(text: &str, bytes: usize) -> usize {
    let readings = Readings::of(text);
    let deepest = readings.0.last().map_or(text, |d| &d.text);
    let mut at = deepest.len().saturating_sub(bytes);
    while !deepest.is_char_boundary(at) {
        at += 1;
    }
    readings.to_text(readings.0.len(), at)
}

/// Counts the bytes of a text that comes in pieces, with its escapes decoded
/// [`MAX_DEPTH`] times. A sequence split between pieces counts in the piece that ends it.
#[derive(Debug, Default)]
pub struct Meter {
    pending: [String; MAX_DEPTH],
}

impl Meter {
    /// The decoded bytes that `piece`, the text's next, adds.
    pub fn add(&mut self, piece: &str) -> usize {
        let mut piece = Cow::Borrowed(piece);
        for pending in &mut self.pending {
            if pending.is_empty() && !piece.contains('\\') {
                continue;
            }
            let mut all = std::mem::take(pending);
            all.push_str(&piece);
            *pending = all.split_off(all.len() - cut_off_tail(&all));
            piece = match decode(&all) {
                Some(d) => Cow::Owned(d.text),
                None => Cow::Owned(all),
            };
        }
        piece.len()
    }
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

/// The length of an escape sequence cut off at the end of `text`: a lone backslash, `\u`
/// with fewer than four hex digits, or a surrogate pair's first half and what there is of
/// its second. 0 when there is none.
pub fn cut_off_tail(text: &str) -> usize {
    let bytes = text.as_bytes();
    let mut previous: Option<Range<usize>> = None;
    let mut last: Option<Range<usize>> = None;
    for seq in sequences(text) {
        previous = last.replace(seq);
    }
    let Some(last) = last.filter(|seq| seq.end == text.len()) else {
        return 0;
    };
    let short_u = bytes.get(last.start + 1) == Some(&b'u') && last.len() < UNIT;
    if is_high_surrogate(&bytes[last.clone()]) && last.len() == UNIT {
        return last.len();
    }
    if last.len() > 1 && !short_u {
        return 0;
    }
    match previous {
        Some(p)
            if p.end == last.start && p.len() == UNIT && is_high_surrogate(&bytes[p.clone()]) =>
        {
            p.len() + last.len()
        }
        _ => last.len(),
    }
}

#[cfg(test)]
mod tests {
    use super::super::spelling::Rng;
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
    fn surrogate_pairs_are_one_sequence() {
        let text = r"a\ud83d\uDE00\ud83d\u0041\udc00";
        let seqs: Vec<_> = sequences(text).collect();
        assert_eq!(seqs, [1..13, 13..19, 19..25, 25..31]);
        assert_eq!(widen(text, 0..8), 0..13);
        assert_eq!(cut_off_tail(text), 0);
        assert_eq!(cut_off_tail(r"a\ud83d"), 6);
        assert_eq!(cut_off_tail(r"a\ud83d\"), 7);
        assert_eq!(cut_off_tail(r"a\ud83d\ude"), 10);
        assert_eq!(cut_off_tail(r"a\ud83dx\ude"), 4);
        assert_eq!(cut_off_tail(r"a\ud83d\ude00"), 0);
    }

    #[test]
    fn reading_escapes() {
        for (text, once) in [
            (
                r#"\u0067\u00E9\"\/\\\n\r\t\b\f."#,
                "gé\"/\\\n\r\t\u{8}\u{c}.",
            ),
            (
                r"\ud83d\uDe00 \ud83d \udc00 \ud83d\u0041",
                "😀 \u{fffd} \u{fffd} \u{fffd}A",
            ),
            (
                r"C:\Users \u12 \u+067 \u\n \é\",
                "C:\\Users \\u12 \\u+067 \\u\n \\é\\",
            ),
            (r"\\u0067 \\\u0067 \\\\u0067", r"\u0067 \g \\u0067"),
        ] {
            assert_eq!(read(text, 1), once, "{text}");
        }
        assert_eq!(read(r"\\u0067 \\\u0067", 2), r"g \g");
        assert!(matches!(read("plain", 3), Cow::Borrowed("plain")));
    }

    #[test]
    fn offsets_map_between_a_text_and_its_readings() {
        let mut rng = Rng::default();
        let plain = "é😀\"a\\\n/b-ﬁ";
        for _ in 0..200 {
            let text = rng.spell(plain, MAX_DEPTH);
            let readings = Readings::of(&text);
            for (depth, reading) in readings.iter() {
                for (at, _) in reading.char_indices().chain([(reading.len(), ' ')]) {
                    let original = readings.to_text(depth, at);
                    assert_eq!(read(&text[..original], depth), reading[..at], "{text}");
                    assert_eq!(readings.from_text(depth, original), at, "{text}");
                }
            }
        }
        let readings = Readings::of(r"a\u0062c");
        assert_eq!(readings.from_text(1, 3), 2, "inside the escape");
        assert_eq!(readings.to_text(1, 2), 7);
    }

    #[test]
    fn a_meter_counts_as_the_whole_text_reads() {
        let mut rng = Rng::default();
        for _ in 0..200 {
            let text = rng.spell("é😀\"a\\\n/b-ﬁ", MAX_DEPTH);
            let mut meter = Meter::default();
            let mut counted = 0;
            for (at, c) in text.char_indices() {
                counted += meter.add(&text[at..at + c.len_utf8()]);
                let so_far = &text[..at + c.len_utf8()];
                assert!(counted <= read(so_far, MAX_DEPTH).len(), "{so_far}");
            }
            assert_eq!(counted, read(&text, MAX_DEPTH).len(), "{text}");
        }
    }

    #[test]
    fn tails_are_counted_decoded_and_start_between_sequences() {
        assert_eq!(tail_start("plain é", 3), 5);
        assert_eq!(tail_start("plain é", 1), 8);
        assert_eq!(tail_start("ab", 9), 0);
        assert_eq!(tail_start(r"\u0061\u0062\u0063", 2), 6);
        assert_eq!(tail_start(r"a\\u0062\\u0063", 2), 1);
        assert_eq!(tail_start(r"a\\\\\\z", 1), 7);
    }

    #[test]
    fn widening() {
        let hay = r#"ab\"cd\u00e9f"#;
        assert_eq!(widen(hay, 3..5), 2..5);
        assert_eq!(widen(hay, 0..3), 0..4);
        assert_eq!(widen(hay, 0..8), 0..12);
        assert_eq!(widen(hay, 9..13), 6..13);
        assert_eq!(widen(hay, 0..2), 0..2);
    }
}
