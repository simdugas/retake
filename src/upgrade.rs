//! `retake upgrade` (ADR 0011 item 3): rewrites takes in the previous format to the
//! current one, changing their bytes but not their meaning.
//!
//! Format 1 is the only format so far, so every take Retake reads is already current and
//! nothing is rewritten. When format 2 arrives, [`rewrite`] converts a format-1 take
//! (written to a temporary file, then renamed over the original), and
//! [`crate::take::format::PREVIOUS`] becomes `Some(1)`.

use crate::leftovers::{files_ending, linked_dirs, links, links_ending};
use crate::take::files::TakesDir;
use crate::take::format::{self, Readable};
use anyhow::Context;
use serde_json::Value;
use std::io::{BufRead, BufReader};
use std::path::Path;

/// What `retake upgrade` did.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Outcome {
    /// Summary lines, without the `retake: ` prefix.
    pub lines: Vec<String>,
    /// A take could not be read or rewritten.
    pub failed: bool,
}

/// Upgrades every take under `dir` (`*.take`; `.partial` files are left alone).
pub fn run(dir: &Path) -> anyhow::Result<Outcome> {
    anyhow::ensure!(
        dir.is_dir(),
        "{} is not a directory (pass --takes-dir)",
        crate::escape::path(dir)
    );
    let listing = || format!("cannot list {}", crate::escape::path(dir));
    let mut takes = files_ending(dir, ".take").with_context(listing)?;
    takes.extend(links_ending(&links(dir).with_context(listing)?, ".take"));
    takes.sort();
    let linked = linked_dirs(dir).with_context(listing)?;
    // ADR 0003 item 10: reported, never followed.
    let mut out = Outcome {
        lines: linked.iter().map(ToString::to_string).collect(),
        failed: !linked.is_empty(),
    };
    let files = TakesDir::new(dir);
    let (mut current, mut upgraded) = (0, 0);
    for take in &takes {
        let name = crate::escape::path(take);
        match header_format(&files, take).and_then(|(f, by)| format::readable(f, by.as_deref())) {
            Ok(Readable::Current) => current += 1,
            Ok(Readable::Previous(from)) => match rewrite(take, from) {
                Ok(()) => {
                    upgraded += 1;
                    out.lines.push(format!(
                        "upgraded {name} from format {from} to format {}",
                        format::CURRENT
                    ));
                }
                Err(e) => {
                    out.failed = true;
                    out.lines.push(crate::escape::line(&format!(
                        "cannot upgrade {name}: {e:#}"
                    )));
                }
            },
            Err(e) => {
                out.failed = true;
                out.lines
                    .push(crate::escape::line(&format!("{name}: {e:#}")));
            }
        }
    }
    let total = takes.len();
    out.lines.push(if upgraded == 0 && current == total {
        format!(
            "{total} take(s) in {} are already in the current format {}; nothing to upgrade",
            crate::escape::path(dir),
            format::CURRENT
        )
    } else {
        format!(
            "{upgraded} take(s) upgraded, {current} already in format {}, {} not upgraded",
            format::CURRENT,
            total - upgraded - current
        )
    });
    Ok(out)
}

fn header_format(files: &TakesDir, path: &Path) -> anyhow::Result<(u32, Option<String>)> {
    let file = files.open(path)?;
    let mut first = String::new();
    BufReader::new(file).read_line(&mut first)?;
    let header: Value = serde_json::from_str(first.trim()).context("line 1 is not JSON")?;
    anyhow::ensure!(
        header.get("type").and_then(Value::as_str) == Some("header"),
        "line 1 is not a header record"
    );
    let found = header
        .get("format")
        .and_then(Value::as_u64)
        .context("the header has no format")?;
    let by = header
        .get("retake_version")
        .and_then(Value::as_str)
        .map(str::to_owned);
    Ok((u32::try_from(found).unwrap_or(u32::MAX), by))
}

fn rewrite(path: &Path, from: u32) -> anyhow::Result<()> {
    anyhow::bail!(
        "no conversion from format {from} to format {} exists ({})",
        format::CURRENT,
        crate::escape::path(path)
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn current_takes_are_left_alone_and_newer_ones_reported() {
        let dir = tempfile::tempdir().unwrap();
        let take = dir.path().join("a/x.take");
        std::fs::create_dir_all(take.parent().unwrap()).unwrap();
        let text = "{\"type\":\"header\",\"format\":1,\"test_id\":\"_main\",\
                    \"recorded_at\":\"2026-12-01T00:00:00.000Z\"}\n{\"type\":\"footer\",\"run_exit\":0}\n";
        std::fs::write(&take, text).unwrap();
        let out = run(dir.path()).unwrap();
        assert!(!out.failed);
        assert_eq!(out.lines.len(), 1);
        assert!(
            out.lines[0].contains("1 take(s) in") && out.lines[0].contains("nothing to upgrade"),
            "{:?}",
            out.lines
        );
        assert_eq!(std::fs::read_to_string(&take).unwrap(), text, "unchanged");

        std::fs::write(
            dir.path().join("new.take"),
            "{\"type\":\"header\",\"format\":4}\n",
        )
        .unwrap();
        let out = run(dir.path()).unwrap();
        assert!(out.failed);
        assert!(
            out.lines[0].contains("recorded with format 4"),
            "{:?}",
            out.lines
        );
        assert!(out.lines[1].contains("1 not upgraded"), "{:?}", out.lines);
    }
}
