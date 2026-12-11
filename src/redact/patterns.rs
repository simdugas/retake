//! Secret patterns (ADR 0005 items 3 and 6): the built-in list, user patterns from
//! `retake.toml`, and finding matches in text.
//!
//! Every pattern has a known maximum match length in bytes. For built-ins it is computed
//! from the regex, which is written to be bounded; for user patterns it is computed too,
//! and a regex without an upper bound is rejected unless it declares `max_len`
//! (ADR 0005 item 6). The longest of them sizes the stream window ([`PatternSet::window`]).

use super::escapes;
use regex::Regex;

/// A built-in pattern: name (used in placeholders and in `retake.toml`), regex, what it
/// catches.
pub struct Builtin {
    pub name: &'static str,
    pub regex: &'static str,
    pub description: &'static str,
}

/// The built-in patterns, on by default. They are deliberately narrow: each starts with a
/// fixed, distinctive prefix, so ordinary prompt text does not trigger them.
pub const BUILTINS: &[Builtin] = &[
    Builtin {
        name: "anthropic-api-key",
        regex: r"sk-ant-[a-z]{3,5}[0-9]{2}-[A-Za-z0-9_-]{32,128}",
        description: "Anthropic API and admin keys (`sk-ant-api03-…`, `sk-ant-admin01-…`)",
    },
    Builtin {
        name: "openai-api-key",
        regex: r"sk-(?:(?:proj|svcacct|admin)-[A-Za-z0-9_-]{40,200}|[A-Za-z0-9]{48}\b)",
        description: "OpenAI project, service-account and admin keys (`sk-proj-…`), and \
                      legacy 48-character `sk-` keys",
    },
    Builtin {
        name: "aws-access-key-id",
        regex: r"\b(?:AKIA|ASIA|ABIA|ACCA)[A-Z0-9]{16}\b",
        description: "AWS access key IDs (`AKIA…`, `ASIA…`)",
    },
    Builtin {
        name: "github-token",
        regex: r"\b(?:gh[pousr]_[A-Za-z0-9]{36,251}|github_pat_[A-Za-z0-9_]{22,244})\b",
        description: "GitHub tokens (`ghp_`, `gho_`, `ghu_`, `ghs_`, `ghr_`, `github_pat_`)",
    },
    Builtin {
        name: "slack-token",
        regex: r"\bxox[abposr]-[A-Za-z0-9-]{10,250}",
        description: "Slack tokens (`xoxb-`, `xoxp-`, `xoxa-`, `xoxo-`, `xoxs-`, `xoxr-`)",
    },
    Builtin {
        name: "google-api-key",
        regex: r"\bAIza[0-9A-Za-z_-]{35}",
        description: "Google API keys (`AIza…`, 39 characters)",
    },
    Builtin {
        name: "pem-private-key",
        regex: r"-----BEGIN (?:[A-Z0-9]{1,10} ){0,3}PRIVATE KEY-----[A-Za-z0-9+/= \t\r\n\\:,-]{16,6144}?-----END (?:[A-Z0-9]{1,10} ){0,3}PRIVATE KEY-----",
        description: "PEM private key blocks, `BEGIN` to `END` (RSA, EC, OpenSSH, PKCS#8, \
                      encrypted), up to 6 KiB",
    },
];

/// Name of the pattern that redacts the run's own `RETAKE_TOKEN` (ADR 0006 item 3).
pub const TOKEN_PATTERN: &str = "retake-token";

/// One active pattern.
#[derive(Debug, Clone)]
pub struct Pattern {
    pub name: String,
    regex: Regex,
    /// Longest possible match, in bytes.
    pub max_len: usize,
    pub builtin: bool,
}

impl Pattern {
    /// A built-in pattern. Panics if the regex is invalid, unbounded or can match empty (a
    /// bug, covered by tests).
    pub fn builtin(b: &Builtin) -> Pattern {
        let lengths = lengths(b.regex).expect("built-in regex parses");
        assert!(lengths.min != Some(0), "built-in regex cannot match empty");
        let max_len = lengths.max.expect("built-in regex is bounded");
        Pattern {
            name: b.name.to_owned(),
            regex: Regex::new(b.regex).expect("built-in regex compiles"),
            max_len,
            builtin: true,
        }
    }

    /// A user pattern (ADR 0005 item 6): rejected if the regex is invalid, can match an
    /// empty string anywhere in a text (`x*`, `\b`, `^`), or has no upper bound and no
    /// `max_len`. A declared `max_len` may not be smaller than a computable bound.
    pub fn user(name: &str, regex: &str, declared: Option<usize>) -> anyhow::Result<Pattern> {
        validate_name(name)?;
        let compiled = Regex::new(regex)
            .map_err(|e| anyhow::anyhow!("pattern {name:?}: invalid regex: {e}"))?;
        let lengths = lengths(regex).map_err(|e| anyhow::anyhow!("pattern {name:?}: {e}"))?;
        if lengths.min == Some(0) {
            anyhow::bail!(
                "pattern {name:?}: the regex can match an empty string (e.g. `*`, `?`, `\\b` \
                 or `^` on its own), which redacts nothing; make it match at least one character"
            );
        }
        let max_len = match (lengths.max, declared) {
            (_, Some(0)) => anyhow::bail!("pattern {name:?}: max_len must be at least 1"),
            (Some(c), Some(d)) if d < c => anyhow::bail!(
                "pattern {name:?}: max_len = {d} is smaller than the longest match the \
                 regex allows ({c} bytes); remove max_len or raise it"
            ),
            (Some(c), _) => c,
            (None, Some(d)) => d,
            (None, None) => anyhow::bail!(
                "pattern {name:?}: the regex has no upper bound on its match length (e.g. \
                 `+`, `*` or `{{n,}}`), so a secret split across stream events could slip \
                 past the window; bound it (e.g. `{{8,64}}`) or declare max_len"
            ),
        };
        Ok(Pattern {
            name: name.to_owned(),
            regex: compiled,
            max_len,
            builtin: false,
        })
    }

    /// The run's `RETAKE_TOKEN`, matched literally; `None` for an empty token.
    pub fn token(token: &str) -> Option<Pattern> {
        (!token.is_empty()).then(|| Pattern {
            name: TOKEN_PATTERN.to_owned(),
            regex: Regex::new(&regex::escape(token)).expect("escaped literal compiles"),
            max_len: token.len(),
            builtin: true,
        })
    }
}

fn validate_name(name: &str) -> anyhow::Result<()> {
    let ok = !name.is_empty()
        && name.len() <= 40
        && name.starts_with(|c: char| c.is_ascii_lowercase() || c.is_ascii_digit())
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-');
    anyhow::ensure!(
        ok,
        "pattern name {name:?} must be 1-40 characters of a-z, 0-9 and `-`"
    );
    Ok(())
}

/// The shortest and longest match a regex allows, in bytes. `max` is `None` if the regex
/// is unbounded; `min` is `None` if it can never match.
pub struct Lengths {
    pub min: Option<usize>,
    pub max: Option<usize>,
}

/// The [`Lengths`] of the matches `regex` allows.
pub fn lengths(regex: &str) -> anyhow::Result<Lengths> {
    let hir = regex_syntax::Parser::new()
        .parse(regex)
        .map_err(|e| anyhow::anyhow!("invalid regex: {e}"))?;
    Ok(Lengths {
        min: hir.properties().minimum_len(),
        max: hir.properties().maximum_len(),
    })
}

/// A match of one pattern: byte range in the scanned text, the pattern's index, and how
/// many times the text's JSON escapes were decoded to find it
/// ([`super::escapes::Readings`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Found {
    pub start: usize,
    pub end: usize,
    pub pattern: usize,
    pub depth: usize,
}

/// All active patterns of a run.
#[derive(Debug, Clone, Default)]
pub struct PatternSet {
    patterns: Vec<Pattern>,
}

impl PatternSet {
    /// User patterns come first so they win ties (as in ADR 0008 item 14).
    pub fn new(mut user: Vec<Pattern>, builtins: Vec<Pattern>) -> PatternSet {
        user.extend(builtins);
        PatternSet { patterns: user }
    }

    pub fn patterns(&self) -> &[Pattern] {
        &self.patterns
    }

    pub fn name(&self, index: usize) -> &str {
        &self.patterns[index].name
    }

    pub fn is_empty(&self) -> bool {
        self.patterns.is_empty()
    }

    /// The longest possible match across all patterns (ADR 0005 item 6), in bytes.
    pub fn window(&self) -> usize {
        self.patterns.iter().map(|p| p.max_len).max().unwrap_or(0)
    }

    /// The spans to redact in `hay` that start at or after `from`, in order. Text before
    /// `from` is context only (for `\b`). Overlapping matches are merged into one span
    /// covering their union, so no part of a longer secret is left in clear when a
    /// shorter match overlaps it. The span is named after its first match: the earliest
    /// start, then the longest, then the earlier pattern (user patterns come first).
    pub fn find(&self, hay: &str, from: usize) -> Vec<Found> {
        self.find_in(hay, from, hay.len() + 1)
    }

    /// [`PatternSet::find`] for spans starting before `until`. A span starting before
    /// `until` still takes in the matches after `until` that overlap it.
    ///
    /// `hay` is scanned as it is and, if it holds JSON escapes, again with them blanked
    /// out ([`super::escapes::shadow`]) and with them decoded
    /// ([`super::escapes::Readings`], ADR 0005 item 5); the matches of all count. A
    /// span's depth is the greatest of its matches'.
    pub fn find_in(&self, hay: &str, from: usize, until: usize) -> Vec<Found> {
        let mut all = Vec::new();
        self.matches(hay, from, &mut all);
        if hay.contains('\\') {
            if let Some(shadow) = escapes::shadow(hay) {
                self.matches(&shadow, from, &mut all);
            }
            let readings = escapes::Readings::of(hay);
            for (depth, text) in readings.iter() {
                let first = all.len();
                self.matches(text, readings.from_text(depth, from), &mut all);
                for f in &mut all[first..] {
                    f.start = readings.to_text(depth, f.start);
                    f.end = readings.to_text(depth, f.end);
                    f.depth = depth;
                }
            }
        }
        all.sort_by_key(|f| (f.start, std::cmp::Reverse(f.end), f.pattern));
        let mut spans: Vec<Found> = Vec::new();
        for f in all {
            match spans.last_mut() {
                Some(last) if f.start < last.end => {
                    last.end = last.end.max(f.end);
                    last.depth = last.depth.max(f.depth);
                }
                _ if f.start >= until => break,
                _ => spans.push(f),
            }
        }
        spans
    }

    fn matches(&self, text: &str, from: usize, out: &mut Vec<Found>) {
        for (pattern, p) in self.patterns.iter().enumerate() {
            let mut at = from;
            while at <= text.len() {
                let Some(m) = p.regex.find_at(text, at) else {
                    break;
                };
                out.push(Found {
                    start: m.start(),
                    end: m.end(),
                    pattern,
                    depth: 0,
                });
                at = m.end();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn builtins() -> PatternSet {
        PatternSet::new(Vec::new(), BUILTINS.iter().map(Pattern::builtin).collect())
    }

    fn names(set: &PatternSet, text: &str) -> Vec<String> {
        set.find(text, 0)
            .iter()
            .map(|f| format!("{}={}", set.name(f.pattern), &text[f.start..f.end]))
            .collect()
    }

    #[test]
    fn builtins_are_bounded_and_named_safely() {
        for b in BUILTINS {
            let p = Pattern::builtin(b);
            assert!(
                p.max_len > 0 && p.max_len < 8192,
                "{} {}",
                b.name,
                p.max_len
            );
            validate_name(b.name).unwrap();
            assert!(!p.regex.is_match(""), "{}", b.name);
        }
        assert!(builtins().window() > 6144);
    }

    #[test]
    fn builtins_catch_known_formats() {
        let set = builtins();
        let ant = format!("sk-ant-api03-{}AA", "x1Y2".repeat(23));
        let oai = format!("sk-proj-{}", "Ab9_".repeat(30));
        let legacy = format!("sk-{}", "a1B2".repeat(12));
        let gh = format!("ghp_{}", "a1B2".repeat(9));
        let pat = format!("github_pat_11{}", "AB_cd".repeat(16));
        let cases = [
            ("anthropic-api-key", ant.as_str()),
            ("openai-api-key", oai.as_str()),
            ("openai-api-key", legacy.as_str()),
            ("aws-access-key-id", "AKIAIOSFODNN7EXAMPLE"),
            ("github-token", gh.as_str()),
            ("github-token", pat.as_str()),
            (
                "slack-token",
                "xoxb-123456789012-1234567890123-AbCdEfGhIjKl",
            ),
            ("google-api-key", "AIzaSyA1234567890abcdefghijklmnopqrstuv"),
        ];
        for (name, secret) in cases {
            let text = format!("key: {secret} end");
            assert_eq!(names(&set, &text), [format!("{name}={secret}")], "{text}");
        }
        let pem = "-----BEGIN RSA PRIVATE KEY-----\nMIIEowIBAAKCAQEA0Z3VS5JJcds3xfn\n/ygWyF8PbnGy0AHB7MaGBir/JXHFOq==\n-----END RSA PRIVATE KEY-----";
        assert_eq!(names(&set, pem), [format!("pem-private-key={pem}")]);
        let escaped = pem.replace('\n', "\\n");
        assert_eq!(names(&set, &escaped).len(), 1);
    }

    #[test]
    fn builtins_leave_ordinary_text_alone() {
        let set = builtins();
        for text in [
            "Use sk-learn-style pipelines; ask-ant-colony questions.",
            "The AKIA prefix marks AWS keys; ghp_ is GitHub's.",
            "xoxb- tokens are Slack's. AIza is Google's prefix.",
            "-----BEGIN PUBLIC KEY-----\nMIIBIjANBgkqhkiG9w0BAQEFAAOCAQ8A\n-----END PUBLIC KEY-----",
            "refund half of order 100",
        ] {
            assert!(
                names(&set, text).is_empty(),
                "{text}: {:?}",
                names(&set, text)
            );
        }
    }

    #[test]
    fn user_patterns_must_be_bounded() {
        assert_eq!(
            Pattern::user("emp", r"EMP-[0-9]{6}", None).unwrap().max_len,
            10
        );
        let err = Pattern::user("tok", r"tok_\w+", None).unwrap_err();
        assert!(err.to_string().contains("max_len"), "{err}");
        assert_eq!(
            Pattern::user("tok", r"tok_\w+", Some(64)).unwrap().max_len,
            64
        );
        assert!(Pattern::user("emp", r"EMP-[0-9]{6}", Some(4)).is_err());
        assert!(Pattern::user("e", r"x*", Some(4)).is_err(), "matches empty");
        assert!(Pattern::user("e", r"(", None).is_err());
        for bad in ["", "Upper", "has space", "quote\"", "-lead"] {
            assert!(Pattern::user(bad, "abc", None).is_err(), "{bad}");
        }
    }

    #[test]
    fn user_patterns_that_can_match_empty_somewhere_are_rejected() {
        for regex in [r"\b", r"^", r"$", r"(?m)^", r"\B", r"a?\b", r"\bkey|\b"] {
            let (tx, rx) = std::sync::mpsc::channel();
            std::thread::spawn(move || {
                let found = Pattern::user("empty", regex, None)
                    .map(|p| PatternSet::new(vec![p], Vec::new()).find("a word here", 0));
                tx.send(found.map_err(|e| e.to_string())).unwrap();
            });
            let result = rx
                .recv_timeout(std::time::Duration::from_secs(5))
                .unwrap_or_else(|_| panic!("{regex}: finding matches did not finish"));
            let err = result.expect_err(regex);
            assert!(err.contains("empty"), "{regex}: {err}");
        }
    }

    #[test]
    fn overlaps_resolve_earliest_then_longest_then_user_first() {
        let user = vec![Pattern::user("short", "sk-ant-api03", None).unwrap()];
        let set = PatternSet::new(user, BUILTINS.iter().map(Pattern::builtin).collect());
        let key = format!("sk-ant-api03-{}", "a".repeat(40));
        assert_eq!(names(&set, &key), [format!("anthropic-api-key={key}")]);
        let user = vec![Pattern::user("mine", "AKIA[A-Z0-9]{16}", None).unwrap()];
        let set = PatternSet::new(user, BUILTINS.iter().map(Pattern::builtin).collect());
        assert_eq!(
            names(&set, "AKIAIOSFODNN7EXAMPLE"),
            ["mine=AKIAIOSFODNN7EXAMPLE"]
        );
    }

    const KEY: &str = "sk-ant-api03-abcdefghijklmnopqrstuvwxyz0123456789ABCDEFGHIJ_-xyz";
    const SLACK: &str = "xoxb-123456789012-1234567890123-AbCdEfGhIjKl";
    const GH: &str = "ghp_abcdefghijklmnopqrstuvwxyz0123456789";

    #[test]
    fn overlapping_matches_are_redacted_as_their_union() {
        let user = vec![Pattern::user("bearer", r"Bearer [A-Za-z0-9._-]{8,40}", None).unwrap()];
        let set = PatternSet::new(user, BUILTINS.iter().map(Pattern::builtin).collect());
        let text = format!("Authorization: Bearer {KEY} end");
        assert_eq!(names(&set, &text), [format!("bearer=Bearer {KEY}")]);
        let text = format!("{SLACK}-{GH} end");
        assert_eq!(
            names(&builtins(), &text),
            [format!("slack-token={SLACK}-{GH}")]
        );
    }

    #[test]
    fn a_chain_of_overlaps_is_one_span() {
        let user = vec![
            Pattern::user("p1", r"A[0-9]{7}", None).unwrap(),
            Pattern::user("p2", r"9[A-Z]{7}", None).unwrap(),
        ];
        let set = PatternSet::new(user, Vec::new());
        let chain = format!("A000000{}9CCCCCCC", "9CCCCCCA000000".repeat(3));
        let text = format!("x {chain} y");
        assert_eq!(names(&set, &text), [format!("p1={chain}")]);
    }

    #[test]
    fn a_match_starting_before_until_takes_the_overlaps_after_it() {
        let text = format!("{SLACK}-{GH} end");
        let found = builtins().find_in(&text, 0, 1);
        assert_eq!(found.len(), 1);
        assert_eq!(
            (found[0].start, found[0].end),
            (0, SLACK.len() + 1 + GH.len())
        );
        assert!(
            builtins().find_in(&text, 1, SLACK.len() + 1).is_empty(),
            "starts at 0"
        );
    }

    #[test]
    fn token_is_literal() {
        assert!(Pattern::token("").is_none());
        let p = Pattern::token("a.b+c").unwrap();
        assert!(p.regex.is_match("x a.b+c y"));
        assert!(!p.regex.is_match("aXb+c"));
        assert_eq!(p.max_len, 5);
    }
}
