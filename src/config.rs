//! `retake.toml`: project configuration.
//!
//! Found in the current directory, or given with `--config` / `RETAKE_CONFIG`. This
//! file holds redaction (ADR 0005), extra headers, and replay matching rules (ADR 0008).
//! Unknown keys are an error.
//!
//! ```toml
//! [redact]
//! builtins = true                      # false turns every built-in pattern off
//! disable  = ["google-api-key"]        # or turn some off by name
//!
//! [[redact.patterns]]
//! name    = "employee-id"              # used in the placeholder: <redacted:employee-id:1>
//! regex   = 'EMP-[0-9]{6}'
//! # max_len = 64                       # required when the regex has no upper bound
//!
//! [headers]
//! request  = [{ name = "x-tenant", match = true }]
//! response = [{ name = "x-ratelimit-remaining" }]
//!
//! [match]
//! unordered = ["/metadata/tags"]       # raw paths of arrays compared in any order
//!
//! [match.builtins]
//! iso-date = true                      # turn an off-by-default built-in on
//! temp-path = false                    # or one off
//! uuid = { select = ["tool_results", "tool_call_args"] }   # or re-scope it
//!
//! [[match.rules]]
//! name    = "prompt-date"
//! select  = "system"                   # a selector, `all`, a raw path, or a list
//! pattern = '\d{4}-\d{2}-\d{2}'
//! replace = "DATE"                     # <DATE_1>, <DATE_2>, ...
//! tests   = ["tests/agent/test_booking.py::*"]
//!
//! [[match.rules]]
//! name      = "price-noise"
//! select    = "tool_results"
//! tolerance = 1e-9
//!
//! [[match.rules]]
//! name   = "screenshots"                # binary parts: any image matches (ADR 0009)
//! select = "user_messages"
//! media  = "image/*"
//! match  = "any"
//! ```

use crate::matcher::rules::{self, Action, BUILTINS as MATCH_BUILTINS, MatchRules, Rule};
use crate::matcher::select::{RawPath, Selector};
use crate::redact::body::MediaRange;
use crate::redact::patterns::{BUILTINS, Pattern, PatternSet, TOKEN_PATTERN};
use anyhow::Context;
use serde::Deserialize;
use std::path::{Path, PathBuf};

/// The file name looked for in the current directory.
pub const FILE_NAME: &str = "retake.toml";

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct FileConfig {
    #[serde(default)]
    redact: RedactSection,
    #[serde(default)]
    headers: HeadersSection,
    #[serde(default, rename = "match")]
    match_section: MatchSection,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RedactSection {
    #[serde(default = "yes")]
    builtins: bool,
    #[serde(default)]
    disable: Vec<String>,
    #[serde(default)]
    patterns: Vec<PatternEntry>,
}

impl Default for RedactSection {
    fn default() -> Self {
        RedactSection {
            builtins: true,
            disable: Vec::new(),
            patterns: Vec::new(),
        }
    }
}

fn yes() -> bool {
    true
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct PatternEntry {
    name: String,
    regex: String,
    max_len: Option<usize>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct HeadersSection {
    #[serde(default)]
    request: Vec<RequestHeaderEntry>,
    #[serde(default)]
    response: Vec<ResponseHeaderEntry>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RequestHeaderEntry {
    name: String,
    /// Required: whether the header counts for replay matching (ADR 0007 item 16).
    #[serde(rename = "match")]
    matches: bool,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ResponseHeaderEntry {
    name: String,
}

/// A request header added to the allow-list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExtraHeader {
    /// Lowercase.
    pub name: String,
    /// Whether it counts for matching (ADR 0007 item 16).
    pub matches: bool,
}

/// The loaded configuration.
#[derive(Debug, Clone)]
pub struct Config {
    /// The file it came from; `None` when there is no `retake.toml`.
    pub source: Option<PathBuf>,
    /// User patterns, in file order.
    pub patterns: Vec<Pattern>,
    /// Built-in patterns still on.
    pub builtins: Vec<Pattern>,
    pub request_headers: Vec<ExtraHeader>,
    /// Lowercase.
    pub response_headers: Vec<String>,
    /// Normalization rules for replay matching (ADR 0008).
    pub match_rules: MatchRules,
}

impl Default for Config {
    fn default() -> Config {
        Config::from_file(FileConfig::default(), None).expect("defaults are valid")
    }
}

/// Headers that may never be added: credentials, cookies, and Retake's own test-ID
/// header (ADR 0005 item 2, ADR 0006 item 10).
const NEVER_RECORDED: &[&str] = &[
    "authorization",
    "proxy-authorization",
    "x-api-key",
    "api-key",
    "cookie",
    "set-cookie",
    "x-retake-test",
];

impl Config {
    /// Loads `explicit` (from `--config` / `RETAKE_CONFIG`; it must exist), else
    /// `retake.toml` in the current directory if there is one, else the defaults.
    pub fn load(explicit: Option<&Path>) -> anyhow::Result<Config> {
        let path = match explicit {
            Some(p) => p.to_owned(),
            None => {
                let p = PathBuf::from(FILE_NAME);
                if !p.exists() {
                    return Ok(Config::default());
                }
                p
            }
        };
        let text = std::fs::read_to_string(&path)
            .with_context(|| format!("cannot read {}", path.display()))?;
        Config::parse(&text, Some(path.clone())).with_context(|| format!("{}", path.display()))
    }

    /// Parses and checks the file's text.
    pub fn parse(text: &str, source: Option<PathBuf>) -> anyhow::Result<Config> {
        let file: FileConfig = toml::from_str(text).map_err(|e| anyhow::anyhow!("{e}"))?;
        let config = Config::from_file(file, source)?;
        // ADR 0012 item 2: every file Retake accepts matches schema/retake-toml.schema.json.
        if cfg!(debug_assertions) {
            let table: toml::Table = toml::from_str(text)?;
            crate::schema::debug_check(crate::schema::retake_toml(), "retake.toml", &table)?;
        }
        Ok(config)
    }

    fn from_file(file: FileConfig, source: Option<PathBuf>) -> anyhow::Result<Config> {
        let match_rules = file.match_section.build()?;
        let redact = file.redact;
        for name in &redact.disable {
            anyhow::ensure!(
                name != TOKEN_PATTERN,
                "[redact] disable: {TOKEN_PATTERN:?} cannot be turned off"
            );
            anyhow::ensure!(
                BUILTINS.iter().any(|b| b.name == name),
                "[redact] disable: no built-in pattern is called {name:?} (built-ins: {})",
                BUILTINS
                    .iter()
                    .map(|b| b.name)
                    .collect::<Vec<_>>()
                    .join(", ")
            );
        }
        let builtins = BUILTINS
            .iter()
            .filter(|b| redact.builtins && !redact.disable.iter().any(|d| d == b.name))
            .map(Pattern::builtin)
            .collect();
        let mut patterns: Vec<Pattern> = Vec::new();
        for entry in &redact.patterns {
            anyhow::ensure!(
                entry.name != TOKEN_PATTERN && !patterns.iter().any(|p| p.name == entry.name),
                "[[redact.patterns]]: the name {:?} is already used",
                entry.name
            );
            patterns.push(
                Pattern::user(&entry.name, &entry.regex, entry.max_len)
                    .context("[[redact.patterns]]")?,
            );
        }

        let mut request_headers: Vec<ExtraHeader> = Vec::new();
        for h in file.headers.request {
            let name = header_name(&h.name, "request")?;
            anyhow::ensure!(
                !request_headers.iter().any(|x| x.name == name),
                "[headers] request: {name:?} is listed twice"
            );
            request_headers.push(ExtraHeader {
                name,
                matches: h.matches,
            });
        }
        let mut response_headers: Vec<String> = Vec::new();
        for h in file.headers.response {
            let name = header_name(&h.name, "response")?;
            anyhow::ensure!(
                !response_headers.contains(&name),
                "[headers] response: {name:?} is listed twice"
            );
            response_headers.push(name);
        }
        Ok(Config {
            source,
            patterns,
            builtins,
            request_headers,
            response_headers,
            match_rules,
        })
    }

    /// The patterns of a run: user patterns, then built-ins, then the run's
    /// `RETAKE_TOKEN` (ADR 0006 item 3) when there is one.
    pub fn pattern_set(&self, token: Option<&str>) -> PatternSet {
        let mut builtins = self.builtins.clone();
        builtins.extend(token.filter(|t| !t.is_empty()).map(Pattern::token));
        PatternSet::new(self.patterns.clone(), builtins)
    }
}

/// `[match]` (ADR 0008).
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct MatchSection {
    /// Built-in name → `true`/`false`, or a table re-scoping it.
    #[serde(default)]
    builtins: toml::Table,
    /// Raw paths of arrays compared as unordered collections.
    #[serde(default)]
    unordered: Vec<String>,
    #[serde(default)]
    rules: Vec<RuleEntry>,
}

/// One or several selectors.
#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum OneOrMany {
    One(String),
    Many(Vec<String>),
}

impl OneOrMany {
    fn selectors(&self, what: &str) -> anyhow::Result<Vec<Selector>> {
        let list = match self {
            OneOrMany::One(s) => std::slice::from_ref(s),
            OneOrMany::Many(v) => v.as_slice(),
        };
        anyhow::ensure!(!list.is_empty(), "{what} is empty");
        list.iter()
            .map(|s| Selector::parse(s).with_context(|| what.to_owned()))
            .collect()
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RuleEntry {
    name: String,
    select: OneOrMany,
    #[serde(default)]
    except: Option<OneOrMany>,
    pattern: Option<String>,
    replace: Option<String>,
    #[serde(default)]
    tests: Vec<String>,
    tolerance: Option<f64>,
    /// A relaxed binary rule (ADR 0009 item 2): parts of this media range match any
    /// content. Goes with `match = "any"`.
    media: Option<String>,
    #[serde(rename = "match")]
    match_: Option<String>,
}

/// A built-in re-scoped in `[match.builtins]`.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct BuiltinEntry {
    #[serde(default = "yes")]
    enabled: bool,
    select: Option<OneOrMany>,
    except: Option<OneOrMany>,
    #[serde(default)]
    tests: Vec<String>,
}

fn except_list(except: &Option<OneOrMany>, what: &str) -> anyhow::Result<Vec<Selector>> {
    except
        .as_ref()
        .map(|e| e.selectors(what))
        .transpose()
        .map(Option::unwrap_or_default)
}

fn check_tests(tests: &[String], what: &str) -> anyhow::Result<()> {
    anyhow::ensure!(
        tests.iter().all(|t| !t.is_empty()),
        "{what}: tests holds an empty glob"
    );
    Ok(())
}

impl MatchSection {
    fn build(self) -> anyhow::Result<MatchRules> {
        let mut out = MatchRules {
            rules: Vec::new(),
            structural: Default::default(),
            unordered: Vec::new(),
        };
        for entry in self.rules {
            let what = format!("[[match.rules]] {:?}", entry.name);
            rules::validate_name(&entry.name).context(what.clone())?;
            anyhow::ensure!(
                !out.rules.iter().any(|r| r.name == entry.name),
                "{what}: the name is already used"
            );
            check_tests(&entry.tests, &what)?;
            let media = match (&entry.media, &entry.match_) {
                (Some(media), Some(m)) => {
                    anyhow::ensure!(
                        m == "any",
                        "{what}: match = {m:?}; the only value is \"any\""
                    );
                    anyhow::ensure!(
                        entry.pattern.is_none()
                            && entry.replace.is_none()
                            && entry.tolerance.is_none(),
                        "{what}: a rule has `pattern` and `replace`, `tolerance`, or `media` and \
                         `match`, never more than one of them"
                    );
                    Some(Action::AnyMedia(
                        MediaRange::parse(media).map_err(|e| anyhow::anyhow!("{what}: {e}"))?,
                    ))
                }
                (None, None) => None,
                _ => anyhow::bail!("{what}: `media` and `match` go together"),
            };
            let action = match (&entry.pattern, &entry.replace, entry.tolerance) {
                _ if media.is_some() => media.expect("checked"),
                (Some(pattern), Some(replace), None) => {
                    rules::validate_kind(replace).context(what.clone())?;
                    let regex = regex::Regex::new(pattern)
                        .map_err(|e| anyhow::anyhow!("{what}: invalid regex: {e}"))?;
                    Action::Replace {
                        regex,
                        kind: replace.clone(),
                    }
                }
                (None, None, Some(t)) => {
                    anyhow::ensure!(
                        t.is_finite() && t >= 0.0,
                        "{what}: tolerance must be a number >= 0"
                    );
                    Action::Tolerance(t)
                }
                (None, None, None) => anyhow::bail!(
                    "{what}: needs `pattern` and `replace`, `tolerance`, or `media` and `match`"
                ),
                (_, _, Some(_)) => {
                    anyhow::bail!("{what}: `tolerance` cannot be combined with `pattern`")
                }
                _ => anyhow::bail!("{what}: `pattern` and `replace` go together"),
            };
            out.rules.push(Rule {
                select: entry.select.selectors(&format!("{what} select"))?,
                except: except_list(&entry.except, &format!("{what} except"))?,
                name: entry.name,
                builtin: false,
                tests: entry.tests,
                action,
            });
        }

        for name in self.builtins.keys() {
            anyhow::ensure!(
                MATCH_BUILTINS.iter().any(|b| b.name == name)
                    || rules::STRUCTURAL.contains(&name.as_str()),
                "[match.builtins]: no built-in is called {name:?} (built-ins: {}, {})",
                MATCH_BUILTINS
                    .iter()
                    .map(|b| b.name)
                    .collect::<Vec<_>>()
                    .join(", "),
                rules::STRUCTURAL.join(", ")
            );
        }
        for &name in rules::STRUCTURAL {
            let on = match self.builtins.get(name) {
                None => true,
                Some(toml::Value::Boolean(b)) => *b,
                Some(_) => anyhow::bail!("[match.builtins] {name}: must be true or false"),
            };
            let s = &mut out.structural;
            match name {
                rules::CRLF => s.crlf = on,
                rules::EMBEDDED_JSON => s.embedded_json = on,
                _ => s.unordered_tools = on,
            }
        }
        for b in MATCH_BUILTINS {
            let what = format!("[match.builtins] {}", b.name);
            let mut rule = Rule::builtin(b);
            let on = match self.builtins.get(b.name) {
                None => b.on,
                Some(toml::Value::Boolean(on)) => *on,
                Some(v) => {
                    let entry: BuiltinEntry = v
                        .clone()
                        .try_into()
                        .map_err(|e| anyhow::anyhow!("{what}: {e}"))?;
                    check_tests(&entry.tests, &what)?;
                    if let Some(select) = &entry.select {
                        rule.select = select.selectors(&format!("{what} select"))?;
                        rule.except = Vec::new();
                    }
                    if entry.except.is_some() {
                        rule.except = except_list(&entry.except, &format!("{what} except"))?;
                    }
                    rule.tests = entry.tests;
                    entry.enabled
                }
            };
            if on {
                out.rules.push(rule);
            }
        }

        for path in self.unordered {
            out.unordered
                .push(RawPath::parse(&path).context("[match] unordered")?);
        }
        Ok(out)
    }
}

fn header_name(name: &str, section: &str) -> anyhow::Result<String> {
    let lower = name.trim().to_ascii_lowercase();
    let valid = !lower.is_empty()
        && lower
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b));
    anyhow::ensure!(valid, "[headers] {section}: {name:?} is not a header name");
    anyhow::ensure!(
        !NEVER_RECORDED.contains(&lower.as_str()),
        "[headers] {section}: {lower:?} carries credentials and is never recorded"
    );
    Ok(lower)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_file_is_the_defaults() {
        let c = Config::parse("", None).unwrap();
        assert_eq!(c.builtins.len(), BUILTINS.len());
        assert!(c.patterns.is_empty() && c.request_headers.is_empty());
        assert_eq!(
            c.pattern_set(Some("tok")).patterns().len(),
            BUILTINS.len() + 1
        );
    }

    #[test]
    fn parses_the_documented_example() {
        let c = Config::parse(
            r#"
            [redact]
            disable = ["google-api-key"]
            [[redact.patterns]]
            name = "employee-id"
            regex = 'EMP-[0-9]{6}'
            [[redact.patterns]]
            name = "session"
            regex = 'sess_\w+'
            max_len = 64
            [headers]
            request = [{ name = "X-Tenant", match = true }, { name = "x-trace", match = false }]
            response = [{ name = "x-ratelimit-remaining" }]
            "#,
            None,
        )
        .unwrap();
        assert_eq!(c.builtins.len(), BUILTINS.len() - 1);
        assert_eq!(c.patterns.len(), 2);
        assert_eq!(c.patterns[1].max_len, 64);
        assert_eq!(
            c.request_headers[0],
            ExtraHeader {
                name: "x-tenant".into(),
                matches: true
            }
        );
        assert_eq!(c.response_headers, ["x-ratelimit-remaining"]);
        let off = Config::parse("[redact]\nbuiltins = false\n", None).unwrap();
        assert!(off.builtins.is_empty());
    }

    #[test]
    fn rejects_bad_files() {
        for (text, needle) in [
            ("colour = 1", "unknown field"),
            ("[redact]\nfoo = 1", "unknown field"),
            ("[redact]\ndisable = ['nope']", "no built-in"),
            (
                "[redact]\ndisable = ['retake-token']",
                "cannot be turned off",
            ),
            (
                "[[redact.patterns]]\nname = 'a'\nregex = 'x+'",
                "no upper bound",
            ),
            (
                "[[redact.patterns]]\nname = 'a'\nregex = 'x'\n[[redact.patterns]]\nname = 'a'\nregex = 'y'",
                "already used",
            ),
            ("[headers]\nrequest = [{ name = 'x-a' }]", "match"),
            (
                "[headers]\nrequest = [{ name = 'X-Api-Key', match = false }]",
                "credentials",
            ),
            (
                "[headers]\nresponse = [{ name = 'set-cookie' }]",
                "credentials",
            ),
            (
                "[headers]\nresponse = [{ name = 'x', match = true }]",
                "unknown field",
            ),
            (
                "[headers]\nrequest = [{ name = 'bad name', match = true }]",
                "not a header",
            ),
        ] {
            let err = format!("{:#}", Config::parse(text, None).unwrap_err());
            assert!(err.contains(needle), "{text}: {err}");
        }
    }

    #[test]
    fn parses_match_rules() {
        use crate::matcher::select::Region;
        let c = Config::parse(
            r#"
            [match]
            unordered = ["/metadata/tags"]
            [match.builtins]
            iso-date = true
            temp-path = false
            crlf = false
            uuid = { select = ["tool_results", "/metadata/user_id"], tests = ["a::*"] }
            [[match.rules]]
            name = "prompt-date"
            select = "system"
            pattern = '\d{4}'
            replace = "YEAR"
            [[match.rules]]
            name = "price"
            select = ["tool_results"]
            except = "user_messages"
            tolerance = 0.01
            [[match.rules]]
            name = "screenshots"
            select = "user_messages"
            media = "image/*"
            match = "any"
            tests = ["tests/test_screenshot_*"]
            "#,
            None,
        )
        .unwrap();
        let m = &c.match_rules;
        let names: Vec<_> = m.rules.iter().map(|r| r.name.as_str()).collect();
        assert_eq!(
            names,
            [
                "prompt-date",
                "price",
                "screenshots",
                "uuid",
                "iso-timestamp",
                "iso-date"
            ]
        );
        assert!(matches!(&m.rules[2].action, Action::AnyMedia(r) if r.as_str() == "image/*"));
        assert_eq!(m.rules[2].tests, ["tests/test_screenshot_*"]);
        assert_eq!(m.rules[3].select.len(), 2);
        assert!(m.rules[3].except.is_empty());
        assert_eq!(m.rules[3].tests, ["a::*"]);
        assert_eq!(m.rules[1].except, [Selector::Region(Region::UserMessages)]);
        assert!(matches!(m.rules[1].action, Action::Tolerance(t) if t == 0.01));
        assert!(!m.structural.crlf && m.structural.embedded_json);
        assert_eq!(m.unordered[0].text, "/metadata/tags");
        let d = Config::parse("", None).unwrap().match_rules;
        assert_eq!(d.rules.len(), 3);
    }

    #[test]
    fn rejects_bad_match_rules() {
        let rule = |body: &str| format!("[[match.rules]]\nname = 'r'\nselect = 'system'\n{body}");
        for (text, needle) in [
            ("[match]\nfoo = 1".to_owned(), "unknown field"),
            (rule("pattern = '('\nreplace = 'X'"), "invalid regex"),
            (rule("pattern = 'a'"), "go together"),
            (rule(""), "needs"),
            (
                rule("pattern = 'a'\nreplace = 'X'\ntolerance = 1.0"),
                "cannot be combined",
            ),
            (rule("tolerance = -1.0"), ">= 0"),
            (rule("media = 'image/*'"), "go together"),
            (rule("match = 'any'"), "go together"),
            (rule("media = 'image/*'\nmatch = 'similar'"), "only value"),
            (rule("media = 'image'\nmatch = 'any'"), "not a media type"),
            (
                rule("media = 'image/*'\nmatch = 'any'\npattern = 'a'\nreplace = 'X'"),
                "never more than one",
            ),
            (rule("pattern = 'a'\nreplace = 'a b'"), "replace"),
            (
                rule("pattern = 'a'\nreplace = 'X'\nfoo = 1"),
                "unknown field",
            ),
            (
                "[[match.rules]]\nname = 'r'\nselect = 'users'\ntolerance = 1.0".to_owned(),
                "not a selector",
            ),
            (
                "[[match.rules]]\nname = 'uuid'\nselect = 'all'\ntolerance = 1.0".to_owned(),
                "built-in",
            ),
            (
                format!("{}\n{}", rule("tolerance = 1.0"), rule("tolerance = 1.0")),
                "already used",
            ),
            ("[match.builtins]\nnope = true".to_owned(), "no built-in"),
            (
                "[match.builtins]\ncrlf = { enabled = false }".to_owned(),
                "true or false",
            ),
            (
                "[match.builtins]\nuuid = { colour = 1 }".to_owned(),
                "unknown field",
            ),
            ("[match]\nunordered = ['tools']".to_owned(), "raw path"),
        ] {
            let err = format!("{:#}", Config::parse(&text, None).unwrap_err());
            assert!(err.contains(needle), "{text}: {err}");
        }
    }

    #[test]
    fn explicit_path_must_exist() {
        let dir = tempfile::tempdir().unwrap();
        assert!(Config::load(Some(&dir.path().join("missing.toml"))).is_err());
        let path = dir.path().join("r.toml");
        std::fs::write(&path, "[redact]\nbuiltins = false\n").unwrap();
        let c = Config::load(Some(&path)).unwrap();
        assert!(c.builtins.is_empty());
        assert_eq!(c.source.as_deref(), Some(path.as_path()));
    }
}
