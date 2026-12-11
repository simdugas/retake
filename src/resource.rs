//! Server-side resources created while recording (ADR 0001 item 4, ADR 0003 item 9).
//!
//! A provider adapter, here the [`ENDPOINTS`] table, recognises the requests that create
//! and delete a resource. When such an exchange completes successfully the take gets a
//! `resource` record:
//!
//! ```text
//! {"type":"resource","exchange":2,"provider":"anthropic","kind":"file","id":"file_011CNha8iCJcU1wXNR6q4V8w","action":"created"}
//! {"type":"resource","exchange":5,"provider":"anthropic","kind":"file","id":"file_011CNha8iCJcU1wXNR6q4V8w","action":"deleted"}
//! ```
//!
//! A resource is *outstanding* when it was created and no record says it was deleted.
//! Recordings that never become a take (discarded or refused, ADR 0003 item 9), and
//! takes replaced or removed by a new recording, have their outstanding resources copied
//! to `_resource.take` (ADR 0002 item 8), where each record also names the take it came
//! from (`take`, `test_id`). `retake reap` ([`crate::reap`]) deletes outstanding
//! resources and notes those it reaped from committed takes with `"action":"reaped"`.

use crate::escape;
use crate::exchange::{Exchange, Provider};
use crate::take::files::{TakesDir, present};
use anyhow::Context;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeSet;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

/// File name of the reap worklist in the takes directory (ADR 0002 item 8).
pub const RESOURCE_TAKE: &str = "_resource.take";

/// `test_id` in the header of `_resource.take`.
pub const RESOURCE_TEST_ID: &str = "_resource";

/// A request shape: HTTP method and path. In a path, `{id}` stands for the resource ID,
/// one whole path segment.
pub type Route = (&'static str, &'static str);

/// One kind of server-side resource a provider lets a recording create.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Endpoint {
    pub provider: Provider,
    /// The record's `kind`.
    pub kind: &'static str,
    /// Creates one; the new resource's ID is the response body's top-level `id`.
    pub create: Route,
    /// Deletes one.
    pub delete: Route,
    /// Stops one still in use, so that it can be deleted. `retake reap` sends it when
    /// the provider refuses the delete with a status other than 404, then deletes again.
    pub cancel: Option<Route>,
}

/// Every resource kind Retake tracks, in one place so other providers and kinds can be
/// added (Anthropic API reference, checked 2026-12-05):
///
/// - Files API: `POST /v1/files` uploads (multipart), `DELETE /v1/files/{file_id}`
///   deletes (`{"id":…,"type":"file_deleted"}`).
/// - Message Batches: `POST /v1/messages/batches` creates, `DELETE
///   /v1/messages/batches/{id}` deletes a batch that has ended processing; one still in
///   progress must first be cancelled with `POST /v1/messages/batches/{id}/cancel`.
pub const ENDPOINTS: &[Endpoint] = &[
    Endpoint {
        provider: Provider::Anthropic,
        kind: "file",
        create: ("POST", "/v1/files"),
        delete: ("DELETE", "/v1/files/{id}"),
        cancel: None,
    },
    Endpoint {
        provider: Provider::Anthropic,
        kind: "message_batch",
        create: ("POST", "/v1/messages/batches"),
        delete: ("DELETE", "/v1/messages/batches/{id}"),
        cancel: Some(("POST", "/v1/messages/batches/{id}/cancel")),
    },
];

/// The endpoint of `kind` at `provider` (a record's `provider` string).
pub fn endpoint(provider: &str, kind: &str) -> Option<&'static Endpoint> {
    ENDPOINTS
        .iter()
        .find(|e| e.provider.prefix() == provider && e.kind == kind)
}

/// What a `resource` record says happened.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Action {
    /// An exchange of the recording created it.
    Created,
    /// An exchange of the recording deleted it.
    Deleted,
    /// `retake reap` deleted it (only in `_resource.take`, for resources named by a
    /// committed take).
    Reaped,
}

/// A `resource` record (ADR 0001 item 4).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResourceRecord {
    /// The exchange that created or deleted it, in the take named by `take` if set,
    /// otherwise in this take. Absent on `reaped` records.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exchange: Option<usize>,
    /// Provider route prefix, e.g. `anthropic`.
    pub provider: String,
    /// The resource kind, e.g. `file` or `message_batch` ([`ENDPOINTS`]).
    pub kind: String,
    /// The provider's ID for it.
    pub id: String,
    pub action: Action,
    /// In `_resource.take`: the take (or `.partial`) the record was copied from,
    /// relative to the takes directory, with `/` separators.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub take: Option<String>,
    /// In `_resource.take`: that take's test ID.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub test_id: Option<String>,
}

impl ResourceRecord {
    /// Checks what the take schema requires and `retake reap` relies on: a provider,
    /// kind and ID that are not empty (ADR 0012 item 4, in release builds too).
    pub fn check(&self) -> anyhow::Result<()> {
        for (field, value) in [
            ("provider", &self.provider),
            ("kind", &self.kind),
            ("id", &self.id),
        ] {
            anyhow::ensure!(!value.is_empty(), "resource record with an empty {field}");
        }
        Ok(())
    }

    /// Identity of the resource: provider, kind and ID.
    pub fn key(&self) -> (&str, &str, &str) {
        (&self.provider, &self.kind, &self.id)
    }

    /// For summaries: `file file_011… (t.py/test_a.take, exchange 2)`, with the take's
    /// strings escaped (ADR 0015 item 7).
    pub fn describe(&self) -> String {
        let (kind, id) = (escape::line(&self.kind), escape::line(&self.id));
        let mut place = Vec::new();
        if let Some(take) = &self.take {
            place.push(escape::line(take));
        }
        if let Some(n) = self.exchange {
            place.push(format!("exchange {n}"));
        }
        if place.is_empty() {
            format!("{kind} {id}")
        } else {
            format!("{kind} {id} ({})", place.join(", "))
        }
    }
}

/// A resource an exchange created or deleted, before it is written.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Detected {
    pub provider: Provider,
    pub kind: &'static str,
    pub id: String,
    pub action: Action,
}

/// The resource `exchange` created or deleted, if it is a successful (2xx) exchange with
/// one of the [`ENDPOINTS`]. Streamed responses never create resources.
pub fn detect(exchange: &Exchange) -> Option<Detected> {
    let (request, response) = (&exchange.request, &exchange.response);
    if !(200..300).contains(&response.status) {
        return None;
    }
    let path = request.path.trim_end_matches('/');
    for e in ENDPOINTS.iter().filter(|e| e.provider == request.provider) {
        if request.method == e.create.0 && path == e.create.1 {
            let body: Value = serde_json::from_slice(response.body.full()?).ok()?;
            let id = body.get("id")?.as_str().filter(|s| !s.is_empty())?;
            return Some(Detected {
                provider: e.provider,
                kind: e.kind,
                id: id.to_owned(),
                action: Action::Created,
            });
        }
        if request.method == e.delete.0
            && let Some(id) = capture(e.delete.1, path)
        {
            return Some(Detected {
                provider: e.provider,
                kind: e.kind,
                id,
                action: Action::Deleted,
            });
        }
    }
    None
}

fn capture(template: &str, path: &str) -> Option<String> {
    let (t, p): (Vec<&str>, Vec<&str>) = (template.split('/').collect(), path.split('/').collect());
    if t.len() != p.len() {
        return None;
    }
    let mut id = None;
    for (t, p) in t.iter().zip(&p) {
        if *t == "{id}" {
            if p.is_empty() {
                return None;
            }
            id = Some((*p).to_owned());
        } else if t != p {
            return None;
        }
    }
    id
}

/// `template` with `{id}` replaced.
pub fn fill(template: &str, id: &str) -> String {
    template.replace("{id}", id)
}

/// The records worth keeping from one take's `records` once the take is gone: resources
/// it created and did not delete, and deletions of resources it did not create (they
/// settle a resource another take created).
pub fn net(records: &[ResourceRecord]) -> Vec<ResourceRecord> {
    let created: BTreeSet<_> = keys(records, |a| a == Action::Created);
    let deleted: BTreeSet<_> = keys(records, |a| a != Action::Created);
    records
        .iter()
        .filter(|r| match r.action {
            Action::Created => !deleted.contains(&r.key()),
            _ => !created.contains(&r.key()),
        })
        .cloned()
        .collect()
}

fn keys(
    records: &[ResourceRecord],
    which: impl Fn(Action) -> bool,
) -> BTreeSet<(&str, &str, &str)> {
    records
        .iter()
        .filter(|r| which(r.action))
        .map(ResourceRecord::key)
        .collect()
}

/// The resources `records` created and nothing in `records` deleted or reaped, once
/// each, in order of first creation.
pub fn outstanding<'a>(
    records: impl IntoIterator<Item = &'a ResourceRecord>,
) -> Vec<ResourceRecord> {
    let records: Vec<&ResourceRecord> = records.into_iter().collect();
    let gone: BTreeSet<_> = records
        .iter()
        .filter(|r| r.action != Action::Created)
        .map(|r| r.key())
        .collect();
    let mut seen = BTreeSet::new();
    records
        .iter()
        .filter(|r| r.action == Action::Created && !gone.contains(&r.key()))
        .filter(|r| seen.insert(r.key()))
        .map(|r| (*r).clone())
        .collect()
}

/// The run summary's lines about `records`, the resources a recording run created and
/// deleted (ADR 0003 item 9): those it created and did not delete. Without the
/// `retake: ` prefix; empty when there are none.
pub fn summary(records: &[ResourceRecord]) -> Vec<String> {
    let left = outstanding(records);
    if left.is_empty() {
        return Vec::new();
    }
    let mut lines = vec![format!(
        "{} resource(s) created by this recording and not deleted; `retake reap` deletes \
         them:",
        left.len()
    )];
    lines.extend(left.iter().map(|r| format!("  {}", r.describe())));
    lines
}

/// The test ID and `resource` records of a take file in `files`, read line by line without the rest of
/// the take parser: lines that are not JSON objects, or not `resource` records, are
/// skipped, so a damaged take still gives up its resources.
pub fn read(
    files: &TakesDir,
    path: &Path,
) -> anyhow::Result<(Option<String>, Vec<ResourceRecord>)> {
    let file = files
        .open(path)
        .with_context(|| format!("cannot open {}", crate::escape::path(path)))?;
    let lines = read_lines(file, path)?;
    Ok((lines.test_id, lines.records))
}

struct Lines {
    test_id: Option<String>,
    records: Vec<ResourceRecord>,
    unread: usize,
}

fn read_lines(file: std::fs::File, path: &Path) -> anyhow::Result<Lines> {
    let mut test_id = None;
    let mut records = Vec::new();
    let mut unread = 0;
    for line in BufReader::new(file).split(b'\n') {
        let line = line.with_context(|| format!("cannot read {}", crate::escape::path(path)))?;
        if line.trim_ascii().is_empty() {
            continue;
        }
        let Some(value) = serde_json::from_slice::<Value>(&line)
            .ok()
            .filter(Value::is_object)
        else {
            unread += 1;
            continue;
        };
        match value.get("type").and_then(Value::as_str) {
            Some("header") if test_id.is_none() => {
                test_id = value
                    .get("test_id")
                    .and_then(Value::as_str)
                    .map(str::to_owned);
            }
            Some("resource") => match serde_json::from_value::<ResourceRecord>(value) {
                Ok(r) if r.check().is_ok() => records.push(r),
                _ => unread += 1,
            },
            _ => {}
        }
    }
    Ok(Lines {
        test_id,
        records,
        unread,
    })
}

/// `path` relative to `dir`, with `/` separators, or the whole path if outside `dir`.
pub fn label(path: &Path, dir: &Path) -> String {
    let rel = path.strip_prefix(dir).unwrap_or(path);
    rel.to_string_lossy().replace('\\', "/")
}

static RESOURCE_TAKE_WRITE_LOCK: Mutex<()> = Mutex::new(());

/// Appends `records` to `_resource.take` at `file`, creating it with a header if needed.
/// Records already there (same resource and action) are skipped. Returns how many were
/// appended.
pub fn stash(file: &Path, records: &[ResourceRecord]) -> anyhow::Result<usize> {
    if records.is_empty() {
        return Ok(0);
    }
    let _guard = RESOURCE_TAKE_WRITE_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let files = TakesDir::holding(file);
    let new = not_in(file, records)?;
    if new.is_empty() {
        return Ok(0);
    }
    let mut out = Vec::new();
    if present(file) {
        if !ends_with_newline(&files, file)? {
            out.push(b'\n');
        }
    } else {
        let dir = files.path();
        files
            .create_dir_all(dir)
            .with_context(|| format!("cannot create {}", crate::escape::path(dir)))?;
        out.extend_from_slice(&header_line()?);
    }
    for r in &new {
        out.extend_from_slice(&record_line(r)?);
    }
    let mut f = files
        .append(file)
        .with_context(|| format!("cannot open {}", crate::escape::path(file)))?;
    f.write_all(&out)
        .and_then(|()| f.sync_all())
        .with_context(|| format!("cannot append to {}", crate::escape::path(file)))?;
    Ok(new.len())
}

/// Those of `records`, once each, that the `_resource.take` at `file` does not hold.
fn not_in<'a>(
    file: &Path,
    records: &'a [ResourceRecord],
) -> anyhow::Result<Vec<&'a ResourceRecord>> {
    let existing = if present(file) {
        read(&TakesDir::holding(file), file)?.1
    } else {
        Vec::new()
    };
    let mut have: BTreeSet<_> = existing.iter().map(|r| (r.key(), r.action)).collect();
    Ok(records
        .iter()
        .filter(|r| have.insert((r.key(), r.action)))
        .collect())
}

/// Whether the file at `file` is empty or ends with a newline, so that an appended record
/// does not join a line torn by an earlier, interrupted write.
fn ends_with_newline(files: &TakesDir, file: &Path) -> anyhow::Result<bool> {
    use std::io::{Read, Seek, SeekFrom};
    let mut f = files
        .open(file)
        .with_context(|| format!("cannot open {}", crate::escape::path(file)))?;
    if f.metadata()?.len() == 0 {
        return Ok(true);
    }
    let mut last = [0u8];
    f.seek(SeekFrom::End(-1))
        .and_then(|_| f.read_exact(&mut last))
        .with_context(|| format!("cannot read {}", crate::escape::path(file)))?;
    Ok(last[0] == b'\n')
}

/// Replaces `_resource.take` at `file` with exactly `records` (used by `retake reap`),
/// or removes it when there are none.
pub fn rewrite(file: &Path, records: &[ResourceRecord]) -> anyhow::Result<()> {
    let _guard = RESOURCE_TAKE_WRITE_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let files = TakesDir::holding(file);
    if records.is_empty() {
        return match files.remove_file(file) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                Err(e).with_context(|| format!("cannot remove {}", crate::escape::path(file)))
            }
            _ => Ok(()),
        };
    }
    let mut out = header_line()?;
    for r in records {
        out.extend_from_slice(&record_line(r)?);
    }
    let mut tmp = file.as_os_str().to_owned();
    tmp.push(".rewriting");
    let tmp = PathBuf::from(tmp);
    files.replace(file, &tmp, &out).with_context(|| {
        format!(
            "cannot replace {} through {}",
            crate::escape::path(file),
            crate::escape::path(&tmp)
        )
    })
}

/// Copies the records worth keeping ([`net`]) of the take or `.partial` at `take` to
/// `_resource.take` at `file`, labelled with where they came from. Returns how many
/// were appended.
pub fn stash_take(take: &Path, file: &Path) -> anyhow::Result<usize> {
    let files = TakesDir::holding(file);
    let (test_id, records) = read(&files, take)?;
    stash(file, &labelled(net(&records), take, files.path(), test_id))
}

/// How many records [`stash_take`] would append, or why it would fail to read them,
/// appending none.
pub fn unsaved(take: &Path, file: &Path) -> anyhow::Result<usize> {
    let (_, records) = read(&TakesDir::holding(file), take)?;
    let records = net(&records);
    if records.is_empty() {
        return Ok(0);
    }
    Ok(not_in(file, &records)?.len())
}

/// Before the take at `old` is replaced by `new` (or removed, `new` is `None`): copies
/// its outstanding resources that `new` does not name to `_resource.take` at `file`, so
/// `retake reap` still finds them. A missing `old` copies nothing; one that cannot be
/// opened, a symbolic link included, is an error, and the caller then leaves it there
/// (ADR 0003 items 9 and 10). Lines of `old` that cannot be read are warned about.
pub fn stash_superseded(old: &Path, new: Option<&Path>, file: &Path) -> anyhow::Result<usize> {
    let files = TakesDir::holding(file);
    let Lines {
        test_id,
        records,
        unread,
    } = match files.open(old) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(0),
        opened => read_lines(
            opened.with_context(|| format!("cannot open {}", crate::escape::path(old)))?,
            old,
        )?,
    };
    if unread > 0 {
        let verb = if new.is_some() { "replaced" } else { "removed" };
        eprintln!(
            "retake: warning: {unread} line(s) of {}, which is being {verb}, could not be read; \
             `retake reap` cannot list a resource recorded there",
            crate::escape::line(&old.to_string_lossy().replace('\\', "/"))
        );
    }
    let named: BTreeSet<(String, String, String)> = match new.map(|new| read(&files, new)) {
        Some(Ok((_, new))) => new
            .iter()
            .map(|r| (r.provider.clone(), r.kind.clone(), r.id.clone()))
            .collect(),
        _ => BTreeSet::new(),
    };
    let left: Vec<ResourceRecord> = outstanding(&records)
        .into_iter()
        .filter(|r| !named.contains(&(r.provider.clone(), r.kind.clone(), r.id.clone())))
        .collect();
    stash(file, &labelled(left, old, files.path(), test_id))
}

fn labelled(
    records: Vec<ResourceRecord>,
    take: &Path,
    dir: &Path,
    test_id: Option<String>,
) -> Vec<ResourceRecord> {
    let name = label(take, dir);
    let name = name.strip_suffix(".partial").unwrap_or(&name).to_owned();
    records
        .into_iter()
        .map(|mut r| {
            r.take.get_or_insert_with(|| name.clone());
            if r.test_id.is_none() {
                r.test_id = test_id.clone();
            }
            r
        })
        .collect()
}

fn header_line() -> anyhow::Result<Vec<u8>> {
    let header = crate::take::TakeHeader::new(
        std::time::SystemTime::now(),
        Some(RESOURCE_TEST_ID.to_owned()),
    );
    crate::take::jsonl::header_line(&header)
}

/// One `resource` record as a line.
pub fn record_line(r: &ResourceRecord) -> anyhow::Result<Vec<u8>> {
    crate::take::jsonl::resource_line(r)
}

#[cfg(test)]
mod tests;
