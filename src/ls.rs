//! `retake ls` (ADR 0010 item 7): every take with its test ID, age, the Retake version
//! that recorded it, the models in its exchanges, its outcome or exit code, and why it
//! is stale, if it is.
//!
//! Models are read from the exchanges (ADR 0010 item 3): the requested `model` of every
//! request body and the serving `model` of every response body, or of a stream's
//! `message_start` event.
//!
//! A take that cannot be read is listed with the reason; `retake ls` then exits 1.

use crate::exchange::ResponseBody;
use crate::leftovers::{self, files_ending, links_ending};
use crate::take::files::TakesDir;
use crate::take::jsonl;
use crate::take::{RunExit, Take};
use serde::Serialize;
use serde_json::Value;
use std::collections::BTreeSet;
use std::path::Path;
use std::time::SystemTime;

/// `retake ls --json` output (`schema/ls-v1.schema.json`).
#[derive(Debug, Clone, Serialize)]
pub struct Listing {
    /// The `--json` output version (ADR 0011 item 8).
    pub version: u32,
    pub takes_dir: String,
    pub takes: Vec<Entry>,
}

/// One take.
#[derive(Debug, Clone, Default, Serialize)]
pub struct Entry {
    /// Under the takes directory, with `/` separators.
    pub path: String,
    /// `None` when the take cannot be read.
    pub test_id: Option<String>,
    pub recorded_at: Option<String>,
    /// Seconds since `recorded_at` (0 when it is in the future).
    pub age_seconds: Option<u64>,
    /// `None` when unknown (recorded before the field existed) or unreadable.
    pub retake_version: Option<String>,
    pub models: Vec<String>,
    /// Per-test takes: `passed` or `failed`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub outcome: Option<&'static str>,
    /// Shared takes: the wrapped command's exit code; `null` when the run never finished.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub run_exit: Option<Option<i32>>,
    /// Whether the take has a footer.
    pub complete: bool,
    /// Why the take is stale by Retake version (ADR 0010 item 4).
    pub stale: Option<String>,
    /// Why the take could not be read; the other fields are then empty.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// `path` with `/` separators.
pub fn display(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}

/// Lists every take under `dir`, sorted by path, aged against `now`.
pub fn list(dir: &Path, now: SystemTime) -> anyhow::Result<Listing> {
    let files = TakesDir::new(dir);
    let takes = paths(dir)?
        .iter()
        .map(|path| {
            let rel = path.strip_prefix(dir).unwrap_or(path);
            let loaded = files
                .read(path)
                .map_err(anyhow::Error::from)
                .and_then(|b| jsonl::parse_bytes(&b, None));
            match loaded {
                Ok(take) => entry(display(rel), &take, now),
                Err(e) => Entry {
                    path: display(rel),
                    error: Some(format!("{e:#}")),
                    ..Entry::default()
                },
            }
        })
        .collect();
    Ok(Listing {
        version: 1,
        takes_dir: display(dir),
        takes,
    })
}

/// Every take under `dir`, sorted: `*.take` and `*.take.zst`, without `_resource.take`.
/// Symbolic links are included: reading one fails (ADR 0003 item 10).
pub fn paths(dir: &Path) -> anyhow::Result<Vec<std::path::PathBuf>> {
    anyhow::ensure!(
        dir.is_dir(),
        "{} is not a directory (pass --takes-dir)",
        crate::escape::path(dir)
    );
    let listed = |found: std::io::Result<Vec<std::path::PathBuf>>| {
        found.map_err(|e| anyhow::anyhow!("cannot list {}: {e}", crate::escape::path(dir)))
    };
    let links = listed(leftovers::links(dir))?;
    let mut paths = Vec::new();
    for suffix in [".take", ".take.zst"] {
        paths.extend(listed(files_ending(dir, suffix))?);
        paths.extend(links_ending(&links, suffix));
    }
    paths.retain(|p| {
        p.file_name()
            .is_none_or(|n| n != crate::resource::RESOURCE_TAKE)
    });
    paths.sort();
    Ok(paths)
}

/// What `retake ls` lists about the readable take `take`, shown as `path`.
pub fn entry(path: String, take: &Take, now: SystemTime) -> Entry {
    let header = &take.header;
    let footer = take.footer.as_ref();
    Entry {
        path,
        test_id: Some(
            header
                .test_id
                .clone()
                .unwrap_or_else(|| jsonl::MAIN_TEST_ID.to_owned()),
        ),
        recorded_at: jsonl::format_time(header.recorded_at).ok(),
        age_seconds: Some(
            now.duration_since(header.recorded_at)
                .map_or(0, |d| d.as_secs()),
        ),
        retake_version: header.retake_version.clone(),
        models: models(take),
        outcome: footer.and_then(|f| f.outcome).map(|o| o.as_str()),
        run_exit: footer.and_then(|f| f.run_exit).map(|r| match r {
            RunExit::Code(c) => Some(c),
            RunExit::Unfinished => None,
        }),
        complete: footer.is_some(),
        stale: crate::staleness::by_version(header.retake_version.as_deref()),
        error: None,
    }
}

fn models(take: &Take) -> Vec<String> {
    let mut found = BTreeSet::new();
    let mut add = |v: Option<&Value>| {
        if let Some(m) = v.and_then(Value::as_str) {
            found.insert(m.to_owned());
        }
    };
    for exchange in &take.exchanges {
        let request = serde_json::from_slice::<Value>(&exchange.request.body).ok();
        add(request.as_ref().and_then(|b| b.get("model")));
        match &exchange.response.body {
            ResponseBody::Full(bytes) => {
                let body = serde_json::from_slice::<Value>(bytes).ok();
                add(body.as_ref().and_then(|b| b.get("model")));
            }
            ResponseBody::Stream(stream) => {
                for event in &stream.events {
                    let data = event
                        .data
                        .as_deref()
                        .and_then(|d| serde_json::from_str::<Value>(d).ok());
                    add(data.as_ref().and_then(|d| d.pointer("/message/model")));
                }
            }
            ResponseBody::Withheld(_) => {}
        }
    }
    found.into_iter().collect()
}

/// `3s`, `5m`, `2h`, `4d`.
pub fn age(seconds: u64) -> String {
    match seconds {
        s if s < 60 => format!("{s}s"),
        s if s < 3600 => format!("{}m", s / 60),
        s if s < 86_400 => format!("{}h", s / 3600),
        s => format!("{}d", s / 86_400),
    }
}

/// How the recording ended, for the text output.
pub fn result(e: &Entry) -> String {
    if let Some(error) = &e.error {
        return format!("unreadable: {error}");
    }
    if !e.complete {
        return "incomplete".to_owned();
    }
    match (e.outcome, e.run_exit) {
        (Some(outcome), _) => outcome.to_owned(),
        (None, Some(Some(code))) => format!("exit {code}"),
        (None, Some(None)) => "run unfinished".to_owned(),
        (None, None) => "-".to_owned(),
    }
}

fn is_shared(test_id: &str) -> bool {
    test_id == jsonl::MAIN_TEST_ID || test_id == crate::take::SESSION_TEST_ID
}

/// The text output: a table, one take per row. Shared takes (`_main`, `_session`) show
/// their path instead of their test ID. Cells come from takes, so their control
/// characters are escaped (ADR 0015 item 7).
pub fn render(listing: &Listing) -> String {
    if listing.takes.is_empty() {
        return format!("no takes in {}\n", crate::escape::line(&listing.takes_dir));
    }
    let mut rows = vec![[
        "TEST".to_owned(),
        "AGE".to_owned(),
        "RETAKE".to_owned(),
        "MODELS".to_owned(),
        "RESULT".to_owned(),
        "STALE".to_owned(),
    ]];
    for e in &listing.takes {
        let dash = || "-".to_owned();
        rows.push(
            [
                match e.test_id.as_deref() {
                    Some(id) if !is_shared(id) => id.to_owned(),
                    _ => e.path.clone(),
                },
                e.age_seconds.map_or_else(dash, age),
                e.retake_version
                    .clone()
                    .unwrap_or_else(|| "unknown".to_owned()),
                if e.models.is_empty() {
                    dash()
                } else {
                    e.models.join(",")
                },
                result(e),
                e.stale.clone().unwrap_or_else(dash),
            ]
            .map(|cell| crate::escape::line(&cell)),
        );
    }
    let mut widths = [0; 6];
    for row in &rows {
        for (w, cell) in widths.iter_mut().zip(row) {
            *w = (*w).max(cell.chars().count());
        }
    }
    let mut out = String::new();
    for row in &rows {
        let mut line = String::new();
        for (i, cell) in row.iter().enumerate() {
            if i + 1 == row.len() {
                line.push_str(cell);
            } else {
                line.push_str(&format!("{cell:<w$}  ", w = widths[i]));
            }
        }
        out.push_str(line.trim_end());
        out.push('\n');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ages_are_short() {
        assert_eq!(age(0), "0s");
        assert_eq!(age(59), "59s");
        assert_eq!(age(60), "1m");
        assert_eq!(age(7200), "2h");
        assert_eq!(age(86_400 * 3 + 5), "3d");
    }
}
