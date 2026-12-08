//! When a take is stale (ADR 0010 items 4–5).
//!
//! A take is stale when the API version header a client sends on replay differs from the
//! recorded one (ADR 0007 item 14, found by the matcher during replay), or when an older
//! Retake recorded it: an older minor version before 1.0, an older major version from
//! 1.0 on. Patch releases and age never make a take stale. Staleness is a warning;
//! `--fail-on-stale` makes `retake replay` and `retake check` fail on it.

use crate::take::format::RETAKE_VERSION;
use std::path::PathBuf;

/// Why a take recorded by `recorded` is stale for this Retake, or `None`. An unknown or
/// unparsable version is never stale.
pub fn by_version(recorded: Option<&str>) -> Option<String> {
    by_version_against(recorded?, RETAKE_VERSION)
}

/// [`by_version`] against an explicit `current` version.
pub fn by_version_against(recorded: &str, current: &str) -> Option<String> {
    let (r, c) = (release(recorded)?, release(current)?);
    let older = if c.0 == 0 && r.0 == 0 {
        r.1 < c.1
    } else {
        r.0 < c.0
    };
    older.then(|| {
        format!(
            "recorded by Retake {}; this is Retake {current}",
            crate::escape::line(recorded)
        )
    })
}

fn release(version: &str) -> Option<(u64, u64)> {
    let core = version.split(['-', '+']).next()?;
    let mut parts = core.split('.');
    let major = parts.next()?.parse().ok()?;
    let minor = parts.next()?.parse().ok()?;
    parts.next()?.parse::<u64>().ok()?;
    parts.next().is_none().then_some((major, minor))
}

/// A stale take, and why it is stale.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StaleTake {
    pub path: PathBuf,
    pub reason: String,
}

impl StaleTake {
    /// The warning line, without the `retake: ` prefix, escaped (ADR 0015 item 7).
    pub fn warning(&self) -> String {
        format!(
            "warning: {} is stale ({}); re-record it",
            crate::escape::line(&self.path.display().to_string()),
            crate::escape::line(&self.reason)
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn older_minor_before_one_and_older_major_after() {
        let stale = |r, c| by_version_against(r, c).is_some();
        assert!(stale("0.3.9", "0.4.0"));
        assert!(!stale("0.4.0", "0.4.7"), "patches never");
        assert!(!stale("0.4.7", "0.4.0"));
        assert!(!stale("0.5.0", "0.4.0"), "newer is not stale");
        assert!(stale("0.9.0", "1.0.0"));
        assert!(!stale("1.2.0", "1.9.0"), "minors from 1.0 on");
        assert!(stale("1.9.0", "2.0.0"));
        assert!(stale("0.3.0-rc.1", "0.4.0"));
        assert!(!stale("nonsense", "0.4.0"));
        assert!(!stale("0.3", "0.4.0"));
        assert_eq!(
            by_version_against("0.3.1", "0.4.0").unwrap(),
            "recorded by Retake 0.3.1; this is Retake 0.4.0"
        );
    }

    #[test]
    fn reasons_and_warnings_escape_the_take() {
        let reason = by_version_against("0.0.0+\u{1b}]0;X\u{7}\n  forged", "0.4.0").unwrap();
        assert_eq!(
            reason,
            "recorded by Retake 0.0.0+\\x1b]0;X\\x07\\x0a  forged; this is Retake 0.4.0"
        );
        let take = StaleTake {
            path: PathBuf::from("t\u{1b}[2J.take"),
            reason: "anthropic-version \u{202e}x".into(),
        };
        assert_eq!(
            take.warning(),
            "warning: t\\x1b[2J.take is stale (anthropic-version \\u{202e}x); re-record it"
        );
    }

    #[test]
    fn unknown_versions_are_never_stale() {
        assert_eq!(by_version(None), None);
        assert_eq!(by_version(Some(RETAKE_VERSION)), None);
    }
}
