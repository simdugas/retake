//! Replay matching interface (ADR 0007, 0008).
//!
//! This module defines the boundary the proxy talks to; the implementation is
//! [`content::ContentMatcher`].
//!
//! Replay builds one matcher per loaded take with a [`MatcherCtor`], calls
//! [`Matcher::find`] once per incoming request (serially: the proxy holds a mutex), and
//! calls [`Matcher::finish`] once after the wrapped command has exited.

pub mod content;
pub mod pipeline;
pub mod rules;
pub mod select;

use crate::exchange::{Request, Response};
use crate::take::{SESSION_TEST_ID, Take, TakeHeader};

/// Builds a matcher from a loaded take, opened as `Role`.
///
/// This is where load-time checks belong, e.g. ADR 0008 item 16 (a rule that makes two
/// different recordings indistinguishable is an error): return `Err` and replay exits
/// before running the command.
pub type MatcherCtor =
    std::sync::Arc<dyn Fn(Take, &Role) -> anyhow::Result<Box<dyn Matcher>> + Send + Sync>;

/// What a take is replayed as, known from where the run opened it, never from the take's
/// own header (ADR 0007 item 9, ADR 0008 item 8).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Role {
    /// `_main.take`, without a test-runner plugin.
    Main,
    /// `_session.take`.
    Session,
    /// The take of the test with this ID, as `test/begin` named it.
    Test(String),
}

impl Role {
    /// `_main.take` and `_session.take`: unused exchanges warn instead of failing (ADR
    /// 0007 item 9), and rules limited by `tests` do not apply (ADR 0008).
    pub fn is_shared(&self) -> bool {
        !matches!(self, Role::Test(_))
    }

    /// The test ID that selects rules limited by `tests` (ADR 0008 item 8).
    pub fn test_id(&self) -> Option<&str> {
        match self {
            Role::Test(id) => Some(id),
            Role::Main | Role::Session => None,
        }
    }

    /// Refuses a take whose header says it was recorded as a shared take when it is
    /// opened as a test's, or the other way round. A test take recorded for another test
    /// ID is accepted (an explicit take name can carry a take across a rename); it is
    /// matched as this role.
    pub fn check(&self, header: &TakeHeader) -> anyhow::Result<()> {
        let recorded = match header.test_id.as_deref() {
            None => "_main.take",
            Some(SESSION_TEST_ID) => "_session.take",
            Some(_) => "a test's take",
        };
        let fits = match self {
            Role::Main => header.test_id.is_none(),
            Role::Session => header.test_id.as_deref() == Some(SESSION_TEST_ID),
            Role::Test(_) => !header.is_shared(),
        };
        if fits {
            return Ok(());
        }
        let opened = match self {
            Role::Main => "_main.take".to_owned(),
            Role::Session => "_session.take".to_owned(),
            Role::Test(id) => format!("the take of test {id:?}"),
        };
        anyhow::bail!(
            "its header says it was recorded as {recorded}, but it is used as {opened}; \
             re-record it"
        )
    }
}

/// Chooses which recorded exchange answers a request.
pub trait Matcher: Send {
    /// Finds the response for `request`, consuming the chosen exchange.
    ///
    /// Must honour:
    /// - ADR 0007 item 4: method, path and query equal; canonical JSON bodies equal after
    ///   normalization (ADR 0008); matching headers agree (ADR 0007 items 13–16).
    /// - ADR 0007 items 5–6: any unused exchange is a candidate; among identical
    ///   candidates the earliest recorded is served first.
    /// - ADR 0007 item 7: never serve an exchange twice; report [`NoMatchKind::Exhausted`]
    ///   with how many were recorded.
    /// - ADR 0007 item 8: on no match, `message` carries a diff against the closest
    ///   unused candidate.
    /// - ADR 0007 item 10: the response is returned verbatim, provider IDs included.
    /// - ADR 0007 item 14: an `anthropic-version` difference is a warning in
    ///   [`Matched::warnings`], not a mismatch.
    ///
    /// `request.headers` is already filtered to the allow-list (ADR 0005 item 2), exactly
    /// as the recorded requests were.
    fn find(&mut self, request: &Request) -> Result<Matched, NoMatch>;

    /// Ends the replay.
    ///
    /// Must honour ADR 0007 item 9 (unused exchanges: failure for per-test takes, warning
    /// for `_main.take` / `_session.take`) and ADR 0008 item 17 (counts of exact and
    /// rule-dependent matches per rule).
    fn finish(&mut self) -> MatcherReport;
}

/// A successful match.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Matched {
    /// Status, allow-listed headers and body to serve.
    pub response: Response,
    /// Human-readable warnings printed to stderr, e.g. a stale `anthropic-version`.
    pub warnings: Vec<String>,
    /// Differences between the recorded and the sent request that normalization rules
    /// hid (ADR 0008 item 17), shown by `retake replay --verbose`. Empty for an exact
    /// match.
    pub hidden: Vec<String>,
}

/// Why no exchange answered a request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NoMatch {
    pub kind: NoMatchKind,
    /// Multi-line, human-readable explanation (the diff, ADR 0007 item 8). Printed to
    /// stderr as-is and returned to the client in the error body.
    pub message: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NoMatchKind {
    /// No recorded exchange matches (ADR 0007 item 8). Served as error type
    /// `retake_no_match`.
    Unmatched,
    /// Matching exchanges exist but all were used (ADR 0007 item 7). Served as error
    /// type `retake_exhausted`.
    Exhausted,
}

/// End-of-replay report.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MatcherReport {
    /// Lines added to the run summary on stderr.
    pub lines: Vec<String>,
    /// Whether the run must fail (e.g. unused exchanges in a per-test take). A run that
    /// fails here exits 1 when the wrapped command itself succeeded.
    pub failed: bool,
    /// How the take's requests were matched (ADR 0008 item 17).
    pub stats: MatchStats,
    /// Why the take is stale (ADR 0007 item 14, ADR 0010 item 4), e.g. `anthropic-version:
    /// recorded 2023-06-01, sent 2026-10-21`. The caller reports it with the take's path
    /// ([`crate::staleness::StaleTake::warning`]); `--fail-on-stale` makes it fail the run.
    pub stale: Vec<String>,
}

/// Exact and rule-dependent matches (ADR 0008 items 17–18).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MatchStats {
    /// Requests equal to their recording without any rule.
    pub exact: usize,
    /// Requests that matched only because of normalization rules.
    pub with_rules: usize,
    /// Per rule, the matches that needed it. Rules that never made a difference are
    /// absent (item 18).
    pub by_rule: std::collections::BTreeMap<String, usize>,
}

impl MatchStats {
    pub fn add(&mut self, other: &MatchStats) {
        self.exact += other.exact;
        self.with_rules += other.with_rules;
        for (rule, n) in &other.by_rule {
            *self.by_rule.entry(rule.clone()).or_default() += n;
        }
    }

    /// `matches: 4 exact, 2 with rules (iso-timestamp 2, uuid 1)`, or `None` when
    /// nothing matched.
    pub fn summary(&self) -> Option<String> {
        if self.exact + self.with_rules == 0 {
            return None;
        }
        let mut line = format!(
            "matches: {} exact, {} with rules",
            self.exact, self.with_rules
        );
        if !self.by_rule.is_empty() {
            let rules: Vec<String> = self
                .by_rule
                .iter()
                .map(|(rule, n)| format!("{rule} {n}"))
                .collect();
            line.push_str(&format!(" ({})", rules.join(", ")));
        }
        Some(line)
    }
}
