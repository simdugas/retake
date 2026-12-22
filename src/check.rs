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
//! A symbolic link at the name of a take or `.partial`, or to a directory, is an error,
//! and is not followed (ADR 0003 item 10).
//!
//! It also reports, as warnings: stray `.partial` files and temporary copies of them,
//! takes recorded from failing or
//! unfinished runs, streams that never ended, streams holding a transient or account
//! `error` event and non-streamed error responses whose body's error type makes them
//! transient or account where their status alone did not (ADR 0003 item 4), and takes
//! stale by Retake version (ADR 0010 item 4). Errors make it exit 1; warnings do not, unless `--fail-on-stale` applies to
//! a stale take.

use crate::app::MAIN_TAKE;
use crate::control::SESSION_TAKE;
use crate::errors::ErrorClass;
use crate::exchange::{Provider, ResponseBody};
use crate::leftovers::{self, PARTIAL_SUFFIX, files_ending, links_ending};
use crate::matcher::Role;
use crate::matcher::content::ContentMatcher;
use crate::redact::policy::Policy;
use crate::take::blobs::BlobDir;
use crate::take::files::{LINK, TakesDir};
use crate::take::format::{self, Readable};
use crate::take::jsonl;
use crate::take::{SESSION_TEST_ID, Take, TestOutcome};
use serde::Serialize;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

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
    /// The take, `.partial` or linked directory, as found under the takes directory.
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
    /// Leftover `.partial` files found, links included.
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
        crate::escape::path(dir)
    );
    let listed = |found: std::io::Result<Vec<PathBuf>>| {
        found.map_err(|e| anyhow::anyhow!("cannot list {}: {e}", crate::escape::path(dir)))
    };
    // ADR 0003 item 10: a link at a name Retake uses is reported, never followed.
    let links = listed(leftovers::links(dir))?;
    let linked = leftovers::linked_dirs(dir)
        .map_err(|e| anyhow::anyhow!("cannot list {}: {e}", crate::escape::path(dir)))?;
    let mut takes = Vec::new();
    for suffix in [".take", ".take.zst"] {
        takes.extend(listed(files_ending(dir, suffix))?);
        takes.extend(links_ending(&links, suffix));
    }
    takes.sort();
    let mut partials = listed(files_ending(dir, PARTIAL_SUFFIX))?;
    partials.extend(links_ending(&links, PARTIAL_SUFFIX));
    partials.sort();
    let mut copies = listed(leftovers::partial_copies(dir))?;
    for suffix in [leftovers::REFUSING_SUFFIX, leftovers::COMPLETING_SUFFIX] {
        copies.extend(links_ending(&links, &format!("{PARTIAL_SUFFIX}{suffix}")));
    }
    copies.sort();

    let files = TakesDir::new(dir);
    let mut findings = Vec::new();
    for take in &takes {
        check_take(
            &files,
            take,
            policy,
            &BlobDir::within(dir, take),
            &mut findings,
        );
    }
    for partial in &partials {
        if links.contains(partial) {
            findings.push(Finding {
                path: display(partial),
                line: None,
                severity: Severity::Error,
                kind: "unreadable",
                message: LINK.to_owned(),
            });
            continue;
        }
        let message = match crate::take::jsonl::refused(&files, partial) {
            Ok(Some(why)) => format!(
                "leftover .partial file of a refused recording ({}), kept for debugging; \
                 it is never finalized; `retake clean` removes it",
                crate::escape::line(&why)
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
        let message = if links.contains(copy) {
            "a symbolic link where Retake keeps a temporary copy of a .partial file; remove it"
        } else {
            "leftover temporary copy of a .partial file, from a run that stopped while \
             rewriting it; not scanned for secrets and not covered by `.gitignore`; \
             `retake clean` removes it"
        };
        findings.push(Finding {
            path: display(copy),
            line: None,
            severity: Severity::Warning,
            kind: "partial",
            message: message.to_owned(),
        });
    }
    for linked in linked {
        findings.push(Finding {
            path: display(&linked.0),
            line: None,
            severity: Severity::Error,
            kind: "unreadable",
            message: LINK.to_owned(),
        });
    }
    let count = |s| findings.iter().filter(|f| f.severity == s).count();
    let (errors, warnings) = (count(Severity::Error), count(Severity::Warning));
    let stale = findings.iter().filter(|f| f.kind == "stale").count();
    Ok(Report {
        version: 1,
        takes_dir: display(dir),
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

fn check_take(
    files: &TakesDir,
    path: &Path,
    policy: &Arc<Policy>,
    blobs: &BlobDir,
    findings: &mut Vec<Finding>,
) {
    let mut add = |line, severity, kind, message: String| {
        findings.push(Finding {
            path: display(path),
            line,
            severity,
            kind,
            message,
        })
    };
    let bytes = match files.read(path) {
        Ok(b) => b,
        Err(e) => return add(None, Severity::Error, "unreadable", e.to_string()),
    };
    if jsonl::is_compressed(&bytes) {
        let msg = "compressed takes (ADR 0001 item 6) are not supported yet".to_owned();
        return add(None, Severity::Error, "unreadable", msg);
    }

    match crate::redact::scan::scan(&policy.patterns, bytes.as_slice()) {
        Ok(found) => {
            for finding in found {
                let msg = format!(
                    "the current redaction patterns match ({}); remove the secret and \
                     re-record the take",
                    finding.pattern
                );
                add(Some(finding.line), Severity::Error, "secret", msg);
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
    let kept_on_purpose = |exchange: u64| {
        footer
            .kept_errors
            .iter()
            .any(|id| u64::try_from(id.0).is_ok_and(|id| id == exchange))
    };
    for ErrorEvent {
        line,
        exchange,
        kind,
        class,
    } in error_events(&bytes)
        .into_iter()
        .filter(|e| !kept_on_purpose(e.exchange))
    {
        let article = if kind.starts_with(['a', 'e', 'i', 'o', 'u']) {
            "an"
        } else {
            "a"
        };
        let msg = format!(
            "exchange {exchange} has {article} {kind} event in its stream, {}; recording \
             now refuses it or drops it when retried; re-record the take, or keep such errors \
             with expect_errors or --allow-errors",
            class.described()
        );
        add(Some(line), warn, "error_event", msg);
    }
    for StricterErrorBody {
        line,
        exchange,
        status,
        kind,
        class,
        by_status,
    } in error_bodies(&bytes)
        .into_iter()
        .filter(|b| !kept_on_purpose(b.exchange))
    {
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
    // ADR 0007 item 9: replay matches `_main.take` and `_session.take` as shared takes
    // whatever their header says; other takes as the test that opens them.
    let role = match (
        path.file_name().and_then(|n| n.to_str()),
        &take.header.test_id,
    ) {
        (Some(MAIN_TAKE), _) => Role::Main,
        (Some(SESSION_TAKE), _) => Role::Session,
        (_, None) => Role::Main,
        (_, Some(id)) if id == SESSION_TEST_ID => Role::Session,
        (_, Some(id)) => Role::Test(id.clone()),
    };
    if let Err(e) = role.check(&take.header) {
        return add(None, Severity::Error, "structure", format!("{e:#}"));
    }
    // ADR 0008 item 16: the rules of the current retake.toml must not make two different
    // recordings indistinguishable.
    if let Err(e) = ContentMatcher::with_policy(take, &role, Arc::clone(policy)) {
        add(None, Severity::Error, "guard", format!("{e:#}"));
    }
}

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

struct KeptRecord {
    line: usize,
    exchange: u64,
    value: Value,
}

/// The provider of each exchange, from its `request` record.
fn providers(records: &[KeptRecord]) -> BTreeMap<u64, Provider> {
    records
        .iter()
        .filter(|r| r.value["type"] == "request")
        .filter_map(|r| {
            let provider = Provider::from_prefix(r.value["provider"].as_str()?)?;
            Some((r.exchange, provider))
        })
        .collect()
}

fn records_not_dropped(bytes: &[u8]) -> Vec<KeptRecord> {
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
            Some(KeptRecord {
                line,
                exchange,
                value: v,
            })
        })
        .collect()
}

struct StricterErrorBody {
    line: usize,
    exchange: u64,
    status: u16,
    kind: String,
    class: ErrorClass,
    by_status: ErrorClass,
}

fn error_bodies(bytes: &[u8]) -> Vec<StricterErrorBody> {
    use crate::errors::{body_error, classify};
    let mut found = Vec::new();
    let records = records_not_dropped(bytes);
    let providers = providers(&records);
    for KeptRecord {
        line,
        exchange,
        value: v,
    } in records
    {
        if v["type"] != "response" {
            continue;
        }
        let Some(&provider) = providers.get(&exchange) else {
            continue;
        };
        let Some(status) = v.get("status").and_then(Value::as_u64) else {
            continue;
        };
        let Ok(status) = u16::try_from(status) else {
            continue;
        };
        let Some(body) = v.get("body") else {
            continue;
        };
        let Some(kind) = body_error(provider, status, body.to_string().as_bytes()) else {
            continue;
        };
        let class = classify(provider, status, None, Some(&kind));
        let by_status = classify(provider, status, None, None);
        if matches!(class, ErrorClass::Account | ErrorClass::Transient) && class != by_status {
            found.push(StricterErrorBody {
                line,
                exchange,
                status,
                kind,
                class,
                by_status,
            });
        }
    }
    found
}

struct ErrorEvent {
    line: usize,
    exchange: u64,
    kind: String,
    class: ErrorClass,
}

fn error_events(bytes: &[u8]) -> Vec<ErrorEvent> {
    use crate::errors::{error_type_class, stream_error};
    let mut found = Vec::new();
    let records = records_not_dropped(bytes);
    let providers = providers(&records);
    for KeptRecord {
        line,
        exchange,
        value: v,
    } in records
    {
        if v["type"] != "event" {
            continue;
        }
        let Some(&provider) = providers.get(&exchange) else {
            continue;
        };
        let data = match (v.get("data"), v.get("data_text").and_then(Value::as_str)) {
            (Some(d), _) => Some(d.to_string()),
            (None, Some(t)) => Some(t.to_owned()),
            (None, None) => None,
        };
        let Some(kind) = stream_error(provider, v["event"].as_str(), data.as_deref()) else {
            continue;
        };
        let class = error_type_class(provider, &kind);
        if matches!(class, ErrorClass::Account | ErrorClass::Transient) {
            found.push(ErrorEvent {
                line,
                exchange,
                kind,
                class,
            });
        }
    }
    found
}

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

/// The text output: one line per finding, then a summary. Paths and messages are escaped
/// (ADR 0015 item 7): a take's file name could hold control characters, and a message
/// keeps only its own line breaks.
pub fn render(report: &Report, elapsed: std::time::Duration) -> String {
    let mut out = String::new();
    for f in &report.findings {
        let path = crate::escape::line(&f.path);
        let at = match f.line {
            Some(n) => format!("{path}:{n}"),
            None => path,
        };
        let severity = match f.severity {
            Severity::Error => "error",
            Severity::Warning => "warning",
        };
        out.push_str(&format!(
            "{at}: {severity}: {}: {}\n",
            f.kind,
            crate::escape::text(&f.message)
        ));
    }
    let partials = match report.partials {
        0 => String::new(),
        n => format!(" and {n} .partial file(s)"),
    };
    out.push_str(&format!(
        "retake check: {} take(s){partials} in {} checked in {} ms: {} error(s), {} \
         warning(s)",
        report.takes,
        crate::escape::line(&report.takes_dir),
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
