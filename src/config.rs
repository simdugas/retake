//! `retake.toml`: project configuration.
//!
//! Found in the current directory, or given with `--config` / `RETAKE_CONFIG`. This
//! version defines what redaction needs (ADR 0005); every section is a table of its own,
//! so later sections (ADR 0008's `[match]` normalization rules) are added beside them
//! without changing these. Unknown keys are an error.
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
//! ```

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
    /// Reserved for ADR 0008's normalization rules; refused until they exist.
    #[serde(default, rename = "match")]
    match_rules: Option<toml::Table>,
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
        Config::from_file(file, source)
    }

    fn from_file(file: FileConfig, source: Option<PathBuf>) -> anyhow::Result<Config> {
        anyhow::ensure!(
            file.match_rules.is_none(),
            "[match]: normalization rules (ADR 0008) are not supported by this version of \
             Retake yet"
        );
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
            ("[[match.rules]]\nname = 'x'", "not supported"),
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
