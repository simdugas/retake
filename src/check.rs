//! `retake check` (ADR 0010 item 6): a static, offline check of committed takes.
//!
//! For every take under the takes directory it checks, without running tests or calling
//! any API, that:
//! - every line parses and matches the JSON Schema of the take's format (ADR 0012 item 1),
//!   and the format is one this Retake reads (ADR 0011);
//! - the rules across lines hold (`schema/README.md`, ADR 0012 item 5: header first,
//!   footer last, a response after its request, `dropped` naming existing exchanges)
//!   and the take has a footer (ADR 0001 item 4);
//! - every blob it refers to exists in the `_blobs/` of its takes directory and matches
//!   its hash (ADR 0009 item 5, see [`check_blobs`]);
//! - the guard passes with the current `retake.toml` (ADR 0008 item 16);
//! - the redaction scan with the current patterns finds no secret (ADR 0005).
//!
//! It also reports, as warnings: stray `.partial` files and temporary copies of them, takes recorded from failing or
//! unfinished runs, streams that never ended, streams holding a transient or account
//! `error` event and non-streamed error responses whose body's error type makes them
//! transient or account where their status alone did not (ADR 0003 item 4), and takes
//! stale by Retake version (ADR 0010 item 4). Errors make it exit 1; warnings do not, unless `--fail-on-stale` applies to
//! a stale take.

use crate::errors::ErrorClass;
use crate::exchange::ResponseBody;
use crate::leftovers::{PARTIAL_SUFFIX, files_ending};
use crate::matcher::content::ContentMatcher;
use crate::redact::policy::Policy;
use crate::take::blobs::BlobDir;
use crate::take::format::{self, Readable};
use crate::take::jsonl;
use crate::take::{Take, TestOutcome};
use serde::Serialize;
use serde_json::Value;
use std::collections::BTreeSet;
use std::path::Path;
use std::sync::Arc;

/// Schema violations reported per take before the rest are counted.
const MAX_SCHEMA_FINDINGS: usize = 20;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Severity {
    Error,
    Warning,
}

/// One problem found.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Finding {
    /// The take or `.partial`, as found under the takes directory.
    pub path: String,
    /// 1-based line, for problems with one line.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub line: Option<usize>,
    pub severity: Severity,
    /// What was checked: `unreadable`, `json`, `format`, `schema`, `structure`,
    /// `incomplete`, `blob`, `guard`, `secret`, `run`, `failed_test`,
    /// `unfinished_stream`, `stale`, `partial`.
    pub kind: &'static str,
    pub message: String,
}

/// What `retake check` found, also its `--json` output (`schema/check-v1.schema.json`).
#[derive(Debug, Clone, Serialize)]
pub struct Report {
    /// The `--json` output version (ADR 0011 item 8).
    pub version: u32,
    pub takes_dir: String,
    /// Takes checked (`*.take`, `*.take.zst`), not counting `_resource.take`, which is
    /// checked too.
    pub takes: usize,
    /// Leftover `.partial` files found.
    pub partials: usize,
    pub errors: usize,
    pub warnings: usize,
    /// Takes stale by Retake version.
    pub stale: usize,
    /// Whether `--fail-on-stale` was in force.
    pub fail_on_stale: bool,
    /// Whether the check passed (exit code 0).
    pub ok: bool,
    pub findings: Vec<Finding>,
}

impl Report {
    /// The exit code: 1 on errors, or on stale takes with `--fail-on-stale`.
    pub fn exit_code(&self) -> i32 {
        i32::from(!self.ok)
    }
}

fn display(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}

/// Checks every take under `dir` with `policy`'s redaction patterns and matching rules.
/// Fails only when `dir` cannot be listed.
pub fn run(dir: &Path, policy: &Arc<Policy>, fail_on_stale: bool) -> anyhow::Result<Report> {
    anyhow::ensure!(
        dir.is_dir(),
        "{} is not a directory (pass --takes-dir)",
        dir.display()
    );
    let list = |suffix| {
        files_ending(dir, suffix).map_err(|e| anyhow::anyhow!("cannot list {}: {e}", dir.display()))
    };
    let mut takes = list(".take")?;
    takes.extend(list(".take.zst")?);
    takes.sort();
    let partials = list(PARTIAL_SUFFIX)?;
    let copies = crate::leftovers::partial_copies(dir)
        .map_err(|e| anyhow::anyhow!("cannot list {}: {e}", dir.display()))?;

    let mut findings = Vec::new();
    for take in &takes {
        check_take(take, policy, &BlobDir::within(dir, take), &mut findings);
    }
    for partial in &partials {
        // Decision D4: a refused recording says so in its header.
        let message = match crate::take::jsonl::refused(partial) {
            Ok(Some(why)) => format!(
                "leftover .partial file of a refused recording ({why}), kept for debugging; \
                 it is never finalized; `retake clean` removes it"
            ),
            _ => "leftover .partial file (a crash, an unfinished end-of-run finalization, \
                  or a recording an older Retake refused); `retake clean` removes it"
                .to_owned(),
        };
        findings.push(Finding {
            path: display(partial),
            line: None,
            severity: Severity::Warning,
            kind: "partial",
            message,
        });
    }
    for copy in &copies {
        findings.push(Finding {
            path: display(copy),
            line: None,
            severity: Severity::Warning,
            kind: "partial",
            message: "leftover temporary copy of a .partial file, from a run that stopped \
                      while rewriting it; not scanned for secrets and not covered by \
                      `.gitignore`; `retake clean` removes it"
                .to_owned(),
        });
    }
    let count = |s| findings.iter().filter(|f| f.severity == s).count();
    let (errors, warnings) = (count(Severity::Error), count(Severity::Warning));
    let stale = findings.iter().filter(|f| f.kind == "stale").count();
    Ok(Report {
        version: 1,
        takes_dir: display(dir),
        // `_resource.take` (the reap worklist) is validated like a take but, as in
        // `retake ls`, not counted as one.
        takes: takes.iter().filter(|t| !is_resource_take(t)).count(),
        partials: partials.len(),
        errors,
        warnings,
        stale,
        fail_on_stale,
        ok: errors == 0 && !(fail_on_stale && stale > 0),
        findings,
    })
}

fn is_resource_take(path: &Path) -> bool {
    path.file_name()
        .is_some_and(|n| n == crate::resource::RESOURCE_TAKE)
}

/// Collects the findings for one take.
fn check_take(path: &Path, policy: &Arc<Policy>, blobs: &BlobDir, findings: &mut Vec<Finding>) {
    let mut add = |line, severity, kind, message: String| {
        findings.push(Finding {
            path: display(path),
            line,
            severity,
            kind,
            message,
        })
    };
    let bytes = match std::fs::read(path) {
        Ok(b) => b,
        Err(e) => return add(None, Severity::Error, "unreadable", e.to_string()),
    };
    if jsonl::is_compressed(&bytes) {
        let msg = "compressed takes (ADR 0001 item 6) are not supported yet".to_owned();
        return add(None, Severity::Error, "unreadable", msg);
    }

    // ADR 0005: the current patterns, over the raw bytes, whatever else is wrong.
    match crate::redact::scan::scan(&policy.patterns, bytes.as_slice()) {
        Ok(found) => {
            for secret in found {
                // `line 3: anthropic-api-key`
                let (line, name) = match secret.split_once(": ") {
                    Some((at, name)) => match at.strip_prefix("line ").map(str::parse) {
                        Some(Ok(n)) => (Some(n), name.to_owned()),
                        _ => (None, secret.clone()),
                    },
                    None => (None, secret.clone()),
                };
                let msg = format!(
                    "the current redaction patterns match ({name}); remove the secret and \
                     re-record the take"
                );
                add(line, Severity::Error, "secret", msg);
            }
        }
        Err(e) => add(
            None,
            Severity::Error,
            "secret",
            format!("cannot scan: {e:#}"),
        ),
    }

    if !lines_ok(&bytes, &mut add) {
        return;
    }
    let order = exchange_references(&bytes);
    if !order.is_empty() {
        for (line, message) in order {
            add(Some(line), Severity::Error, "structure", message);
        }
        return;
    }
    // Blobs are checked below, each reported on its own.
    let take = match jsonl::parse_bytes(&bytes, None) {
        Ok(t) => t,
        Err(e) => return add(None, Severity::Error, "structure", format!("{e:#}")),
    };
    // ADR 0002 item 8: the reap worklist holds a header and `resource` records only,
    // and has no footer, since it is appended to across runs.
    if is_resource_take(path) {
        if !take.exchanges.is_empty() || take.footer.is_some() || take.dropped_exchanges > 0 {
            let msg = "holds records other than resource records".to_owned();
            add(None, Severity::Error, "structure", msg);
        }
        return;
    }
    let Some(footer) = &take.footer else {
        let msg = "no footer record; re-record it or repair the file".to_owned();
        return add(None, Severity::Error, "incomplete", msg);
    };
    let warn = Severity::Warning;
    if let Some(w) = footer.run_warning(Path::new("it")) {
        add(None, warn, "run", w.replacen("it was ", "", 1));
    }
    if footer.outcome == Some(TestOutcome::Failed) {
        let msg = "recorded from a failed test (kept with --keep-failed); replay refuses it \
                   unless --allow-failed is given";
        add(None, warn, "failed_test", msg.to_owned());
    }
    if take.unfinished_streams > 0 {
        let msg = format!(
            "{} streamed exchange(s) never finished; they are not replayed",
            take.unfinished_streams
        );
        add(None, warn, "unfinished_stream", msg);
    }
    // ADR 0003 item 4 (decision IE5): recorded before in-band errors were classified.
    for (line, exchange, kind, class) in error_events(&bytes) {
        let article = if kind.starts_with(['a', 'e', 'i', 'o', 'u']) {
            "an"
        } else {
            "a"
        };
        let msg = format!(
            "exchange {exchange} has {article} {kind} event in its stream, {class}; recording \
             now refuses it or drops it when retried; re-record the take, or keep such errors \
             with expect_errors or --allow-errors"
        );
        add(Some(line), warn, "error_event", msg);
    }
    // ADR 0003 item 4: recorded before non-streamed error bodies were classified.
    for (line, exchange, status, kind, class, by_status) in error_bodies(&bytes) {
        let msg = format!(
            "exchange {exchange} has a {status} response with error type {kind}, {} (by its \
             status alone, {}); recording now refuses it or drops it when retried; re-record \
             the take, or keep such errors with expect_errors or --allow-errors",
            class.described(),
            by_status.described(),
        );
        add(Some(line), warn, "error_body", msg);
    }
    if let Some(reason) = crate::staleness::by_version(take.header.retake_version.as_deref()) {
        add(None, warn, "stale", reason);
    }
    if let Ok(Readable::Previous(f)) = format::readable(take.format, None) {
        let msg = format!("in the previous format {f}; `retake upgrade` rewrites it");
        add(None, warn, "format", msg);
    }
    for problem in check_blobs(blobs, &take) {
        add(None, Severity::Error, "blob", problem);
    }
    // ADR 0008 item 16: the rules of the current retake.toml must not make two different
    // recordings indistinguishable.
    if let Err(e) = ContentMatcher::with_policy(take, Arc::clone(policy)) {
        add(None, Severity::Error, "guard", format!("{e:#}"));
    }
}

/// Checks every line on its own: JSON, the format, the schema. Returns whether the take
/// can be read as a whole.
fn lines_ok(
    bytes: &[u8],
    add: &mut impl FnMut(Option<usize>, Severity, &'static str, String),
) -> bool {
    let mut ok = true;
    let mut validator = None;
    let mut schema_findings = 0;
    for (n, line) in bytes.split(|b| *b == b'\n').enumerate() {
        let number = n + 1;
        let line = line.trim_ascii();
        if line.is_empty() {
            continue;
        }
        let value: Value = match serde_json::from_slice(line) {
            Ok(v) => v,
            Err(e) => {
                add(Some(number), Severity::Error, "json", e.to_string());
                ok = false;
                continue;
            }
        };
        if validator.is_none() {
            // The first record decides the format, and with it the schema (ADR 0012).
            let found = value.get("format").and_then(Value::as_u64);
            let by = value.get("retake_version").and_then(Value::as_str);
            let format = found.map_or(format::CURRENT, |f| u32::try_from(f).unwrap_or(u32::MAX));
            if let Err(e) = format::readable(format, by) {
                add(Some(number), Severity::Error, "format", e.to_string());
                return false;
            }
            validator = crate::schema::take_record(format);
        }
        if let Some(refusal) = format::unknown_record_type(line) {
            add(Some(number), Severity::Error, "format", refusal);
            ok = false;
            continue;
        }
        let Some(v) = validator else { continue };
        for violation in crate::schema::violations(v, &value) {
            ok = false;
            schema_findings += 1;
            if schema_findings <= MAX_SCHEMA_FINDINGS {
                add(Some(number), Severity::Error, "schema", violation);
            }
        }
    }
    if schema_findings > MAX_SCHEMA_FINDINGS {
        let more = schema_findings - MAX_SCHEMA_FINDINGS;
        add(
            None,
            Severity::Error,
            "schema",
            format!("{more} more schema violation(s)"),
        );
    }
    ok
}

/// The records of a take that `exchange` names and that are not dropped, as (line,
/// exchange, record). Lines are already known to be valid records.
fn kept_records(bytes: &[u8]) -> Vec<(usize, u64, Value)> {
    let records: Vec<(usize, Value)> = bytes
        .split(|b| *b == b'\n')
        .enumerate()
        .filter_map(|(n, l)| Some((n + 1, serde_json::from_slice(l.trim_ascii()).ok()?)))
        .collect();
    let field = |v: &Value, k: &str| v.get(k).and_then(Value::as_u64);
    let dropped: BTreeSet<u64> = records
        .iter()
        .filter(|(_, v)| v["type"] == "dropped")
        .filter_map(|(_, v)| field(v, "exchange"))
        .collect();
    records
        .into_iter()
        .filter(|(_, v)| v["type"] != "dropped")
        .filter_map(|(line, v)| {
            let exchange = field(&v, "exchange").filter(|e| !dropped.contains(e))?;
            Some((line, exchange, v))
        })
        .collect()
}

/// The non-streamed error responses of exchanges not dropped whose body's error type
/// makes recording refuse or drop them (account and transient errors) where their status
/// alone did not, as (line, exchange, status, error type, class, class by status).
fn error_bodies(bytes: &[u8]) -> Vec<(usize, u64, u16, String, ErrorClass, ErrorClass)> {
    use crate::errors::{body_error, classify};
    let mut found = Vec::new();
    for (line, exchange, v) in kept_records(bytes) {
        if v["type"] != "response" {
            continue;
        }
        let Some(status) = v.get("status").and_then(Value::as_u64) else {
            continue;
        };
        let Ok(status) = u16::try_from(status) else {
            continue;
        };
        let Some(body) = v.get("body") else {
            continue;
        };
        let Some(kind) = body_error(status, body.to_string().as_bytes()) else {
            continue;
        };
        let class = classify(status, None, Some(&kind));
        let by_status = classify(status, None, None);
        if matches!(class, ErrorClass::Account | ErrorClass::Transient) && class != by_status {
            found.push((line, exchange, status, kind, class, by_status));
        }
    }
    found
}

/// The `error` events of exchanges not dropped whose type recording refuses or drops
/// (account and transient errors), as (line, exchange, error type, class).
fn error_events(bytes: &[u8]) -> Vec<(usize, u64, String, &'static str)> {
    use crate::errors::{error_type_class, stream_error};
    let mut found = Vec::new();
    for (line, exchange, v) in kept_records(bytes) {
        if v["type"] != "event" {
            continue;
        }
        let data = match (v.get("data"), v.get("data_text").and_then(Value::as_str)) {
            (Some(d), _) => Some(d.to_string()),
            (None, Some(t)) => Some(t.to_owned()),
            (None, None) => None,
        };
        let Some(kind) = stream_error(v["event"].as_str(), data.as_deref()) else {
            continue;
        };
        let class = match error_type_class(&kind) {
            ErrorClass::Account => "an account error",
            ErrorClass::Transient => "a transient error",
            _ => continue,
        };
        found.push((line, exchange, kind, class));
    }
    found
}

/// ADR 0012 item 5: a `response` follows its exchange's `request`, and a `dropped`
/// record's `exchange` and `retried_by` name exchanges that exist (have a request
/// somewhere in the take). The reader tolerates other orders; `retake check` does not.
/// Returns (line, problem) pairs. Lines are already known to be valid records.
fn exchange_references(bytes: &[u8]) -> Vec<(usize, String)> {
    let records: Vec<(usize, Value)> = bytes
        .split(|b| *b == b'\n')
        .enumerate()
        .filter_map(|(n, line)| Some((n + 1, serde_json::from_slice(line.trim_ascii()).ok()?)))
        .collect();
    let kind = |v: &Value| {
        v.get("type")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned()
    };
    let number = |v: &Value, key: &str| v.get(key).and_then(Value::as_u64);
    let all_requests: std::collections::BTreeSet<u64> = records
        .iter()
        .filter(|(_, v)| kind(v) == "request")
        .filter_map(|(_, v)| number(v, "exchange"))
        .collect();
    let mut seen = std::collections::BTreeSet::new();
    let mut problems = Vec::new();
    for (line, v) in &records {
        match kind(v).as_str() {
            "request" => {
                seen.extend(number(v, "exchange"));
            }
            "response" => {
                if let Some(n) = number(v, "exchange").filter(|n| !seen.contains(n)) {
                    let why = if all_requests.contains(&n) {
                        "comes before its request"
                    } else {
                        "has no request"
                    };
                    problems.push((*line, format!("the response of exchange {n} {why}")));
                }
            }
            "dropped" => {
                for key in ["exchange", "retried_by"] {
                    if let Some(n) = number(v, key).filter(|n| !all_requests.contains(n)) {
                        problems.push((
                            *line,
                            format!(
                                "dropped record: {key} {n} names an exchange that does not exist"
                            ),
                        ));
                    }
                }
            }
            _ => {}
        }
    }
    problems
}

/// ADR 0009 item 5: every blob a take refers to exists under `_blobs/` and matches its
/// hash. Dropped exchanges are not checked: replay never reads them.
fn check_blobs(blobs: &BlobDir, take: &Take) -> Vec<String> {
    let mut refs = BTreeSet::new();
    for exchange in &take.exchanges {
        let bodies = [Some(&exchange.request.body), exchange.response.body.full()];
        for body in bodies.into_iter().flatten() {
            if let Ok(value) = serde_json::from_slice::<Value>(body) {
                crate::take::blobs::references(&value, &mut refs);
            }
        }
        if let ResponseBody::Stream(stream) = &exchange.response.body {
            for data in stream.events.iter().filter_map(|e| e.data.as_deref()) {
                if let Ok(value) = serde_json::from_str::<Value>(data) {
                    crate::take::blobs::references(&value, &mut refs);
                }
            }
        }
    }
    refs.iter()
        .filter_map(|r| blobs.read(r).err().map(|e| format!("{e:#}")))
        .collect()
}

/// The text output: one line per finding, then a summary.
pub fn render(report: &Report, elapsed: std::time::Duration) -> String {
    let mut out = String::new();
    for f in &report.findings {
        let at = match f.line {
            Some(n) => format!("{}:{n}", f.path),
            None => f.path.clone(),
        };
        let severity = match f.severity {
            Severity::Error => "error",
            Severity::Warning => "warning",
        };
        out.push_str(&format!("{at}: {severity}: {}: {}\n", f.kind, f.message));
    }
    let partials = match report.partials {
        0 => String::new(),
        n => format!(" and {n} .partial file(s)"),
    };
    out.push_str(&format!(
        "retake check: {} take(s){partials} in {} checked in {} ms: {} error(s), {} \
         warning(s)",
        report.takes,
        report.takes_dir,
        elapsed.as_millis(),
        report.errors,
        report.warnings
    ));
    if report.fail_on_stale && report.stale > 0 {
        out.push_str(&format!(
            "; {} stale take(s) fail (--fail-on-stale)",
            report.stale
        ));
    }
    out.push('\n');
    out
}
