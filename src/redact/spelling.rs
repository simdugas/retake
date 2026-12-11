//! Test helpers: text spelled with JSON escapes.

use super::patterns::{BUILTINS, Pattern, PatternSet};

/// Fake secrets [`set`] matches, with their patterns' names.
pub const SECRETS: &[(&str, &str)] = &[
    ("github-token", "ghp_abcdefghijklmnopqrstuvwxyz0123456789"),
    (
        "hook",
        "https://hooks.test/T/abc/d\"e\\x/\u{1f600}\u{e9}end",
    ),
];

/// A few short patterns, so that the window is small.
pub fn set() -> PatternSet {
    let hook = r#"https://hooks\.test/T/[a-z/"\\]{8,14}\x{1f600}\x{e9}end"#;
    let gh = r"\bghp_[A-Za-z0-9]{36,40}\b";
    let mut patterns = vec![
        Pattern::user("github-token", gh, None).unwrap(),
        Pattern::user("hook", hook, None).unwrap(),
    ];
    patterns.extend(
        BUILTINS
            .iter()
            .filter(|b| b.name == "aws-access-key-id")
            .map(Pattern::builtin),
    );
    PatternSet::new(patterns, Vec::new())
}

/// Piece sizes for text spelled `depth` deep, which is up to six times as long per depth.
pub fn sizes(plain: &[usize], depth: usize) -> Vec<usize> {
    let scale = 6usize.pow(depth as u32 - 1);
    plain.iter().map(|s| (s * scale) + depth - 1).collect()
}

/// `text` in pieces of about `size` bytes.
pub fn chunks(text: &str, size: usize) -> Vec<String> {
    let mut out = vec![String::new()];
    for c in text.chars() {
        if out.last().is_some_and(|s| s.len() >= size) {
            out.push(String::new());
        }
        out.last_mut().expect("never empty").push(c);
    }
    out
}

/// A fixed sequence of pseudo-random choices (xorshift64).
pub struct Rng(u64);

impl Default for Rng {
    fn default() -> Rng {
        Rng(0x9E37_79B9_7F4A_7C15)
    }
}

impl Rng {
    pub fn below(&mut self, n: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 33) as usize % n
    }

    /// `text` as it may stand in a JSON string `depth` strings deep, some characters
    /// escaped at random.
    pub fn spell(&mut self, text: &str, depth: usize) -> String {
        self.spelled(text, depth, 3)
    }

    /// [`Rng::spell`] with every character written as `\uXXXX`.
    pub fn spell_all(&mut self, text: &str, depth: usize) -> String {
        self.spelled(text, depth, 1)
    }

    fn spelled(&mut self, text: &str, depth: usize, one_in: usize) -> String {
        (0..depth).fold(text.to_owned(), |text, _| {
            let mut out = String::new();
            for c in text.chars() {
                let must = matches!(c, '"' | '\\' | '\n');
                if self.below(one_in) == 0 {
                    for unit in c.encode_utf16(&mut [0; 2]) {
                        out.push_str("\\u");
                        for digit in format!("{unit:04x}").chars() {
                            out.push(match self.below(2) {
                                0 => digit.to_ascii_uppercase(),
                                _ => digit,
                            });
                        }
                    }
                } else if must || (c == '/' && self.below(2) == 0) {
                    out.extend(['\\', if c == '\n' { 'n' } else { c }]);
                } else {
                    out.push(c);
                }
            }
            out
        })
    }
}
