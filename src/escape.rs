//! Strings from takes, made safe to print on a terminal (ADR 0015 item 7): their control
//! characters (C0, DEL and C1) are written as `\x1b`, so a take (model output, or a take
//! edited by hand) cannot send the terminal a control sequence; their invisible format
//! characters (bidirectional controls, zero-width characters, tags) are written as
//! `\u{202e}`, so a take cannot reorder or hide text either.

use std::fmt::Write;

/// `text` with its control and invisible format characters escaped, except newline and
/// tab: for text shown over several lines.
pub fn text(text: &str) -> String {
    escaped(text, |c| c == '\n' || c == '\t')
}

/// `text` with every control and invisible format character escaped, newline and tab
/// too: for a value that must stay on one line, such as a table cell or a field of a
/// message.
pub fn line(text: &str) -> String {
    escaped(text, |_| false)
}

/// `path` on one line, as [`line`] escapes it: a takes directory is committed, so the name
/// of anything in it can hold what a take can.
pub fn path(path: &std::path::Path) -> String {
    line(&path.display().to_string())
}

fn escaped(text: &str, keep: impl Fn(char) -> bool) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        if c.is_control() && !keep(c) {
            let _ = write!(out, "\\x{:02x}", u32::from(c));
        } else if invisible(c) {
            let _ = write!(out, "\\u{{{:x}}}", u32::from(c));
        } else {
            out.push(c);
        }
    }
    out
}

/// Format characters (Unicode category Cf) that change how the text around them is shown
/// without being seen: bidirectional embeddings, overrides, isolates and marks;
/// zero-width spaces, joiners and invisible operators; the byte order mark; interlinear
/// annotation; and tags.
fn invisible(c: char) -> bool {
    matches!(
        c,
        '\u{ad}'
            | '\u{61c}'
            | '\u{180e}'
            | '\u{200b}'..='\u{200f}'
            | '\u{202a}'..='\u{202e}'
            | '\u{2060}'..='\u{2064}'
            | '\u{2066}'..='\u{206f}'
            | '\u{feff}'
            | '\u{fff9}'..='\u{fffb}'
            | '\u{e0001}'
            | '\u{e0020}'..='\u{e007f}'
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escapes_c0_del_and_c1() {
        let s = "a\u{1b}]0;t\u{7}\u{7f}\u{9b}2J\nb\tc\r";
        assert_eq!(text(s), "a\\x1b]0;t\\x07\\x7f\\x9b2J\nb\tc\\x0d");
        assert_eq!(line(s), "a\\x1b]0;t\\x07\\x7f\\x9b2J\\x0ab\\x09c\\x0d");
        assert_eq!(line("é ✓ plain"), "é ✓ plain");
    }

    #[test]
    fn escapes_bidi_controls_and_invisible_characters() {
        let s =
            "a\u{202e}b\u{2066}c\u{2069}\u{200b}\u{200d}\u{200e}\u{061c}\u{2060}\u{feff}\u{ad}d";
        let escaped = "a\\u{202e}b\\u{2066}c\\u{2069}\\u{200b}\\u{200d}\\u{200e}\\u{61c}\\u{2060}\\u{feff}\\u{ad}d";
        assert_eq!(text(s), escaped);
        assert_eq!(line(s), escaped);
        assert_eq!(line(&line(s)), escaped, "escaping is idempotent");
        assert_eq!(line("שלום عربي 👍"), "שלום عربي 👍");
    }
}
