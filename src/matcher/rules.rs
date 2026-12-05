//! Normalization rules (ADR 0008): user rules from `[match]` in `retake.toml`, the
//! built-in normalizers, and the structural switches. [`super::pipeline`] applies them.

use super::select::{RawPath, Region, Selector};
use regex::Regex;

/// A built-in regex normalizer (ADR 0008 item 9).
pub struct Builtin {
    pub name: &'static str,
    pub regex: &'static str,
    /// Placeholder kind: matches become `<KIND_1>`, `<KIND_2>`, ...
    pub kind: &'static str,
    pub on: bool,
    /// Default scope: everywhere except these regions.
    pub except: &'static [Region],
}

pub const BUILTINS: &[Builtin] = &[
    Builtin {
        name: "uuid",
        regex: r"\b[0-9a-fA-F]{8}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{12}\b",
        kind: "UUID",
        on: true,
        except: &[],
    },
    Builtin {
        name: "iso-timestamp",
        regex: r"\b[0-9]{4}-[0-9]{2}-[0-9]{2}[T ][0-9]{2}:[0-9]{2}(?::[0-9]{2}(?:[.,][0-9]{1,9})?)?(?:Z|[+-][0-9]{2}:?[0-9]{2}\b)?",
        kind: "TIMESTAMP",
        on: true,
        except: &[Region::UserMessages],
    },
    Builtin {
        name: "temp-path",
        regex: r#"(?:(?:/private)?/var/folders|/tmp)/[^\s"'<>`,]+|(?i:[a-z]:\\(?:Users\\[^\\\s"'<>]+\\AppData\\Local\\Temp|Windows\\Temp))\\[^\s"'<>`,]+"#,
        kind: "TEMP_PATH",
        on: true,
        except: &[],
    },
    Builtin {
        name: "iso-date",
        regex: r"\b[0-9]{4}-[0-9]{2}-[0-9]{2}\b",
        kind: "DATE",
        on: false,
        except: &[],
    },
    Builtin {
        name: "unix-timestamp",
        regex: r"\b[0-9]{10}\b",
        kind: "UNIX_TIME",
        on: false,
        except: &[],
    },
];

/// Structural normalizations (ADR 0008 items 10–12), on by default; each can be turned
/// off in `[match.builtins]`.
pub const CRLF: &str = "crlf";
pub const EMBEDDED_JSON: &str = "embedded-json";
pub const UNORDERED_TOOLS: &str = "unordered-tool-definitions";
pub const STRUCTURAL: &[&str] = &[CRLF, EMBEDDED_JSON, UNORDERED_TOOLS];

/// The name redaction goes by in the pipeline (ADR 0007 item 16a). It is configured in
/// `[redact]`, not here.
pub const REDACTION: &str = "redaction";

/// What a rule does.
#[derive(Debug, Clone)]
pub enum Action {
    /// Regex replacement: each match becomes a numbered `<KIND_n>` placeholder.
    Replace { regex: Regex, kind: String },
    /// JSON numbers within this absolute difference compare equal (ADR 0008 item 13).
    Tolerance(f64),
    /// Binary parts of this media range match any content of the range (ADR 0009
    /// item 2).
    AnyMedia(crate::redact::body::MediaRange),
}

/// One rule, user or built-in.
#[derive(Debug, Clone)]
pub struct Rule {
    pub name: String,
    pub builtin: bool,
    pub select: Vec<Selector>,
    pub except: Vec<Selector>,
    /// Globs on test IDs; empty means every test (ADR 0008 item 8).
    pub tests: Vec<String>,
    pub action: Action,
}

impl Rule {
    /// Whether the rule applies to a take recorded for `test_id` (`None` for
    /// `_main.take`). A rule limited to tests never applies to a take without a test.
    pub fn applies_to(&self, test_id: Option<&str>) -> bool {
        self.tests.is_empty()
            || test_id.is_some_and(|id| self.tests.iter().any(|g| glob_match(g, id)))
    }

    pub fn builtin(b: &Builtin) -> Rule {
        Rule {
            name: b.name.to_owned(),
            builtin: true,
            select: vec![Selector::All],
            except: b.except.iter().map(|r| Selector::Region(*r)).collect(),
            tests: Vec::new(),
            action: Action::Replace {
                regex: Regex::new(b.regex).expect("built-in regex compiles"),
                kind: b.kind.to_owned(),
            },
        }
    }
}

/// Structural switches.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Structural {
    pub crlf: bool,
    pub embedded_json: bool,
    pub unordered_tools: bool,
}

impl Default for Structural {
    fn default() -> Self {
        Structural {
            crlf: true,
            embedded_json: true,
            unordered_tools: true,
        }
    }
}

/// Every normalization rule of a run.
#[derive(Debug, Clone)]
pub struct MatchRules {
    /// User rules in file order, then built-ins in [`BUILTINS`] order: the tie-break
    /// order of ADR 0008 item 14.
    pub rules: Vec<Rule>,
    pub structural: Structural,
    /// Arrays compared as unordered collections (`unordered = [...]`).
    pub unordered: Vec<RawPath>,
}

impl Default for MatchRules {
    fn default() -> Self {
        MatchRules {
            rules: BUILTINS
                .iter()
                .filter(|b| b.on)
                .map(Rule::builtin)
                .collect(),
            structural: Structural::default(),
            unordered: Vec::new(),
        }
    }
}

impl MatchRules {
    /// The rules that apply to a take recorded for `test_id`.
    pub fn for_test(&self, test_id: Option<&str>) -> MatchRules {
        MatchRules {
            rules: self
                .rules
                .iter()
                .filter(|r| r.applies_to(test_id))
                .cloned()
                .collect(),
            ..self.clone()
        }
    }
}

/// Rule names appear in summaries; kinds appear in placeholders.
pub fn validate_name(name: &str) -> anyhow::Result<()> {
    let ok = !name.is_empty()
        && name.len() <= 40
        && name.starts_with(|c: char| c.is_ascii_lowercase() || c.is_ascii_digit())
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-');
    anyhow::ensure!(
        ok,
        "rule name {name:?} must be 1-40 characters of a-z, 0-9 and `-`"
    );
    anyhow::ensure!(
        !is_reserved(name),
        "rule name {name:?} is the name of a built-in"
    );
    Ok(())
}

pub fn is_reserved(name: &str) -> bool {
    name == REDACTION || STRUCTURAL.contains(&name) || BUILTINS.iter().any(|b| b.name == name)
}

pub fn validate_kind(kind: &str) -> anyhow::Result<()> {
    let ok = !kind.is_empty()
        && kind.len() <= 40
        && kind
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-');
    anyhow::ensure!(
        ok,
        "replace = {kind:?} must be 1-40 characters of A-Z, a-z, 0-9, `_` and `-`"
    );
    Ok(())
}

/// Glob on test IDs: `*` matches any run of characters (including `/` and `:`), `?` any
/// one character; everything else matches itself.
pub fn glob_match(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = text.chars().collect();
    let (mut pi, mut ti) = (0, 0);
    let mut star: Option<(usize, usize)> = None;
    while ti < t.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == t[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star = Some((pi, ti));
            pi += 1;
        } else if let Some((sp, st)) = star {
            pi = sp + 1;
            ti = st + 1;
            star = Some((sp, st + 1));
        } else {
            return false;
        }
    }
    p[pi..].iter().all(|c| *c == '*')
}

#[cfg(test)]
mod tests {
    use super::*;

    fn finds(name: &str, text: &str) -> Vec<String> {
        let b = BUILTINS.iter().find(|b| b.name == name).unwrap();
        Regex::new(b.regex)
            .unwrap()
            .find_iter(text)
            .map(|m| m.as_str().to_owned())
            .collect()
    }

    #[test]
    fn builtins_catch_what_they_name() {
        assert_eq!(
            finds("uuid", "id 123e4567-e89b-12d3-a456-426614174000."),
            ["123e4567-e89b-12d3-a456-426614174000"]
        );
        assert_eq!(
            finds(
                "iso-timestamp",
                "now 2026-12-05T10:11:12.345Z, then 2026-12-05 10:11 and 2026-12-05T10:11:12+02:00"
            ),
            [
                "2026-12-05T10:11:12.345Z",
                "2026-12-05 10:11",
                "2026-12-05T10:11:12+02:00"
            ]
        );
        assert!(finds("iso-timestamp", "on 2026-12-05 only").is_empty());
        assert_eq!(
            finds(
                "temp-path",
                "wrote /tmp/pytest-1/out.txt and /var/folders/x1/T/abc, C:\\Users\\me\\AppData\\Local\\Temp\\f.txt"
            ),
            [
                "/tmp/pytest-1/out.txt",
                "/var/folders/x1/T/abc",
                "C:\\Users\\me\\AppData\\Local\\Temp\\f.txt"
            ]
        );
        assert_eq!(finds("iso-date", "on 2026-12-05."), ["2026-12-05"]);
        assert_eq!(
            finds("unix-timestamp", "t=1764930000 n=12345"),
            ["1764930000"]
        );
        for b in BUILTINS {
            assert!(!Regex::new(b.regex).unwrap().is_match(""), "{}", b.name);
            validate_kind(b.kind).unwrap();
        }
    }

    #[test]
    fn globs() {
        assert!(glob_match("tests/a.py::*", "tests/a.py::test_x[1]"));
        assert!(glob_match("*::test_?", "x.py::test_y"));
        assert!(!glob_match("tests/a.py::*", "tests/b.py::t"));
        assert!(glob_match("*", ""));
        assert!(!glob_match("a", "ab"));
    }

    #[test]
    fn defaults_and_test_filter() {
        let d = MatchRules::default();
        let names: Vec<_> = d.rules.iter().map(|r| r.name.as_str()).collect();
        assert_eq!(names, ["uuid", "iso-timestamp", "temp-path"]);
        let mut r = d.clone();
        r.rules[0].tests = vec!["a::*".into()];
        assert_eq!(r.for_test(Some("a::b")).rules.len(), 3);
        assert_eq!(r.for_test(Some("c::b")).rules.len(), 2);
        assert_eq!(r.for_test(None).rules.len(), 2);
    }
}
