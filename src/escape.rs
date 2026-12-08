//! Strings from takes, made safe to print on a terminal (ADR 0015 item 7): their control
//! characters (C0, DEL and C1) are written as `\x1b`, so a take (model output, or a take
//! edited by hand) cannot send the terminal a control sequence.

use std::fmt::Write;

/// `text` with its control characters escaped, except newline and tab: for text shown
/// over several lines.
pub fn text(text: &str) -> String {
    escaped(text, |c| c == '\n' || c == '\t')
}

/// `text` with every control character escaped, newline and tab too: for a value that
/// must stay on one line, such as a table cell.
pub fn line(text: &str) -> String {
    escaped(text, |_| false)
}

fn escaped(text: &str, keep: impl Fn(char) -> bool) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        if c.is_control() && !keep(c) {
            let _ = write!(out, "\\x{:02x}", u32::from(c));
        } else {
            out.push(c);
        }
    }
    out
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
}
