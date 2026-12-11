//! JSONL take files (ADR 0001, 0002, 0003).
//!
//! One record per line:
//!
//! ```text
//! {"type":"header","format":1,"test_id":"_main","recorded_at":"2026-12-04T10:00:00.000Z","retake_version":"0.1.0"}
//! {"type":"request","exchange":0,"provider":"anthropic","method":"POST","path":"/v1/messages","headers":[["content-type","application/json"]],"body":{...}}
//! {"type":"response","exchange":0,"status":200,"headers":[["content-type","application/json"]],"body":{...}}
//! {"type":"footer","run_exit":0}
//! ```
//!
//! The footer is written last, when the recording finishes; a take without one is
//! incomplete (ADR 0001 item 4).
//!
//! A streamed exchange (ADR 0004) has a `response` record marked `"stream":true` and no
//! body, written when the response headers arrive, then one `event` record per server-sent
//! event as it completes, then a `stream_end` record:
//!
//! ```text
//! {"type":"request","exchange":1,"provider":"anthropic","method":"POST","path":"/v1/messages","headers":[...],"body":{...,"stream":true}}
//! {"type":"response","exchange":1,"status":200,"headers":[["content-type","text/event-stream"]],"stream":true}
//! {"type":"event","exchange":1,"offset_ms":0,"event":"message_start","data":{"type":"message_start",...}}
//! {"type":"event","exchange":1,"offset_ms":412,"data_text":"[DONE]"}
//! {"type":"stream_end","exchange":1,"offset_ms":415,"outcome":"complete"}
//! ```
//!
//! `offset_ms` counts from the moment the response headers arrived. An event's `data` is
//! stored like a body: `data` when it parses as JSON, `data_text` otherwise, neither when
//! the event had no `data:` line; `event` and `id` are left out when the event had no
//! `event:` or `id:` field.
//! Records of concurrent exchanges may interleave (ADR 0003 item 7).
//!
//! A `stream_end` record's `outcome` is `complete`, `upstream_error` or `client_closed`
//! ([`StreamOutcome`]). A stream without a `stream_end` was still in flight when the
//! recording stopped; the reader drops that exchange (ADR 0003 item 6, ADR 0006 item 12)
//! and counts it in [`Take::unfinished_streams`].
//!
//! An exchange a later retry superseded (ADR 0003 item 4: a transient error followed by
//! a successful retry of the same request) is marked by a `dropped` record after its own
//! records, naming the retry. Its lines stay in the file; the reader leaves it out and
//! counts it in [`Take::dropped_exchanges`]:
//!
//! ```text
//! {"type":"dropped","exchange":1,"retried_by":2}
//! ```
//!
//! A server-side resource an exchange created or deleted (ADR 0003 item 9) gets a
//! `resource` record after that exchange's records ([`crate::resource`]):
//!
//! ```text
//! {"type":"resource","exchange":2,"provider":"anthropic","kind":"file","id":"file_011CNha8iCJcU1wXNR6q4V8w","action":"created"}
//! ```
//!
//! Bodies that parse as JSON are stored as JSON values (`body`), so key order and
//! whitespace are not preserved but values are, numbers included (serde_json's
//! `arbitrary_precision` keeps their original text). Other UTF-8 bodies are stored as
//! `body_text`; an empty body has neither key. Every record is redacted before it is
//! written (ADR 0005, [`crate::redact`]). A body Retake cannot scan is stored as
//! `body_withheld` (`{"withheld":"sha256:…","bytes":N,"media_type":…}`), or, opted in
//! with `--allow-unscanned`, in a blob file referred to by `body_blob`
//! (`{"blob":"sha256:…","bytes":N,"media_type":…}`, ADR 0009 item 3, [`super::blobs`]);
//! the header then carries `allow_unscanned` and the footer lists each such part in
//! `unscanned`. Base64 blocks inside JSON bodies are decoded, withheld or moved to blobs
//! the same way ([`crate::redact::body`]). Every blob a take refers to is checked when
//! it is loaded (ADR 0009 item 5); a missing or changed blob refuses the take.
//! `body_base64` (opted-in content stored inline) is still read, never written.
//!
//! Versioning (ADR 0011): the reader ignores fields it does not know and refuses record
//! types it does not know; the header's `format` is checked first, by
//! [`super::format::readable`], before any other record is read. The header's
//! `retake_version` (ADR 0010 item 1) is optional on read: takes recorded before it
//! existed lack it. The schema of every record is `schema/take-v1.schema.json`.

use super::blobs::{BlobDir, BlobRef, BlobSource, TakeBlobs};
use super::files::TakesDir;
use super::{
    ExchangeId, Leftover, RunExit, Sealed, StreamId, Take, TakeFooter, TakeHeader, TakeStore,
    TakeWriter, TestOutcome,
};
use crate::exchange::{
    Exchange, Headers, Provider, RecordedStream, Request, Response, ResponseBody, StreamEnd,
    StreamEvent, StreamOutcome,
};
use crate::redact::Placeholders;
use crate::redact::body::{BodyForm, MediaRange, UnscannedPart, Withheld};
use crate::redact::policy::Policy;
use crate::resource::{Action, Detected, ResourceRecord};
use anyhow::{Context, bail};
use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64;
use bytes::Bytes;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::fs::File;
use std::io::{BufRead, BufReader, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// Version of the record schema written in the header.
pub const FORMAT_VERSION: u32 = super::format::CURRENT;

/// `test_id` value of a take recorded without a test-runner plugin (ADR 0002 item 6).
pub const MAIN_TEST_ID: &str = "_main";

const ZSTD_MAGIC: [u8; 4] = [0x28, 0xB5, 0x2F, 0xFD];

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Record {
    Header {
        format: u32,
        test_id: String,
        recorded_at: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        retake_version: Option<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        allow_unscanned: Vec<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        refused: Option<String>,
    },
    Request {
        exchange: usize,
        provider: String,
        method: String,
        path: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        query: Option<String>,
        headers: Headers,
        #[serde(flatten)]
        body: StoredBody,
    },
    Response {
        exchange: usize,
        status: u16,
        headers: Headers,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        stream: bool,
        #[serde(flatten)]
        body: StoredBody,
    },
    Event {
        exchange: usize,
        offset_ms: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        event: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        id: Option<String>,
        #[serde(flatten)]
        data: StoredData,
    },
    StreamEnd {
        exchange: usize,
        offset_ms: u64,
        outcome: Outcome,
    },
    Dropped {
        exchange: usize,
        retried_by: usize,
    },
    Resource(ResourceRecord),
    Footer {
        #[serde(
            default,
            skip_serializing_if = "Option::is_none",
            deserialize_with = "present"
        )]
        run_exit: Option<Option<i32>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        outcome: Option<StoredOutcome>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        unscanned: Vec<StoredUnscanned>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        kept_errors: Vec<usize>,
    },
}

fn present<'de, D, T>(d: D) -> Result<Option<Option<T>>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    Option::<T>::deserialize(d).map(Some)
}

fn stored_kept_errors(footer: &TakeFooter) -> Vec<usize> {
    footer.kept_errors.iter().map(|id| id.0).collect()
}

fn stored_run_exit(r: RunExit) -> Option<i32> {
    match r {
        RunExit::Code(c) => Some(c),
        RunExit::Unfinished => None,
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct StoredUnscanned {
    exchange: usize,
    record: String,
    pointer: String,
    media_type: String,
    bytes: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    blob: Option<String>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum StoredOutcome {
    Passed,
    Failed,
}

impl From<TestOutcome> for StoredOutcome {
    fn from(o: TestOutcome) -> StoredOutcome {
        match o {
            TestOutcome::Passed => StoredOutcome::Passed,
            TestOutcome::Failed => StoredOutcome::Failed,
        }
    }
}

impl From<StoredOutcome> for TestOutcome {
    fn from(o: StoredOutcome) -> TestOutcome {
        match o {
            StoredOutcome::Passed => TestOutcome::Passed,
            StoredOutcome::Failed => TestOutcome::Failed,
        }
    }
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct StoredBody {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    body: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    body_text: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    body_withheld: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    body_blob: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    body_multipart: Option<Vec<Value>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    body_base64: Option<String>,
}

enum Decoded {
    Bytes(Bytes),
    Withheld(Withheld),
}

impl StoredBody {
    fn from_form(form: BodyForm) -> StoredBody {
        let mut stored = StoredBody::default();
        match form {
            BodyForm::Empty => {}
            BodyForm::Json(value) => stored.body = Some(value),
            BodyForm::Text(text) => stored.body_text = Some(text),
            BodyForm::Withheld(w) => stored.body_withheld = Some(w.to_json()),
            BodyForm::Blob(b) => stored.body_blob = Some(b.to_json()),
            BodyForm::Multipart(parts) => stored.body_multipart = Some(parts),
        }
        stored
    }

    fn blobs(&self, out: &mut BTreeSet<BlobRef>) {
        for v in [&self.body, &self.body_blob].into_iter().flatten() {
            super::blobs::references(v, out);
        }
        for part in self.body_multipart.iter().flatten() {
            super::blobs::references(part, out);
        }
    }

    fn decode(self, blobs: Option<&TakeBlobs>) -> anyhow::Result<Decoded> {
        let keys = [
            self.body.is_some(),
            self.body_text.is_some(),
            self.body_withheld.is_some(),
            self.body_blob.is_some(),
            self.body_multipart.is_some(),
            self.body_base64.is_some(),
        ];
        anyhow::ensure!(
            keys.iter().filter(|k| **k).count() <= 1,
            "record has more than one of body, body_text, body_withheld, body_blob, \
             body_multipart, body_base64"
        );
        Ok(if let Some(mut value) = self.body {
            if let Some(blobs) = blobs {
                crate::redact::body::to_wire(&mut value, blobs)?;
            }
            Decoded::Bytes(Bytes::from(serde_json::to_vec(&value)?))
        } else if let Some(text) = self.body_text {
            Decoded::Bytes(Bytes::from(text))
        } else if let Some(w) = self.body_withheld {
            Decoded::Withheld(
                Withheld::from_json(&w).context("body_withheld is not a withheld body")?,
            )
        } else if let Some(parts) = self.body_multipart {
            let value = crate::redact::multipart::comparable(&parts);
            Decoded::Bytes(Bytes::from(serde_json::to_vec(&value)?))
        } else if let Some(b) = self.body_blob {
            let blob = BlobRef::from_json(&b).context("body_blob is not a blob reference")?;
            Decoded::Bytes(match blobs {
                Some(blobs) => blobs.content(&blob)?,
                None => Bytes::from(serde_json::to_vec(&b)?),
            })
        } else if let Some(b64) = self.body_base64 {
            Decoded::Bytes(Bytes::from(
                BASE64.decode(b64).context("body_base64 is not base64")?,
            ))
        } else {
            Decoded::Bytes(Bytes::new())
        })
    }

    fn decode_request(self) -> anyhow::Result<Bytes> {
        if let Some(b) = &self.body_blob {
            BlobRef::from_json(b).context("body_blob is not a blob reference")?;
            return Ok(Bytes::from(serde_json::to_vec(b)?));
        }
        Ok(match self.decode(None)? {
            Decoded::Bytes(b) => b,
            Decoded::Withheld(w) => Bytes::from(serde_json::to_vec(&w.to_json())?),
        })
    }
}

/// The bytes a stored request body stands for, as the matcher compares them. Used for
/// recorded requests (via the reader) and incoming ones alike.
pub fn request_bytes(form: &BodyForm) -> Bytes {
    match form {
        BodyForm::Empty => Bytes::new(),
        BodyForm::Json(v) => Bytes::from(serde_json::to_vec(v).unwrap_or_default()),
        BodyForm::Text(t) => Bytes::from(t.clone()),
        BodyForm::Withheld(w) => Bytes::from(serde_json::to_vec(&w.to_json()).unwrap_or_default()),
        BodyForm::Blob(b) => Bytes::from(serde_json::to_vec(&b.to_json()).unwrap_or_default()),
        BodyForm::Multipart(parts) => Bytes::from(
            serde_json::to_vec(&crate::redact::multipart::comparable(parts)).unwrap_or_default(),
        ),
    }
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct StoredData {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    data: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    data_text: Option<String>,
}

impl StoredData {
    fn encode(data: Option<&str>) -> StoredData {
        let Some(text) = data else {
            return StoredData::default();
        };
        match serde_json::from_str::<Value>(text) {
            Ok(value) if !value.is_null() => StoredData {
                data: Some(value),
                data_text: None,
            },
            _ => StoredData {
                data: None,
                data_text: Some(text.to_owned()),
            },
        }
    }

    fn decode_event(
        mut self,
        blobs: Option<&TakeBlobs>,
        withheld: &mut Option<Withheld>,
    ) -> anyhow::Result<Option<String>> {
        if let Some(v) = &mut self.data {
            if withheld.is_none() {
                *withheld = crate::redact::body::withheld_block(v);
            }
            if let Some(blobs) = blobs {
                let mut refs = BTreeSet::new();
                super::blobs::references(v, &mut refs);
                refs.iter().try_for_each(|r| blobs.verify(r).map(drop))?;
                crate::redact::body::to_wire(v, blobs)?;
            }
        }
        self.decode()
    }

    fn decode(self) -> anyhow::Result<Option<String>> {
        Ok(match (self.data, self.data_text) {
            (Some(value), None) => Some(serde_json::to_string(&value)?),
            (None, Some(text)) => Some(text),
            (None, None) => None,
            (Some(_), Some(_)) => bail!("record has both data and data_text"),
        })
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Outcome {
    Complete,
    UpstreamError,
    ClientClosed,
}

impl From<StreamOutcome> for Outcome {
    fn from(o: StreamOutcome) -> Outcome {
        match o {
            StreamOutcome::Complete => Outcome::Complete,
            StreamOutcome::UpstreamError => Outcome::UpstreamError,
            StreamOutcome::ClientClosed => Outcome::ClientClosed,
        }
    }
}

impl From<Outcome> for StreamOutcome {
    fn from(o: Outcome) -> StreamOutcome {
        match o {
            Outcome::Complete => StreamOutcome::Complete,
            Outcome::UpstreamError => StreamOutcome::UpstreamError,
            Outcome::ClientClosed => StreamOutcome::ClientClosed,
        }
    }
}

fn to_millis(d: Duration) -> u64 {
    u64::try_from(d.as_millis()).unwrap_or(u64::MAX)
}

/// The take store the `retake` binary uses. Every writer it creates redacts with
/// `policy` (ADR 0005).
#[derive(Debug, Clone)]
pub struct JsonlTakeStore {
    policy: Arc<Policy>,
    takes_dir: Option<TakesDir>,
}

impl Default for JsonlTakeStore {
    fn default() -> JsonlTakeStore {
        JsonlTakeStore::new(Arc::new(Policy::builtin()))
    }
}

impl JsonlTakeStore {
    pub fn new(policy: Arc<Policy>) -> JsonlTakeStore {
        JsonlTakeStore {
            policy,
            takes_dir: None,
        }
    }

    /// Blobs go to `<takes_dir>/_blobs` (ADR 0009 item 4), and the resources of
    /// recordings that do not become takes to `<takes_dir>/_resource.take` (ADR 0002
    /// item 8). Every take must be in `takes_dir`, reached through no linked directory
    /// (ADR 0003 item 10).
    pub fn with_takes_dir(mut self, takes_dir: &Path) -> JsonlTakeStore {
        self.takes_dir = Some(TakesDir::new(takes_dir));
        self
    }

    fn blob_dir(&self, take: &Path) -> BlobDir {
        self.takes_dir.as_ref().map_or_else(
            || BlobDir::near(take),
            |dir| BlobDir::of_takes_dir(dir.path()),
        )
    }

    fn files(&self, take: &Path) -> TakesDir {
        self.takes_dir
            .clone()
            .unwrap_or_else(|| TakesDir::holding(take))
    }
}

impl TakeStore for JsonlTakeStore {
    fn create(&self, path: &Path, header: &TakeHeader) -> anyhow::Result<Box<dyn TakeWriter>> {
        Ok(Box::new(self.open(path, header)?))
    }

    fn load(&self, path: &Path) -> anyhow::Result<Take> {
        let file = self.files(path).open(path).context("cannot open")?;
        let mut reader = BufReader::new(file);
        if reader.fill_buf()?.starts_with(&ZSTD_MAGIC) {
            bail!("compressed takes (ADR 0001 item 6) are not supported yet");
        }
        parse(reader, Some(&TakeBlobs::new(&self.blob_dir(path))))
    }

    fn complete(&self, partial: &Path, footer: &TakeFooter) -> anyhow::Result<()> {
        let files = self.files(partial);
        let bytes = files
            .read(partial)
            .with_context(|| format!("cannot read {}", crate::escape::path(partial)))?;
        if bytes.starts_with(&ZSTD_MAGIC) {
            bail!("compressed takes (ADR 0001 item 6) are not supported yet");
        }
        let end = bytes.iter().rposition(|b| *b == b'\n').map_or(0, |i| i + 1);
        let mut lines: Vec<(&[u8], Record)> = Vec::new();
        for (n, line) in bytes[..end].split_inclusive(|b| *b == b'\n').enumerate() {
            if line.trim_ascii().is_empty() {
                continue;
            }
            let record: Record = serde_json::from_slice(line.trim_ascii())
                .with_context(|| format!("{}: line {}", crate::escape::path(partial), n + 1))?;
            match &record {
                Record::Footer { .. } => return Ok(()),
                Record::Header {
                    refused: Some(why), ..
                } => bail!(
                    "{} is the recording of a run that refused it ({}); a refused \
                     recording can never be finalized: re-record it, or remove it with \
                     `retake clean`",
                    crate::escape::path(partial),
                    crate::escape::line(why)
                ),
                Record::Header {
                    allow_unscanned, ..
                } if !allow_unscanned.is_empty() => bail!(
                    "{} was recorded with --allow-unscanned; the list of parts stored \
                     unscanned was lost with the run, so it cannot be completed",
                    crate::escape::path(partial)
                ),
                _ => {}
            }
            lines.push((line, record));
        }
        let answered: BTreeSet<usize> = lines
            .iter()
            .filter_map(|(_, r)| match r {
                Record::Response { exchange, .. } => Some(*exchange),
                _ => None,
            })
            .collect();
        let mut out = Vec::with_capacity(end + 64);
        for (line, record) in &lines {
            match record {
                Record::Request { exchange, .. } if !answered.contains(exchange) => {}
                _ => out.extend_from_slice(line),
            }
        }
        let record = Record::Footer {
            run_exit: footer.run_exit.map(stored_run_exit),
            outcome: footer.outcome.map(Into::into),
            unscanned: Vec::new(),
            kept_errors: stored_kept_errors(footer),
        };
        check_schema(&record)?;
        out.extend_from_slice(&serde_json::to_vec(&record)?);
        out.push(b'\n');
        parse(
            out.as_slice(),
            Some(&TakeBlobs::new(&self.blob_dir(partial))),
        )
        .with_context(|| format!("cannot complete {}", crate::escape::path(partial)))?;
        let findings = crate::redact::scan::scan(&self.policy.patterns, out.as_slice())?;
        if !findings.is_empty() {
            files
                .remove_file(partial)
                .with_context(|| format!("cannot remove {}", crate::escape::path(partial)))?;
            bail!(
                "the final secret scan found {} match(es) the redaction missed ({}) in {}; \
                 it was deleted",
                findings.len(),
                crate::redact::scan::describe(&findings),
                crate::escape::path(partial)
            );
        }
        replace_through(&files, partial, crate::leftovers::COMPLETING_SUFFIX, &out)
    }
}

impl JsonlTakeStore {
    fn open(&self, path: &Path, header: &TakeHeader) -> anyhow::Result<JsonlTakeWriter> {
        let partial = with_suffix(path, ".partial");
        let files = self.files(path);
        files
            .replaceable(path)
            .context("cannot replace the take there")?;
        let file = files
            .create(&partial)
            .with_context(|| format!("cannot create {}", crate::escape::path(&partial)))?;
        let mut writer = JsonlTakeWriter {
            path: path.to_owned(),
            partial,
            out: BufWriter::new(file),
            next_exchange: 0,
            open_streams: BTreeSet::new(),
            policy: Arc::clone(&self.policy),
            placeholders: Arc::new(Mutex::new(Placeholders::default())),
            unscanned: Vec::new(),
            blobs: self.blob_dir(path),
            files,
            resource_take: self
                .takes_dir
                .as_ref()
                .map(|dir| dir.path().join(crate::resource::RESOURCE_TAKE)),
            test_id: header
                .test_id
                .clone()
                .unwrap_or_else(|| MAIN_TEST_ID.to_owned()),
            resources: Vec::new(),
            write_error: None,
            #[cfg(test)]
            lines_until_failure: None,
        };
        let allow = self
            .policy
            .allow_unscanned
            .iter()
            .map(|r| r.as_str().to_owned());
        writer.write_line(&header_record(header, allow.collect())?)?;
        writer.out.flush()?;
        Ok(writer)
    }
}

/// An open `<path>.partial` being appended to (ADR 0003 items 1–2).
#[derive(Debug)]
pub struct JsonlTakeWriter {
    path: PathBuf,
    partial: PathBuf,
    out: BufWriter<File>,
    next_exchange: usize,
    open_streams: BTreeSet<usize>,
    policy: Arc<Policy>,
    placeholders: Arc<Mutex<Placeholders>>,
    unscanned: Vec<StoredUnscanned>,
    blobs: BlobDir,
    files: TakesDir,
    resource_take: Option<PathBuf>,
    test_id: String,
    resources: Vec<ResourceRecord>,
    write_error: Option<String>,
    #[cfg(test)]
    lines_until_failure: Option<usize>,
}

impl JsonlTakeWriter {
    fn write_line(&mut self, record: &Record) -> anyhow::Result<()> {
        let line = record_line(record)?;
        #[cfg(test)]
        if let Some(n) = &mut self.lines_until_failure {
            anyhow::ensure!(*n > 0, "injected write failure");
            *n -= 1;
        }
        self.out.write_all(&line)?;
        Ok(())
    }

    fn placeholders(&self) -> std::sync::MutexGuard<'_, Placeholders> {
        self.placeholders.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn store_unscanned(
        &mut self,
        exchange: usize,
        parts: Vec<UnscannedPart>,
    ) -> anyhow::Result<()> {
        for p in parts {
            self.blobs.write(&p.blob, &p.data)?;
            self.unscanned.push(StoredUnscanned {
                exchange,
                record: p.record.to_owned(),
                pointer: p.pointer,
                media_type: p.blob.media_type.clone(),
                bytes: p.blob.bytes,
                blob: Some(p.blob.hash),
            });
        }
        Ok(())
    }

    fn request_record(&mut self, index: usize, request: &Request) -> anyhow::Result<Record> {
        let mut parts = Vec::new();
        let stored = {
            let policy = Arc::clone(&self.policy);
            let mut ph = self.placeholders();
            policy.request(request, &policy.allow_unscanned, &mut ph, &mut parts)
        };
        self.store_unscanned(index, parts)?;
        Ok(Record::Request {
            exchange: index,
            provider: request.provider.prefix().to_owned(),
            method: request.method.clone(),
            path: stored.path,
            query: stored.query,
            headers: stored.headers,
            body: StoredBody::from_form(stored.body),
        })
    }

    fn stash_resources(&self) -> anyhow::Result<()> {
        let Some(file) = &self.resource_take else {
            return Ok(());
        };
        let dir = file.parent().unwrap_or(Path::new(""));
        let take = crate::resource::label(&self.path, dir);
        let records: Vec<ResourceRecord> = crate::resource::net(&self.resources)
            .into_iter()
            .map(|mut r| {
                r.take = Some(take.clone());
                r.test_id = Some(self.test_id.clone());
                r
            })
            .collect();
        crate::resource::stash(file, &records)
            .map(|_| ())
            .with_context(|| format!("cannot save its resources to {}", crate::escape::path(file)))
    }

    fn response_headers(&self, headers: &Headers) -> Headers {
        let policy = Arc::clone(&self.policy);
        policy.headers(headers, &mut self.placeholders())
    }

    fn completed(&self, exchange: ExchangeId) -> anyhow::Result<()> {
        anyhow::ensure!(
            exchange.0 < self.next_exchange && !self.open_streams.contains(&exchange.0),
            "exchange {} is not a completed exchange",
            exchange.0
        );
        Ok(())
    }

    fn open_stream(&self, stream: StreamId) -> anyhow::Result<usize> {
        anyhow::ensure!(
            self.open_streams.contains(&stream.0),
            "stream {} is not open",
            stream.0
        );
        Ok(stream.0)
    }
}

impl JsonlTakeWriter {
    fn append_now(&mut self, exchange: &Exchange, body: &Bytes) -> anyhow::Result<ExchangeId> {
        let index = self.next_exchange;
        let Exchange { request, response } = exchange;
        let request_record = self.request_record(index, request)?;
        let mut parts = Vec::new();
        let form = {
            let policy = Arc::clone(&self.policy);
            let mut ph = self.placeholders();
            policy.response_body(body, &response.headers, &mut ph, &mut parts)
        };
        self.store_unscanned(index, parts)?;
        let response_record = Record::Response {
            exchange: index,
            status: response.status,
            headers: self.response_headers(&response.headers),
            stream: false,
            body: StoredBody::from_form(form),
        };
        self.write_line(&request_record)?;
        self.write_line(&response_record)?;
        self.out.flush()?;
        self.next_exchange += 1;
        Ok(ExchangeId(index))
    }

    fn begin_stream_now(
        &mut self,
        request: &Request,
        status: u16,
        headers: &Headers,
    ) -> anyhow::Result<StreamId> {
        let index = self.next_exchange;
        let request_record = self.request_record(index, request)?;
        let response_record = Record::Response {
            exchange: index,
            status,
            headers: self.response_headers(headers),
            stream: true,
            body: StoredBody::default(),
        };
        self.write_line(&request_record)?;
        self.write_line(&response_record)?;
        self.out.flush()?;
        self.next_exchange += 1;
        self.open_streams.insert(index);
        Ok(StreamId(index))
    }

    fn append_event_now(&mut self, exchange: usize, event: &StreamEvent) -> anyhow::Result<()> {
        let mut data = StoredData::encode(event.data.as_deref());
        let mut parts = Vec::new();
        if let Some(v) = &mut data.data {
            crate::redact::body::event_blocks(v, &self.policy.allow_unscanned, &mut parts);
        }
        self.store_unscanned(exchange, parts)?;
        let (event_name, id) = {
            let policy = Arc::clone(&self.policy);
            let mut ph = self.placeholders();
            if let Some(v) = &mut data.data {
                ph.redact_json(&policy.patterns, v);
            }
            if let Some(t) = &mut data.data_text {
                *t = policy.text(t, &mut ph);
            }
            let name = event.event.as_ref().map(|e| policy.text(e, &mut ph));
            let id = event.id.as_ref().map(|i| policy.text(i, &mut ph));
            (name, id)
        };
        self.write_line(&Record::Event {
            exchange,
            offset_ms: to_millis(event.offset),
            event: event_name,
            id,
            data,
        })?;
        self.out.flush()?;
        Ok(())
    }

    fn end_stream_now(&mut self, exchange: usize, end: &StreamEnd) -> anyhow::Result<()> {
        self.write_line(&Record::StreamEnd {
            exchange,
            offset_ms: to_millis(end.offset),
            outcome: end.outcome.into(),
        })?;
        self.out.flush()?;
        self.open_streams.remove(&exchange);
        Ok(())
    }

    fn drop_exchange_now(&mut self, dropped: ExchangeId, retry: ExchangeId) -> anyhow::Result<()> {
        self.write_line(&Record::Dropped {
            exchange: dropped.0,
            retried_by: retry.0,
        })?;
        self.out.flush()?;
        Ok(())
    }

    fn resource_now(
        &mut self,
        exchange: ExchangeId,
        found: &Detected,
    ) -> anyhow::Result<Option<ResourceRecord>> {
        let id = {
            let policy = Arc::clone(&self.policy);
            policy.text(&found.id, &mut self.placeholders())
        };
        let record = ResourceRecord {
            exchange: Some(exchange.0),
            provider: found.provider.prefix().to_owned(),
            kind: found.kind.to_owned(),
            id,
            action: found.action,
            take: None,
            test_id: None,
        };
        self.write_line(&Record::Resource(record.clone()))?;
        self.out.flush()?;
        self.resources.push(record.clone());
        let dir = self.resource_take.as_deref().and_then(Path::parent);
        Ok(Some(ResourceRecord {
            take: Some(crate::resource::label(
                &self.path,
                dir.unwrap_or(Path::new("")),
            )),
            test_id: Some(self.test_id.clone()),
            ..record
        }))
    }
}

impl JsonlTakeWriter {
    fn poison_on_error<T>(
        &mut self,
        f: impl FnOnce(&mut Self) -> anyhow::Result<T>,
    ) -> anyhow::Result<T> {
        if let Some(e) = &self.write_error {
            bail!(
                "an earlier write to {} failed ({e}), so nothing more is recorded in it",
                crate::escape::path(&self.partial)
            );
        }
        f(self).inspect_err(|e| self.write_error = Some(format!("{e:#}")))
    }
}

impl TakeWriter for JsonlTakeWriter {
    fn append(&mut self, exchange: &Exchange) -> anyhow::Result<ExchangeId> {
        let Some(body) = exchange.response.body.full() else {
            bail!("streamed responses are recorded with begin_stream, not append");
        };
        self.poison_on_error(|w| w.append_now(exchange, body))
    }

    fn begin_stream(
        &mut self,
        request: &Request,
        status: u16,
        headers: &Headers,
    ) -> anyhow::Result<StreamId> {
        self.poison_on_error(|w| w.begin_stream_now(request, status, headers))
    }

    fn event_stage(&self) -> Box<dyn crate::stream::EventStage> {
        Box::new(crate::redact::window::RedactingStage::new(
            Arc::new(self.policy.patterns.clone()),
            Arc::clone(&self.placeholders),
        ))
    }

    fn append_event(&mut self, stream: StreamId, event: &StreamEvent) -> anyhow::Result<()> {
        let exchange = self.open_stream(stream)?;
        self.poison_on_error(|w| w.append_event_now(exchange, event))
    }

    fn end_stream(&mut self, stream: StreamId, end: &StreamEnd) -> anyhow::Result<()> {
        let exchange = self.open_stream(stream)?;
        self.poison_on_error(|w| w.end_stream_now(exchange, end))
    }

    fn drop_exchange(&mut self, dropped: ExchangeId, retry: ExchangeId) -> anyhow::Result<()> {
        self.completed(dropped)?;
        self.poison_on_error(|w| w.drop_exchange_now(dropped, retry))
    }

    fn resource(
        &mut self,
        exchange: ExchangeId,
        found: &Detected,
    ) -> anyhow::Result<Option<ResourceRecord>> {
        self.completed(exchange)?;
        self.poison_on_error(|w| w.resource_now(exchange, found))
    }

    fn write_error(&self) -> Option<String> {
        self.write_error.clone()
    }

    fn discard(self: Box<Self>) -> anyhow::Result<()> {
        if let Err(e) = self.stash_resources() {
            let left = match self.keep_marked(&format!("{e:#}")) {
                Ok(l) => l.describe(),
                Err(k) => format!("{k:#}"),
            };
            return Err(e.context(left));
        }
        let JsonlTakeWriter {
            partial,
            out,
            files,
            ..
        } = *self;
        drop(out);
        files
            .remove_file(&partial)
            .with_context(|| format!("cannot remove {}", crate::escape::path(&partial)))
    }

    fn keep(self: Box<Self>, reason: &str) -> anyhow::Result<Leftover> {
        let stashed = self.stash_resources();
        let leftover = self
            .keep_marked(reason)
            .context("its .partial could not be kept")?;
        stashed.map(|()| leftover)
    }

    fn exchanges(&self) -> usize {
        self.next_exchange
    }

    fn seal(mut self: Box<Self>, footer: &TakeFooter) -> anyhow::Result<Sealed> {
        let record = Record::Footer {
            run_exit: footer.run_exit.map(stored_run_exit),
            outcome: footer.outcome.map(Into::into),
            unscanned: std::mem::take(&mut self.unscanned),
            kept_errors: stored_kept_errors(footer),
        };
        let sealed = self.poison_on_error(|w| {
            w.write_line(&record)?;
            w.out.flush()?;
            w.out.get_ref().sync_all()?;
            w.final_scan()
        });
        let Some(findings) = sealed.ok() else {
            let e = self.write_error.clone().unwrap_or_default();
            let left = match self.keep(&format!("a write failed: {e}")) {
                Ok(l) => l.describe(),
                Err(k) => format!("{k:#}"),
            };
            bail!(
                "a write failed ({e}); the recording was refused and the previous take kept; {left}"
            );
        };
        if !findings.is_empty() {
            let stashed = self.stash_resources();
            let _ = self.files.remove_file(&self.partial);
            stashed?;
            bail!(
                "the final secret scan found {} match(es) the redaction missed ({}); the \
                 recording was discarded and the previous take kept",
                findings.len(),
                crate::redact::scan::describe(&findings)
            );
        }
        Ok(Sealed {
            partial: self.partial.clone(),
            path: self.path.clone(),
            takes_dir: self.files.clone(),
            resource_take: self.resource_take.clone(),
        })
    }
}

impl JsonlTakeWriter {
    fn keep_marked(mut self: Box<Self>, reason: &str) -> anyhow::Result<Leftover> {
        let flushed = self
            .out
            .flush()
            .and_then(|()| self.out.get_ref().sync_all());
        let reason = {
            let policy = Arc::clone(&self.policy);
            policy.text(reason, &mut self.placeholders())
        };
        let JsonlTakeWriter {
            partial,
            out,
            policy,
            files,
            ..
        } = *self;
        drop(out);
        if let Some(deleted) = mark_refused_or_remove(&files, &partial, flushed, &reason)? {
            return Ok(deleted);
        }
        let file = files
            .open(&partial)
            .with_context(|| format!("cannot reread {}", crate::escape::path(&partial)))?;
        let findings = crate::redact::scan::scan(&policy.patterns, BufReader::new(file))?;
        if findings.is_empty() {
            return Ok(Leftover::Kept(partial));
        }
        files
            .remove_file(&partial)
            .with_context(|| format!("cannot remove {}", crate::escape::path(&partial)))?;
        Ok(Leftover::Deleted(format!(
            "the final secret scan found {} match(es) the redaction missed ({}), so it was \
             deleted",
            findings.len(),
            crate::redact::scan::describe(&findings)
        )))
    }

    fn final_scan(&self) -> anyhow::Result<Vec<crate::redact::scan::Finding>> {
        let file = self
            .files
            .open(&self.partial)
            .with_context(|| format!("cannot reread {}", crate::escape::path(&self.partial)))?;
        crate::redact::scan::scan(&self.policy.patterns, BufReader::new(file))
    }
}

fn header_record(header: &TakeHeader, allow_unscanned: Vec<String>) -> anyhow::Result<Record> {
    Ok(Record::Header {
        format: FORMAT_VERSION,
        test_id: header
            .test_id
            .clone()
            .unwrap_or_else(|| MAIN_TEST_ID.to_owned()),
        recorded_at: format_time(header.recorded_at)?,
        retake_version: header.retake_version.clone(),
        allow_unscanned,
        refused: None,
    })
}

/// The header record of `header` as a line, for files written outside a
/// [`JsonlTakeWriter`] (`_resource.take`).
pub fn header_line(header: &TakeHeader) -> anyhow::Result<Vec<u8>> {
    record_line(&header_record(header, Vec::new())?)
}

/// A `resource` record as a line.
pub fn resource_line(record: &ResourceRecord) -> anyhow::Result<Vec<u8>> {
    record_line(&Record::Resource(record.clone()))
}

fn record_line(record: &Record) -> anyhow::Result<Vec<u8>> {
    if let Record::Resource(r) = record {
        r.check()?;
    }
    let mut line = serde_json::to_vec(record)?;
    check_schema(record)?;
    line.push(b'\n');
    Ok(line)
}

fn check_schema(record: &Record) -> anyhow::Result<()> {
    match crate::schema::take_record(FORMAT_VERSION) {
        Some(v) => crate::schema::debug_check(v, "take record", record),
        None => Ok(()),
    }
}

fn mark_refused(files: &TakesDir, partial: &Path, reason: &str) -> anyhow::Result<()> {
    let mut bytes = files
        .read(partial)
        .with_context(|| format!("cannot reread {}", crate::escape::path(partial)))?;
    bytes.truncate(without_footer(&bytes));
    let end = bytes
        .iter()
        .position(|b| *b == b'\n')
        .map_or(bytes.len(), |i| i + 1);
    let mut header: Record = serde_json::from_slice(bytes[..end].trim_ascii())
        .with_context(|| format!("{}: line 1", crate::escape::path(partial)))?;
    let Record::Header { refused, .. } = &mut header else {
        bail!("{}: line 1 is not a header", crate::escape::path(partial));
    };
    *refused = Some(reason.to_owned());
    let mut out = record_line(&header)?;
    out.extend_from_slice(&bytes[end..]);
    replace_through(files, partial, crate::leftovers::REFUSING_SUFFIX, &out)
}

/// The length of `bytes` without its last line if that line is a footer record, which a
/// seal that failed after writing it leaves behind (ADR 0003 item 4: a refused `.partial`
/// is kept without a footer).
fn without_footer(bytes: &[u8]) -> usize {
    let body = bytes.strip_suffix(b"\n").unwrap_or(bytes);
    let start = body.iter().rposition(|b| *b == b'\n').map_or(0, |i| i + 1);
    match serde_json::from_slice(body[start..].trim_ascii()) {
        Ok(Record::Footer { .. }) if start > 0 => start,
        _ => bytes.len(),
    }
}

fn mark_refused_or_remove(
    files: &TakesDir,
    partial: &Path,
    flushed: std::io::Result<()>,
    reason: &str,
) -> anyhow::Result<Option<Leftover>> {
    let Err(e) = flushed
        .map_err(anyhow::Error::from)
        .and_then(|()| mark_refused(files, partial, reason))
    else {
        return Ok(None);
    };
    files
        .remove_file(partial)
        .with_context(|| format!("cannot remove {}", crate::escape::path(partial)))?;
    Ok(Some(Leftover::Deleted(format!(
        "it could not be marked as refused ({e:#}), so it was deleted"
    ))))
}

fn replace_through(
    files: &TakesDir,
    path: &Path,
    suffix: &str,
    bytes: &[u8],
) -> anyhow::Result<()> {
    let tmp = with_suffix(path, suffix);
    files.replace(path, &tmp, bytes).with_context(|| {
        format!(
            "cannot replace {} through {}",
            crate::escape::path(path),
            crate::escape::path(&tmp)
        )
    })
}

/// Why the recording at `partial` (a `.partial` file of `files`) was refused, if its header says it
/// was (decision D4). Reads the first line only.
pub fn refused(files: &TakesDir, partial: &Path) -> anyhow::Result<Option<String>> {
    let mut line = Vec::new();
    BufReader::new(files.open(partial)?).read_until(b'\n', &mut line)?;
    match serde_json::from_slice(line.trim_ascii())? {
        Record::Header { refused, .. } => Ok(refused),
        _ => bail!("line 1 is not a header"),
    }
}

fn with_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut s = OsString::from(path.as_os_str());
    s.push(suffix);
    PathBuf::from(s)
}

/// Parses a whole take held in memory, as [`TakeStore::load`] does for a file (used by
/// `retake check` and `retake ls`, which read the bytes once for several checks).
///
/// With `blobs`, every blob the take refers to is checked (ADR 0009 item 5) and response
/// bodies come back in wire form; without, blobs are not read and bodies stay as stored.
pub fn parse_bytes(bytes: &[u8], blobs: Option<&BlobDir>) -> anyhow::Result<Take> {
    if is_compressed(bytes) {
        bail!("compressed takes (ADR 0001 item 6) are not supported yet");
    }
    parse(bytes, blobs.map(TakeBlobs::new).as_ref())
}

/// Whether `bytes` start with the zstd magic number (ADR 0001 item 6).
pub fn is_compressed(bytes: &[u8]) -> bool {
    bytes.starts_with(&ZSTD_MAGIC)
}

fn parse(mut reader: impl BufRead, blobs: Option<&TakeBlobs>) -> anyhow::Result<Take> {
    let mut header = None;
    let mut requests: BTreeMap<usize, Request> = BTreeMap::new();
    let mut responses: BTreeMap<usize, PendingResponse> = BTreeMap::new();
    let mut dropped: BTreeMap<usize, usize> = BTreeMap::new();
    let mut resources = Vec::new();
    let mut footer = None;
    let mut refused = None;
    let mut allow_unscanned = Vec::new();
    let mut format = FORMAT_VERSION;

    let mut line = Vec::new();
    let mut number = 0;
    loop {
        line.clear();
        if reader.read_until(b'\n', &mut line)? == 0 {
            break;
        }
        number += 1;
        let complete = line.last() == Some(&b'\n');
        let text = line.trim_ascii();
        if text.is_empty() {
            continue;
        }
        if footer.is_some() {
            bail!("line {number}: records after the footer");
        }
        if header.is_none() {
            format = header_format(text).with_context(|| format!("line {number}"))?;
        }
        let record: Record = match serde_json::from_slice(text) {
            Ok(r) => r,
            Err(e) => match super::format::unknown_record_type(text) {
                Some(refusal) => bail!("line {number}: {refusal}"),
                None if !complete => break,
                None => bail!("line {number}: {e}"),
            },
        };
        match record {
            Record::Header {
                format: _,
                test_id,
                recorded_at,
                retake_version,
                allow_unscanned: allowed,
                refused: why,
            } => {
                refused = why;
                allow_unscanned = allowed
                    .iter()
                    .map(|r| MediaRange::parse(r))
                    .collect::<anyhow::Result<_>>()
                    .with_context(|| format!("line {number}: allow_unscanned"))?;
                if number != 1 {
                    bail!("line {number}: header record must be the first line");
                }
                header = Some(TakeHeader {
                    recorded_at: parse_time(&recorded_at)
                        .with_context(|| format!("line {number}: recorded_at"))?,
                    test_id: (test_id != MAIN_TEST_ID).then_some(test_id),
                    retake_version,
                });
            }
            Record::Request {
                exchange,
                provider,
                method,
                path,
                query,
                headers,
                body,
            } => {
                verify_blobs(&body, blobs).with_context(|| format!("line {number}"))?;
                let provider = Provider::from_prefix(&provider)
                    .with_context(|| format!("line {number}: unknown provider {provider:?}"))?;
                let request = Request {
                    provider,
                    method,
                    path,
                    query,
                    headers,
                    body: body
                        .decode_request()
                        .with_context(|| format!("line {number}"))?,
                };
                if requests.insert(exchange, request).is_some() {
                    bail!("line {number}: duplicate request for exchange {exchange}");
                }
            }
            Record::Response {
                exchange,
                status,
                headers,
                stream,
                body,
            } => {
                verify_blobs(&body, blobs).with_context(|| format!("line {number}"))?;
                let body = body
                    .decode(blobs)
                    .with_context(|| format!("line {number}"))?;
                let body = match (stream, body) {
                    (true, Decoded::Bytes(b)) if b.is_empty() => PendingBody::Stream {
                        events: Vec::new(),
                        end: None,
                        withheld: None,
                    },
                    (true, _) => bail!("line {number}: streamed response with a body"),
                    (false, Decoded::Bytes(b)) => PendingBody::Full(b),
                    (false, Decoded::Withheld(w)) => PendingBody::Withheld(w),
                };
                let response = PendingResponse {
                    status,
                    headers,
                    body,
                };
                if responses.insert(exchange, response).is_some() {
                    bail!("line {number}: duplicate response for exchange {exchange}");
                }
            }
            Record::Event {
                exchange,
                offset_ms,
                event,
                id,
                data,
            } => {
                let (events, _, withheld) = open_stream(&mut responses, exchange)
                    .with_context(|| format!("line {number}: event"))?;
                let data = data
                    .decode_event(blobs, withheld)
                    .with_context(|| format!("line {number}"))?;
                events.push(StreamEvent {
                    offset: Duration::from_millis(offset_ms),
                    event,
                    id,
                    data,
                });
            }
            Record::StreamEnd {
                exchange,
                offset_ms,
                outcome,
            } => {
                let (_, end, _) = open_stream(&mut responses, exchange)
                    .with_context(|| format!("line {number}: stream_end"))?;
                *end = Some(StreamEnd {
                    offset: Duration::from_millis(offset_ms),
                    outcome: outcome.into(),
                });
            }
            Record::Dropped {
                exchange,
                retried_by,
            } => {
                anyhow::ensure!(
                    responses.contains_key(&exchange),
                    "line {number}: dropped exchange {exchange} has no response before it"
                );
                anyhow::ensure!(
                    dropped.insert(exchange, retried_by).is_none(),
                    "line {number}: exchange {exchange} dropped twice"
                );
            }
            Record::Resource(r) => {
                r.check().with_context(|| format!("line {number}"))?;
                match (r.action, r.exchange, &r.take) {
                    (Action::Reaped, _, _) | (_, Some(_), Some(_)) => {}
                    (_, Some(exchange), None) => anyhow::ensure!(
                        responses.contains_key(&exchange),
                        "line {number}: resource record names exchange {exchange}, which \
                         has no response before it"
                    ),
                    (_, None, _) => bail!("line {number}: resource record without an exchange"),
                }
                resources.push(r);
            }
            Record::Footer {
                run_exit,
                outcome,
                unscanned: _,
                kept_errors,
            } => {
                footer = Some(TakeFooter {
                    run_exit: run_exit.map(|r| r.map_or(RunExit::Unfinished, RunExit::Code)),
                    outcome: outcome.map(Into::into),
                    kept_errors: kept_errors.into_iter().map(ExchangeId).collect(),
                })
            }
        }
        if header.is_none() {
            bail!("line 1 is not a header record");
        }
    }

    let header = header.context("take is empty (no header record)")?;
    let mut exchanges = Vec::with_capacity(requests.len());
    let mut unfinished_streams = 0;
    let dropped_exchanges = dropped.len();
    let last = requests.keys().next_back().copied();
    for (index, request) in requests {
        if dropped.contains_key(&index) {
            responses.remove(&index);
            continue;
        }
        match responses.remove(&index) {
            Some(PendingResponse {
                status,
                headers,
                body,
            }) => {
                let body = match body {
                    PendingBody::Full(bytes) => ResponseBody::Full(bytes),
                    PendingBody::Withheld(w) => ResponseBody::Withheld(w),
                    PendingBody::Stream {
                        end: Some(_),
                        withheld: Some(w),
                        ..
                    } => ResponseBody::Withheld(w),
                    PendingBody::Stream {
                        events,
                        end: Some(end),
                        withheld: None,
                    } => ResponseBody::Stream(RecordedStream { events, end }),
                    PendingBody::Stream { end: None, .. } => {
                        unfinished_streams += 1;
                        continue;
                    }
                };
                let response = Response {
                    status,
                    headers,
                    body,
                };
                exchanges.push(Exchange { request, response });
            }
            None if footer.is_none() && Some(index) == last => {}
            None => bail!("exchange {index} has a request but no response"),
        }
    }
    if let Some(index) = responses.keys().next() {
        bail!("exchange {index} has a response but no request");
    }
    Ok(Take {
        header,
        format,
        allow_unscanned,
        exchanges,
        footer,
        refused,
        unfinished_streams,
        dropped_exchanges,
        resources,
    })
}

fn verify_blobs(body: &StoredBody, blobs: Option<&TakeBlobs>) -> anyhow::Result<()> {
    let Some(blobs) = blobs else {
        return Ok(());
    };
    let mut refs = BTreeSet::new();
    body.blobs(&mut refs);
    refs.iter().try_for_each(|r| blobs.verify(r).map(drop))
}

fn header_format(line: &[u8]) -> anyhow::Result<u32> {
    let Ok(Value::Object(header)) = serde_json::from_slice::<Value>(line) else {
        return Ok(FORMAT_VERSION);
    };
    if header.get("type").and_then(Value::as_str) != Some("header") {
        return Ok(FORMAT_VERSION);
    }
    let Some(format) = header.get("format").and_then(Value::as_u64) else {
        return Ok(FORMAT_VERSION);
    };
    let format = u32::try_from(format).unwrap_or(u32::MAX);
    let by = header.get("retake_version").and_then(Value::as_str);
    match super::format::readable(format, by)? {
        super::format::Readable::Current => Ok(format),
        super::format::Readable::Previous(previous) => Ok(previous),
    }
}

struct PendingResponse {
    status: u16,
    headers: Headers,
    body: PendingBody,
}

enum PendingBody {
    Full(Bytes),
    Withheld(Withheld),
    Stream {
        events: Vec<StreamEvent>,
        end: Option<StreamEnd>,
        withheld: Option<Withheld>,
    },
}

/// The events, end slot and withheld part of a stream that is still open.
type OpenStream<'a> = (
    &'a mut Vec<StreamEvent>,
    &'a mut Option<StreamEnd>,
    &'a mut Option<Withheld>,
);

fn open_stream(
    responses: &mut BTreeMap<usize, PendingResponse>,
    exchange: usize,
) -> anyhow::Result<OpenStream<'_>> {
    match responses.get_mut(&exchange).map(|r| &mut r.body) {
        Some(PendingBody::Stream {
            events,
            end,
            withheld,
        }) if end.is_none() => Ok((events, end, withheld)),
        Some(PendingBody::Stream { .. }) => bail!("exchange {exchange}'s stream already ended"),
        Some(PendingBody::Full(_) | PendingBody::Withheld(_)) => {
            bail!("exchange {exchange} is not streamed")
        }
        None => bail!("exchange {exchange} has no response record before it"),
    }
}

/// `2026-12-04T10:00:00.123Z` (UTC, millisecond precision).
pub fn format_time(t: SystemTime) -> anyhow::Result<String> {
    let since = t.duration_since(UNIX_EPOCH).context("time before 1970")?;
    let secs = since.as_secs() as i64;
    let (days, rem) = (secs.div_euclid(86_400), secs.rem_euclid(86_400));
    let (y, m, d) = civil_from_days(days);
    Ok(format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}.{:03}Z",
        rem / 3600,
        rem % 3600 / 60,
        rem % 60,
        since.subsec_millis()
    ))
}

fn parse_time(s: &str) -> anyhow::Result<SystemTime> {
    let bad = || anyhow::anyhow!("expected YYYY-MM-DDTHH:MM:SS[.mmm]Z, got {s:?}");
    let s = s.strip_suffix('Z').ok_or_else(bad)?;
    let (date, time) = s.split_once('T').ok_or_else(bad)?;
    let (time, millis) = match time.split_once('.') {
        Some((t, ms)) if ms.len() == 3 => (t, ms.parse::<u64>().map_err(|_| bad())?),
        Some(_) => return Err(bad()),
        None => (time, 0),
    };
    let num = |part: Option<&str>| -> anyhow::Result<i64> {
        part.ok_or_else(bad)?.parse::<i64>().map_err(|_| bad())
    };
    let mut d = date.split('-');
    let (y, mo, da) = (num(d.next())?, num(d.next())?, num(d.next())?);
    let mut t = time.split(':');
    let (h, mi, se) = (num(t.next())?, num(t.next())?, num(t.next())?);
    if !(1..=12).contains(&mo) || !(1..=31).contains(&da) || h > 23 || mi > 59 || se > 60 {
        return Err(bad());
    }
    let secs = days_from_civil(y, mo as u32, da as u32)
        .and_then(|days| days.checked_mul(86_400))
        .and_then(|s| s.checked_add(h * 3600 + mi * 60 + se))
        .and_then(|s| u64::try_from(s).ok())
        .ok_or_else(bad)?;
    UNIX_EPOCH
        .checked_add(Duration::from_secs(secs))
        .and_then(|t| t.checked_add(Duration::from_millis(millis)))
        .ok_or_else(bad)
}

fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let y = yoe + era * 400 + i64::from(m <= 2);
    (y, m, d)
}

fn days_from_civil(y: i64, m: u32, d: u32) -> Option<i64> {
    let y = if m <= 2 { y.checked_sub(1)? } else { y };
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let m = i64::from(m);
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + i64::from(d) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era.checked_mul(146_097)?.checked_add(doe - 719_468)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn exchange(n: u32) -> Exchange {
        Exchange {
            request: Request {
                provider: Provider::Anthropic,
                method: "POST".into(),
                path: "/v1/messages".into(),
                query: None,
                headers: vec![("content-type".into(), "application/json".into())],
                body: Bytes::from(format!(
                    r#"{{"model":"m","max_tokens":12345678901234567890123,"temperature":0.10,"messages":[{{"role":"user","content":"turn {n}"}}]}}"#
                )),
            },
            response: Response {
                status: 200,
                headers: vec![("request-id".into(), format!("req_{n}"))],
                body: ResponseBody::Full(Bytes::from(format!(
                    r#"{{"id":"msg_{n}","content":[]}}"#
                ))),
            },
        }
    }

    fn header(at: SystemTime) -> TakeHeader {
        TakeHeader {
            recorded_at: at,
            test_id: None,
            retake_version: None,
        }
    }

    fn json(bytes: &[u8]) -> Value {
        serde_json::from_slice(bytes).unwrap()
    }

    #[test]
    fn round_trips_exchanges_and_header() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("_main.take");
        let at = UNIX_EPOCH + Duration::from_millis(1_796_385_600_123);
        let store = JsonlTakeStore::default();

        let mut w = store.create(&path, &header(at)).unwrap();
        w.append(&exchange(0)).unwrap();
        w.append(&exchange(1)).unwrap();
        w.finish(&TakeFooter::run_exit(3)).unwrap();

        assert!(!with_suffix(&path, ".partial").exists());
        let take = store.load(&path).unwrap();
        assert_eq!(take.header.recorded_at, at);
        assert_eq!(take.header.test_id, None);
        assert_eq!(take.footer, Some(TakeFooter::run_exit(3)));
        assert_eq!(take.exchanges.len(), 2);
        for (i, got) in take.exchanges.iter().enumerate() {
            let want = exchange(i as u32);
            assert_eq!(got.request.headers, want.request.headers);
            assert_eq!(got.response.headers, want.response.headers);
            assert_eq!(json(&got.request.body), json(&want.request.body));
            assert_eq!(
                json(got.response.body.full().unwrap()),
                json(want.response.body.full().unwrap())
            );
        }
    }

    #[test]
    fn preserves_number_text() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("_main.take");
        let mut w = JsonlTakeStore::default()
            .create(&path, &header(SystemTime::now()))
            .unwrap();
        w.append(&exchange(0)).unwrap();
        w.finish(&TakeFooter::run_exit(0)).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("12345678901234567890123"), "{text}");
        assert!(text.contains("0.10"), "{text}");
        assert_eq!(text.lines().count(), 4, "header, request, response, footer");
    }

    #[test]
    fn appends_as_it_goes_and_keeps_old_take_until_finish() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("_main.take");
        std::fs::write(&path, "old").unwrap();
        let mut w = JsonlTakeStore::default()
            .create(&path, &header(SystemTime::now()))
            .unwrap();
        w.append(&exchange(0)).unwrap();
        let partial = std::fs::read_to_string(with_suffix(&path, ".partial")).unwrap();
        assert_eq!(
            partial.lines().count(),
            3,
            "header + request + response on disk"
        );
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "old");
        w.finish(&TakeFooter::run_exit(0)).unwrap();
        assert_ne!(std::fs::read_to_string(&path).unwrap(), "old");
    }

    #[test]
    fn the_header_round_trips_its_retake_version() {
        let dir = tempfile::tempdir().unwrap();
        for version in [Some("0.0.1".to_owned()), None] {
            let path = dir.path().join("t.take");
            let header = TakeHeader {
                retake_version: version.clone(),
                ..header(UNIX_EPOCH)
            };
            let w = JsonlTakeStore::default().create(&path, &header).unwrap();
            w.finish(&TakeFooter::default()).unwrap();
            let take = JsonlTakeStore::default().load(&path).unwrap();
            assert_eq!(take.header.retake_version, version);
        }
    }

    #[test]
    fn per_test_takes_carry_their_outcome_and_test_id() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("t.take");
        let id = "test_refund.py::test_partial[full]";
        let header = TakeHeader {
            recorded_at: UNIX_EPOCH + Duration::from_secs(1),
            test_id: Some(id.to_owned()),
            retake_version: None,
        };
        let mut w = JsonlTakeStore::default().create(&path, &header).unwrap();
        assert_eq!(w.exchanges(), 0);
        w.append(&exchange(0)).unwrap();
        assert_eq!(w.exchanges(), 1);
        w.finish(&TakeFooter::outcome(TestOutcome::Failed)).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        let last: Value = serde_json::from_str(text.lines().last().unwrap()).unwrap();
        assert_eq!(
            last,
            serde_json::json!({"type": "footer", "outcome": "failed"})
        );
        let take = JsonlTakeStore::default().load(&path).unwrap();
        assert_eq!(take.header.test_id.as_deref(), Some(id));
        assert!(!take.header.is_shared());
        assert_eq!(take.footer, Some(TakeFooter::outcome(TestOutcome::Failed)));

        let session = TakeHeader {
            recorded_at: UNIX_EPOCH,
            test_id: Some(crate::take::SESSION_TEST_ID.to_owned()),
            retake_version: None,
        };
        assert!(session.is_shared());
        assert!(header_record(&header, Vec::new()).is_ok());
    }

    #[test]
    fn footer_is_last_line_and_marks_completion() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("_main.take");
        let mut w = JsonlTakeStore::default()
            .create(&path, &header(SystemTime::now()))
            .unwrap();
        w.append(&exchange(0)).unwrap();
        w.finish(&TakeFooter::run_exit(5)).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        let last: Value = serde_json::from_str(text.lines().last().unwrap()).unwrap();
        assert_eq!(last, serde_json::json!({"type": "footer", "run_exit": 5}));
        let first: Value = serde_json::from_str(text.lines().next().unwrap()).unwrap();
        assert!(
            first.get("run_exit").is_none(),
            "header carries no run_exit"
        );

        let extra = format!("{text}{}\n", text.lines().nth(1).unwrap());
        assert!(parse(extra.as_bytes(), None).is_err());
    }

    #[test]
    fn take_without_footer_is_incomplete_and_tolerates_truncation() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("_main.take");
        let mut w = JsonlTakeStore::default()
            .create(&path, &header(SystemTime::now()))
            .unwrap();
        w.append(&exchange(0)).unwrap();
        w.append(&exchange(1)).unwrap();
        drop(w);
        let full = std::fs::read(with_suffix(&path, ".partial")).unwrap();

        let take = parse(&full[..], None).unwrap();
        assert_eq!(take.footer, None);
        assert_eq!(take.exchanges.len(), 2);

        let take = parse(&full[..full.len() - 10], None).unwrap();
        assert_eq!(take.footer, None);
        assert_eq!(take.exchanges.len(), 1);

        let text = String::from_utf8(full).unwrap();
        let mut lines: Vec<&str> = text.lines().collect();
        lines[1] = "{not json";
        assert!(parse(lines.join("\n").as_bytes(), None).is_err());
    }

    #[test]
    fn stores_every_body_form() {
        let w = Withheld::of(b"png", "image/png");
        for (form, bytes) in [
            (BodyForm::Empty, Bytes::new()),
            (BodyForm::Text("plain".into()), Bytes::from("plain")),
        ] {
            let Decoded::Bytes(got) = StoredBody::from_form(form).decode(None).unwrap() else {
                panic!("not bytes")
            };
            assert_eq!(got, bytes);
        }
        let stored = StoredBody::from_form(BodyForm::Withheld(w.clone()));
        assert!(matches!(stored.decode(None).unwrap(), Decoded::Withheld(x) if x == w));
        let stored = StoredBody::from_form(BodyForm::Withheld(w.clone()));
        assert_eq!(
            stored.decode_request().unwrap(),
            request_bytes(&BodyForm::Withheld(w))
        );
        let dir = tempfile::tempdir().unwrap();
        let blobs = BlobDir::of_takes_dir(dir.path());
        let blob = BlobRef::of(b"\xff\x00", "application/octet-stream");
        blobs.write(&blob, b"\xff\x00").unwrap();
        let stored = || StoredBody::from_form(BodyForm::Blob(blob.clone()));
        let Decoded::Bytes(got) = stored().decode(Some(&TakeBlobs::new(&blobs))).unwrap() else {
            panic!("not bytes")
        };
        assert_eq!(&got[..], b"\xff\x00");
        assert_eq!(
            stored().decode_request().unwrap(),
            request_bytes(&BodyForm::Blob(blob.clone()))
        );
        let old = StoredBody {
            body_base64: Some(BASE64.encode(b"\xff")),
            ..StoredBody::default()
        };
        assert!(matches!(old.decode(None).unwrap(), Decoded::Bytes(b) if &b[..] == b"\xff"));
    }

    const SECRET: &str = "sk-ant-api03-abcdefghijklmnopqrstuvwxyz0123456789ABCDEF";

    #[test]
    fn redacts_before_appending() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("_main.take");
        let mut w = JsonlTakeStore::default()
            .create(&path, &header(SystemTime::now()))
            .unwrap();
        let mut ex = exchange(0);
        ex.request.body = Bytes::from(format!(
            r#"{{"messages":[{{"role":"user","content":"key {SECRET} and {SECRET}"}}]}}"#
        ));
        ex.request
            .headers
            .push(("anthropic-beta".into(), SECRET.into()));
        ex.request.query = Some(format!("k={SECRET}"));
        ex.response
            .headers
            .push(("request-id".into(), SECRET.into()));
        ex.response.body = ResponseBody::Full(Bytes::from(format!("echo {SECRET}")));
        w.append(&ex).unwrap();
        let partial = std::fs::read_to_string(with_suffix(&path, ".partial")).unwrap();
        assert!(!partial.contains(SECRET), "{partial}");
        w.finish(&TakeFooter::run_exit(0)).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(!text.contains(SECRET), "{text}");
        assert_eq!(
            text.matches("<redacted:anthropic-api-key:1>").count(),
            6,
            "{text}"
        );
        assert!(!text.contains("<redacted:anthropic-api-key:2>"));
    }

    #[test]
    fn withholds_unscannable_responses_and_lists_unscanned_parts() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("_main.take");
        let policy = Policy {
            allow_unscanned: vec![MediaRange::parse("audio/*").unwrap()],
            ..Policy::builtin()
        };
        let store = JsonlTakeStore::new(Arc::new(policy));
        let mut w = store.create(&path, &header(SystemTime::now())).unwrap();
        for (ct, body) in [("image/png", &b"\x89PNG"[..]), ("audio/wav", b"RIFF\xff")] {
            let mut ex = exchange(0);
            ex.response.headers = vec![("content-type".into(), ct.into())];
            ex.response.body = ResponseBody::Full(Bytes::copy_from_slice(body));
            w.append(&ex).unwrap();
        }
        w.finish(&TakeFooter::run_exit(0)).unwrap();
        let lines: Vec<Value> = std::fs::read_to_string(&path)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(lines[0]["allow_unscanned"], serde_json::json!(["audio/*"]));
        assert_eq!(lines[2]["body_withheld"]["media_type"], "image/png");
        let blob = BlobRef::of(b"RIFF\xff", "audio/wav");
        assert_eq!(lines[4]["body_blob"], blob.to_json());
        assert_eq!(
            std::fs::read(dir.path().join("_blobs").join(blob.file_name())).unwrap(),
            b"RIFF\xff"
        );
        assert_eq!(
            lines[5]["unscanned"],
            serde_json::json!([{"exchange": 1, "record": "response", "pointer": "",
                                "media_type": "audio/wav", "bytes": 5, "blob": blob.hash}])
        );
        let take = store.load(&path).unwrap();
        assert!(matches!(
            take.exchanges[0].response.body,
            ResponseBody::Withheld(_)
        ));
        assert_eq!(
            take.exchanges[1].response.body.full().unwrap(),
            &Bytes::from_static(b"RIFF\xff")
        );
        assert_eq!(take.allow_unscanned, policy_ranges(&["audio/*"]));

        let blob_path = dir.path().join("_blobs").join(blob.file_name());
        std::fs::write(&blob_path, b"RIFF\x00").unwrap();
        let e = format!("{:#}", store.load(&path).unwrap_err());
        assert!(
            e.contains("was changed") && e.contains(&blob.file_name()),
            "{e}"
        );
        std::fs::remove_file(&blob_path).unwrap();
        let e = format!("{:#}", store.load(&path).unwrap_err());
        assert!(e.contains("is missing"), "{e}");
    }

    #[test]
    fn final_scan_refuses_a_take_with_a_secret_and_keeps_the_old_one() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("_main.take");
        std::fs::write(&path, "old").unwrap();
        let mut w = JsonlTakeStore::default()
            .open(&path, &header(SystemTime::now()))
            .unwrap();
        w.write_line(&Record::Dropped {
            exchange: 0,
            retried_by: 1,
        })
        .unwrap();
        w.out
            .write_all(format!("{{\"leak\":\"{SECRET}\"}}\n").as_bytes())
            .unwrap();
        let err = Box::new(w).finish(&TakeFooter::run_exit(0)).unwrap_err();
        let msg = format!("{err:#}");
        assert!(msg.contains("line 3: anthropic-api-key"), "{msg}");
        assert!(!msg.contains(SECRET));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "old");
        assert!(!with_suffix(&path, ".partial").exists());
    }

    #[test]
    fn keep_leaves_a_refused_partial_without_footer_unless_it_holds_a_secret() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("t.take");
        std::fs::write(&path, "old").unwrap();
        let store = JsonlTakeStore::default();
        let mut w = store.create(&path, &header(SystemTime::now())).unwrap();
        w.append(&exchange(1)).unwrap();
        let partial = with_suffix(&path, ".partial");
        assert_eq!(
            w.keep(&format!("account error: #0 (401) {SECRET}"))
                .unwrap(),
            Leftover::Kept(partial.clone())
        );
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "old");
        let take = store.load(&partial).unwrap();
        assert_eq!(take.footer, None, "never finalizable");
        assert_eq!(take.exchanges.len(), 1);
        let why = "account error: #0 (401) <redacted:anthropic-api-key:1>";
        assert_eq!(take.refused.as_deref(), Some(why));
        assert_eq!(
            refused(&TakesDir::holding(&partial), &partial)
                .unwrap()
                .as_deref(),
            Some(why)
        );
        let marked = std::fs::read(&partial).unwrap();
        let err = format!(
            "{:#}",
            store
                .complete(&partial, &TakeFooter::unfinished_run())
                .unwrap_err()
        );
        assert!(err.contains("can never be finalized"), "{err}");
        assert_eq!(std::fs::read(&partial).unwrap(), marked, "left as it is");

        let mut w = store.create(&path, &header(SystemTime::now())).unwrap();
        w.append(&exchange(1)).unwrap();
        w.keep("\u{1b}]0;X\u{7}\nforged").unwrap();
        let err = format!(
            "{:#}",
            store
                .complete(&partial, &TakeFooter::unfinished_run())
                .unwrap_err()
        );
        assert!(
            err.contains("refused it (\\x1b]0;X\\x07\\x0aforged)"),
            "{err}"
        );

        let mut w = store.open(&path, &header(SystemTime::now())).unwrap();
        w.out
            .write_all(format!("{{\"leak\":\"{SECRET}\"}}\n").as_bytes())
            .unwrap();
        let Leftover::Deleted(why) = Box::new(w).keep("refused").unwrap() else {
            panic!("a .partial holding a secret is deleted")
        };
        assert!(why.contains("anthropic-api-key"), "{why}");
        assert!(!why.contains(SECRET));
        assert!(!partial.exists());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "old");
    }

    fn broken_blobs(dir: &Path) -> (JsonlTakeStore, PathBuf) {
        std::fs::write(dir.join("_blobs"), "not a directory").unwrap();
        let policy = Policy {
            allow_unscanned: vec![MediaRange::parse("image/png").unwrap()],
            ..Policy::builtin()
        };
        let path = dir.join("t.take");
        std::fs::write(&path, "old").unwrap();
        (
            JsonlTakeStore::new(Arc::new(policy)).with_takes_dir(dir),
            path,
        )
    }

    fn image_block() -> Value {
        serde_json::json!({"type": "base64", "media_type": "image/png",
                           "data": BASE64.encode(b"\x89PNG\r\n\x1a\nimage")})
    }

    #[test]
    fn a_failed_write_refuses_to_seal_and_keeps_the_previous_take() {
        let mut image = exchange(1);
        image.request.body = Bytes::from(
            serde_json::json!({"model": "m", "messages": [{"role": "user", "content": [
                {"type": "image", "source": image_block()}]}]})
            .to_string(),
        );
        type Op = fn(&mut dyn TakeWriter, &Exchange) -> anyhow::Result<()>;
        let ops: [(&str, Op); 3] = [
            ("append", |w, image| w.append(image).map(|_| ())),
            ("begin_stream", |w, image| {
                w.begin_stream(&image.request, 200, &sse_headers())
                    .map(|_| ())
            }),
            ("append_event", |w, _| {
                let s = w.begin_stream(&exchange(2).request, 200, &sse_headers())?;
                let data = serde_json::json!({"type": "content_block_start",
                                              "content_block": {"source": image_block()}});
                w.append_event(s, &stream_event(5, None, Some(&data.to_string())))
            }),
        ];
        for (what, op) in ops {
            let dir = tempfile::tempdir().unwrap();
            let (store, path) = broken_blobs(dir.path());
            let mut w = store.create(&path, &header(SystemTime::now())).unwrap();
            w.append(&exchange(0)).unwrap();
            let failed = op(w.as_mut(), &image).unwrap_err();
            assert!(
                format!("{failed:#}").contains("_blobs"),
                "{what}: {failed:#}"
            );
            let err = format!("{:#}", w.finish(&TakeFooter::run_exit(0)).unwrap_err());
            assert!(err.contains("a write failed"), "{what}: {err}");
            assert_eq!(std::fs::read_to_string(&path).unwrap(), "old", "{what}");
            let partial = with_suffix(&path, ".partial");
            let take = store.load(&partial).unwrap();
            assert_eq!(take.footer, None, "{what}: kept, never finalizable");
            assert!(
                take.refused.unwrap().starts_with("a write failed: "),
                "{what}"
            );
            store
                .complete(&partial, &TakeFooter::unfinished_run())
                .unwrap_err();
        }
    }

    #[test]
    fn an_append_failing_after_its_request_line_never_commits_a_duplicate_index() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("t.take");
        std::fs::write(&path, "old").unwrap();
        let store = JsonlTakeStore::default();
        let mut w = store.open(&path, &header(SystemTime::now())).unwrap();
        w.append(&exchange(0)).unwrap();
        w.lines_until_failure = Some(1);
        w.append(&exchange(1)).unwrap_err();
        w.lines_until_failure = None;
        let mut w: Box<dyn TakeWriter> = Box::new(w);
        let _ = w.append(&exchange(2));
        let _ = w.finish(&TakeFooter::run_exit(0));
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "old",
            "replaced by a take that loads as {:?}",
            store.load(&path).map(|t| t.exchanges.len())
        );
        let partial = store.load(&with_suffix(&path, ".partial")).unwrap();
        assert_eq!(partial.exchanges.len(), 1);
    }

    #[test]
    fn complete_finishes_a_crashed_partial() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("_session.take");
        let store = JsonlTakeStore::default();
        let mut w = store.open(&path, &header(SystemTime::now())).unwrap();
        w.append(&exchange(1)).unwrap();
        let request = w.request_record(1, &exchange(2).request).unwrap();
        w.write_line(&request).unwrap();
        w.out.write_all(br#"{"type":"respo"#).unwrap();
        w.out.flush().unwrap();
        drop(w);
        let partial = with_suffix(&path, ".partial");
        let footer = TakeFooter::unfinished_run();
        store.complete(&partial, &footer).unwrap();
        let take = store.load(&partial).unwrap();
        assert_eq!(take.footer, Some(footer.clone()));
        assert_eq!(take.exchanges.len(), 1);
        let done = std::fs::read(&partial).unwrap();
        let last = String::from_utf8_lossy(&done)
            .lines()
            .last()
            .unwrap()
            .to_owned();
        assert_eq!(last, r#"{"type":"footer","run_exit":null}"#);
        store.complete(&partial, &footer).unwrap();
        assert_eq!(std::fs::read(&partial).unwrap(), done, "already complete");
    }

    #[test]
    fn run_exit_is_absent_a_code_or_null() {
        for (line, run_exit) in [
            (r#"{"type":"footer","outcome":"passed"}"#, None),
            (r#"{"type":"footer","run_exit":3}"#, Some(RunExit::Code(3))),
            (
                r#"{"type":"footer","run_exit":null}"#,
                Some(RunExit::Unfinished),
            ),
        ] {
            let text = format!(
                "{{\"type\":\"header\",\"format\":1,\"test_id\":\"_main\",\
                 \"recorded_at\":\"2026-12-01T00:00:00.000Z\"}}\n{line}\n"
            );
            let take = parse(text.as_bytes(), None).unwrap();
            let footer = take.footer.unwrap();
            assert_eq!(footer.run_exit, run_exit, "{line}");
            let written = serde_json::to_string(&Record::Footer {
                run_exit: footer.run_exit.map(stored_run_exit),
                outcome: footer.outcome.map(Into::into),
                unscanned: Vec::new(),
                kept_errors: stored_kept_errors(&footer),
            })
            .unwrap();
            assert_eq!(written, line, "round trip");
        }
    }

    #[test]
    fn seal_waits_for_commit_to_replace_the_take() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("t.take");
        std::fs::write(&path, "old").unwrap();
        let store = JsonlTakeStore::default();
        let mut w = store.create(&path, &header(SystemTime::now())).unwrap();
        w.append(&exchange(1)).unwrap();
        let sealed = w.seal(&TakeFooter::outcome(TestOutcome::Passed)).unwrap();
        assert_eq!(sealed.partial, with_suffix(&path, ".partial"));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "old");
        assert!(store.load(&sealed.partial).unwrap().footer.is_some());
        sealed.commit().unwrap();
        assert!(!sealed.partial.exists());
        assert_eq!(store.load(&path).unwrap().exchanges.len(), 1);
    }

    fn policy_ranges(r: &[&str]) -> Vec<MediaRange> {
        r.iter().map(|r| MediaRange::parse(r).unwrap()).collect()
    }

    #[test]
    fn rejects_missing_header_and_compressed_files() {
        assert!(parse(&b""[..], None).is_err());
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("_main.take");
        std::fs::write(&path, [0x28, 0xB5, 0x2F, 0xFD, 0]).unwrap();
        let err = JsonlTakeStore::default().load(&path).unwrap_err();
        assert!(err.to_string().contains("compressed"));
    }

    const OLD_HEADER: &str = r#"{"type":"header","format":1,"test_id":"_main","recorded_at":"2026-12-04T10:00:00.000Z"}"#;

    #[test]
    fn writes_the_retake_version_and_reads_takes_without_one() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("_main.take");
        let w = JsonlTakeStore::default()
            .create(&path, &TakeHeader::new(UNIX_EPOCH, None))
            .unwrap();
        w.finish(&TakeFooter::run_exit(0)).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        let first: Value = serde_json::from_str(text.lines().next().unwrap()).unwrap();
        assert_eq!(first["retake_version"], env!("CARGO_PKG_VERSION"));
        let take = JsonlTakeStore::default().load(&path).unwrap();
        assert_eq!(
            take.header.retake_version.as_deref(),
            Some(env!("CARGO_PKG_VERSION"))
        );
        assert_eq!(take.format, 1);

        let old = format!("{OLD_HEADER}\n{{\"type\":\"footer\",\"run_exit\":0}}\n");
        let take = parse(old.as_bytes(), None).unwrap();
        assert_eq!(take.header.retake_version, None);
    }

    #[test]
    fn ignores_unknown_fields_and_refuses_unknown_record_types() {
        let extra = r#"{"type":"header","format":1,"test_id":"_main","recorded_at":"2026-12-04T10:00:00.000Z","future":{"x":1}}
{"type":"request","exchange":0,"provider":"anthropic","method":"POST","path":"/v1/messages","headers":[],"body":{"a":1},"note":"new"}
{"type":"response","exchange":0,"status":200,"headers":[],"body":{"b":2},"latency_ms":3}
{"type":"footer","run_exit":0,"host_hint":null}
"#;
        let take = parse(extra.as_bytes(), None).unwrap();
        assert_eq!(take.exchanges.len(), 1);

        let unknown = format!(
            "{OLD_HEADER}\n{{\"type\":\"lease\",\"exchange\":0}}\n{{\"type\":\"footer\",\"run_exit\":0}}\n"
        );
        let err = format!("{:#}", parse(unknown.as_bytes(), None).unwrap_err());
        assert!(
            err.contains("line 2: unknown record type \"lease\""),
            "{err}"
        );
        let cut = format!("{OLD_HEADER}\n{{\"type\":\"lease\"}}");
        assert!(parse(cut.as_bytes(), None).is_err());
    }

    #[test]
    fn refuses_newer_formats_naming_both_versions() {
        let newer = r#"{"type":"header","format":3,"retake_version":"0.6.0","renamed":true}
{"type":"footer","run_exit":0}
"#;
        let err = format!("{:#}", parse(newer.as_bytes(), None).unwrap_err());
        assert!(
            err.contains("recorded with format 3 by Retake 0.6.0; this is Retake"),
            "{err}"
        );
        assert!(
            err.contains("which reads format 1; upgrade Retake"),
            "{err}"
        );
    }

    fn stream_event(ms: u64, event: Option<&str>, data: Option<&str>) -> StreamEvent {
        StreamEvent {
            offset: Duration::from_millis(ms),
            event: event.map(str::to_owned),
            id: None,
            data: data.map(str::to_owned),
        }
    }

    fn sse_headers() -> Headers {
        vec![("content-type".into(), "text/event-stream".into())]
    }

    #[test]
    fn streamed_exchange_round_trips_and_interleaves() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("_main.take");
        let mut events = vec![
            stream_event(
                0,
                Some("message_start"),
                Some(r#"{"type":"message_start","n":12345678901234567890123}"#),
            ),
            stream_event(250, Some("ping"), None),
            stream_event(251, None, Some("[DONE]")),
            stream_event(252, None, Some(r#""a JSON string""#)),
            stream_event(253, None, Some("null")),
            stream_event(254, None, Some("two\nlines")),
            stream_event(255, None, Some("")),
        ];
        events[1].id = Some("evt_7".into());
        let end = StreamEnd {
            offset: Duration::from_millis(300),
            outcome: StreamOutcome::Complete,
        };

        let mut w = JsonlTakeStore::default()
            .create(&path, &header(SystemTime::now()))
            .unwrap();
        let streamed = exchange(0).request;
        let id = w.begin_stream(&streamed, 200, &sse_headers()).unwrap();
        w.append_event(id, &events[0]).unwrap();
        w.append(&exchange(1)).unwrap();
        for e in &events[1..] {
            w.append_event(id, e).unwrap();
        }
        w.end_stream(id, &end).unwrap();
        assert!(w.append_event(id, &events[0]).is_err(), "stream is closed");
        w.finish(&TakeFooter::run_exit(0)).unwrap();

        let text = std::fs::read_to_string(&path).unwrap();
        let lines: Vec<Value> = text
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(
            lines[2],
            serde_json::json!({"type": "response", "exchange": 0, "status": 200,
                "headers": [["content-type", "text/event-stream"]], "stream": true})
        );
        assert_eq!(lines[3]["type"], "event");
        assert_eq!(lines[3]["event"], "message_start");
        assert_eq!(
            lines[3]["data"]["type"], "message_start",
            "JSON stored as JSON"
        );
        assert!(text.contains("12345678901234567890123"), "number precision");
        assert_eq!(lines[4]["type"], "request", "exchange 1 interleaves");
        assert_eq!(
            lines[6],
            serde_json::json!({"type": "event", "exchange": 0, "offset_ms": 250, "event": "ping",
                "id": "evt_7"})
        );
        assert_eq!(lines[7]["data_text"], "[DONE]");
        assert_eq!(lines[8]["data"], "a JSON string");
        assert_eq!(lines[9]["data_text"], "null");
        assert_eq!(
            lines[12],
            serde_json::json!({"type": "stream_end", "exchange": 0, "offset_ms": 300,
                "outcome": "complete"})
        );

        let take = JsonlTakeStore::default().load(&path).unwrap();
        assert_eq!(take.unfinished_streams, 0);
        assert_eq!(take.exchanges.len(), 2);
        let ResponseBody::Stream(got) = &take.exchanges[0].response.body else {
            panic!("exchange 0 is streamed");
        };
        assert_eq!(got.end, end);
        assert_eq!(got.events.len(), events.len());
        for (got, want) in got.events.iter().zip(&events) {
            assert_eq!(got.offset, want.offset);
            assert_eq!(got.event, want.event);
            assert_eq!(got.id, want.id);
            match want.data.as_deref() {
                Some(d) if d.starts_with('{') => {
                    assert_eq!(
                        json(got.data.as_ref().unwrap().as_bytes()),
                        json(d.as_bytes())
                    )
                }
                _ => assert_eq!(got.data, want.data),
            }
        }
        assert_eq!(take.exchanges[0].response.headers, sse_headers());
        assert!(take.exchanges[1].response.body.full().is_some());
    }

    #[test]
    fn interrupted_streams_keep_their_outcome() {
        for outcome in [StreamOutcome::UpstreamError, StreamOutcome::ClientClosed] {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("_main.take");
            let mut w = JsonlTakeStore::default()
                .create(&path, &header(SystemTime::now()))
                .unwrap();
            let id = w
                .begin_stream(&exchange(0).request, 200, &sse_headers())
                .unwrap();
            w.append_event(id, &stream_event(5, Some("a"), Some("{}")))
                .unwrap();
            let end = StreamEnd {
                offset: Duration::from_millis(9),
                outcome,
            };
            w.end_stream(id, &end).unwrap();
            w.finish(&TakeFooter::run_exit(0)).unwrap();
            let take = JsonlTakeStore::default().load(&path).unwrap();
            let ResponseBody::Stream(got) = &take.exchanges[0].response.body else {
                panic!("streamed");
            };
            assert_eq!(got.end, end);
            assert_eq!(got.events.len(), 1);
        }
    }

    #[test]
    fn unfinished_streams_are_dropped_and_counted() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("_main.take");
        let mut w = JsonlTakeStore::default()
            .create(&path, &header(SystemTime::now()))
            .unwrap();
        let id = w
            .begin_stream(&exchange(0).request, 200, &sse_headers())
            .unwrap();
        w.append_event(id, &stream_event(1, None, Some("x")))
            .unwrap();
        w.append(&exchange(1)).unwrap();
        w.finish(&TakeFooter::run_exit(0)).unwrap();
        let take = JsonlTakeStore::default().load(&path).unwrap();
        assert_eq!(take.footer, Some(TakeFooter::run_exit(0)));
        assert_eq!(take.unfinished_streams, 1);
        assert_eq!(take.exchanges.len(), 1);
        assert_eq!(
            json(&take.exchanges[0].request.body),
            json(&exchange(1).request.body)
        );
    }

    #[test]
    fn dropped_exchanges_stay_in_the_file_and_are_left_out() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("_main.take");
        let mut w = JsonlTakeStore::default()
            .create(&path, &header(SystemTime::now()))
            .unwrap();
        let first = w.append(&exchange(0)).unwrap();
        let stream = w
            .begin_stream(&exchange(1).request, 200, &sse_headers())
            .unwrap();
        assert!(
            w.drop_exchange(stream.exchange(), first).is_err(),
            "an open stream cannot be dropped"
        );
        w.end_stream(
            stream,
            &StreamEnd {
                offset: Duration::from_millis(3),
                outcome: StreamOutcome::UpstreamError,
            },
        )
        .unwrap();
        let retry = w.append(&exchange(1)).unwrap();
        assert_eq!((first, retry), (ExchangeId(0), ExchangeId(2)));
        w.drop_exchange(stream.exchange(), retry).unwrap();
        assert!(w.drop_exchange(ExchangeId(9), retry).is_err());
        w.finish(&TakeFooter::run_exit(0)).unwrap();

        let text = std::fs::read_to_string(&path).unwrap();
        let last_but_one: Value = serde_json::from_str(text.lines().rev().nth(1).unwrap()).unwrap();
        assert_eq!(
            last_but_one,
            serde_json::json!({"type": "dropped", "exchange": 1, "retried_by": 2})
        );
        let take = JsonlTakeStore::default().load(&path).unwrap();
        assert_eq!(take.dropped_exchanges, 1);
        assert_eq!(take.exchanges.len(), 2);
        assert!(
            take.exchanges
                .iter()
                .all(|e| e.response.body.full().is_some())
        );

        let lines: Vec<&str> = text.lines().collect();
        let dropped = lines[lines.len() - 2];
        let mut moved = lines.clone();
        moved.remove(lines.len() - 2);
        moved.insert(1, dropped);
        assert!(parse(moved.join("\n").as_bytes(), None).is_err());
        let mut twice = lines.clone();
        twice.insert(lines.len() - 1, dropped);
        assert!(parse(twice.join("\n").as_bytes(), None).is_err());
    }

    #[test]
    fn discard_removes_the_partial_and_keeps_the_old_take() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("_main.take");
        std::fs::write(&path, "old").unwrap();
        let mut w = JsonlTakeStore::default()
            .create(&path, &header(SystemTime::now()))
            .unwrap();
        w.append(&exchange(0)).unwrap();
        w.discard().unwrap();
        assert!(!with_suffix(&path, ".partial").exists());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "old");
    }

    fn detected(id: &str, action: Action) -> Detected {
        Detected {
            provider: Provider::Anthropic,
            kind: "file",
            id: id.into(),
            action,
        }
    }

    #[test]
    fn resource_records_follow_their_exchange_and_are_read_back() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("t/x.take");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let store = JsonlTakeStore::default().with_takes_dir(dir.path());
        let mut w = store.create(&path, &header(SystemTime::now())).unwrap();
        let first = w.append(&exchange(0)).unwrap();
        assert!(
            w.resource(ExchangeId(1), &detected("file_a", Action::Created))
                .is_err()
        );
        let r = w
            .resource(first, &detected("file_a", Action::Created))
            .unwrap()
            .unwrap();
        assert_eq!(
            r.take.as_deref(),
            Some("t/x.take"),
            "labelled for the summary"
        );
        w.finish(&TakeFooter::run_exit(0)).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        let line: Value = serde_json::from_str(text.lines().nth(3).unwrap()).unwrap();
        assert_eq!(
            line,
            serde_json::json!({"type": "resource", "exchange": 0, "provider": "anthropic",
                "kind": "file", "id": "file_a", "action": "created"})
        );
        let take = store.load(&path).unwrap();
        assert_eq!(take.resources.len(), 1);
        assert_eq!(take.exchanges.len(), 1);
        assert!(!dir.path().join(crate::resource::RESOURCE_TAKE).exists());

        let head = r#"{"type":"header","format":1,"test_id":"_main","recorded_at":"2026-12-04T10:00:00.000Z"}"#;
        let early = r#"{"type":"resource","exchange":0,"provider":"anthropic","kind":"file","id":"f","action":"created"}"#;
        let bare = r#"{"type":"resource","provider":"anthropic","kind":"file","id":"f","action":"deleted"}"#;
        for bad in [early, bare] {
            let text = format!("{head}\n{bad}\n");
            assert!(parse(text.as_bytes(), None).is_err(), "{bad}");
        }
    }

    #[test]
    fn discarded_and_refused_recordings_hand_their_resources_over() {
        let dir = tempfile::tempdir().unwrap();
        let store = JsonlTakeStore::default().with_takes_dir(dir.path());
        let worklist = dir.path().join(crate::resource::RESOURCE_TAKE);
        let take = |name: &str, id: &str, deleted: bool| {
            let mut w = store
                .create(&dir.path().join(name), &header(SystemTime::now()))
                .unwrap();
            let e = w.append(&exchange(0)).unwrap();
            w.resource(e, &detected(id, Action::Created)).unwrap();
            if deleted {
                let e = w.append(&exchange(1)).unwrap();
                w.resource(e, &detected(id, Action::Deleted)).unwrap();
            }
            w
        };
        take("a.take", "file_a", false).discard().unwrap();
        take("b.take", "file_b", true).discard().unwrap();
        take("c.take", "file_c", false).keep("refused").unwrap();
        let (_, stashed) = crate::resource::read(&TakesDir::new(dir.path()), &worklist).unwrap();
        let got: Vec<(&str, Option<&str>)> = stashed
            .iter()
            .map(|r| (r.id.as_str(), r.take.as_deref()))
            .collect();
        assert_eq!(
            got,
            [("file_a", Some("a.take")), ("file_c", Some("c.take"))]
        );
    }

    #[test]
    fn a_failed_rewrite_removes_its_temporary_copy() {
        let dir = tempfile::tempdir().unwrap();
        // A non-empty directory cannot be replaced by a file.
        let target = dir.path().join("t.take.partial");
        std::fs::create_dir(&target).unwrap();
        std::fs::write(target.join("inside"), "x").unwrap();
        let err = replace_through(
            &TakesDir::new(dir.path()),
            &target,
            crate::leftovers::REFUSING_SUFFIX,
            b"new",
        )
        .unwrap_err();
        assert!(format!("{err:#}").contains("cannot replace"), "{err:#}");
        assert!(!with_suffix(&target, crate::leftovers::REFUSING_SUFFIX).exists());
        assert!(
            crate::leftovers::partial_copies(dir.path())
                .unwrap()
                .is_empty()
        );
        assert!(target.join("inside").exists());

        let file = dir.path().join("u.take.partial");
        std::fs::write(&file, "old").unwrap();
        replace_through(
            &TakesDir::new(dir.path()),
            &file,
            crate::leftovers::REFUSING_SUFFIX,
            b"new",
        )
        .unwrap();
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "new");
        assert!(
            crate::leftovers::partial_copies(dir.path())
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn a_refused_partial_is_marked_when_its_resources_cannot_be_saved() {
        let dir = tempfile::tempdir().unwrap();
        let store = JsonlTakeStore::default().with_takes_dir(dir.path());
        std::fs::create_dir(dir.path().join(crate::resource::RESOURCE_TAKE)).unwrap();
        let path = dir.path().join(crate::control::SESSION_TAKE);
        let mut w = store.create(&path, &header(SystemTime::now())).unwrap();
        let e = w.append(&exchange(0)).unwrap();
        w.resource(e, &detected("file_a", Action::Created)).unwrap();

        let err = format!("{:#}", w.keep("account error: #0 (401)").unwrap_err());
        let partial = with_suffix(&path, ".partial");
        assert!(err.starts_with("cannot save its resources"), "{err}");
        assert_eq!(
            refused(&TakesDir::holding(&partial), &partial)
                .unwrap()
                .as_deref(),
            Some("account error: #0 (401)")
        );
        let outcome = crate::finalize::from_disk(&store, dir.path()).unwrap();
        assert!(outcome.failed, "{:?}", outcome.lines);
        assert!(!path.exists(), "never finalized");
    }

    #[test]
    fn misplaced_stream_records_are_errors() {
        let head = r#"{"type":"header","format":1,"test_id":"_main","recorded_at":"2026-12-04T10:00:00.000Z"}"#;
        let req = r#"{"type":"request","exchange":0,"provider":"anthropic","method":"POST","path":"/v1/messages","headers":[]}"#;
        let streamed =
            r#"{"type":"response","exchange":0,"status":200,"headers":[],"stream":true}"#;
        let full = r#"{"type":"response","exchange":0,"status":200,"headers":[],"body":{}}"#;
        let event = r#"{"type":"event","exchange":0,"offset_ms":1,"data_text":"x"}"#;
        let end = r#"{"type":"stream_end","exchange":0,"offset_ms":2,"outcome":"complete"}"#;
        let footer = r#"{"type":"footer","run_exit":0}"#;
        let take = |lines: &[&str]| parse(format!("{}\n", lines.join("\n")).as_bytes(), None);

        assert!(take(&[head, req, streamed, event, end, footer]).is_ok());
        assert!(
            take(&[head, req, event, streamed, end, footer]).is_err(),
            "event first"
        );
        assert!(
            take(&[head, req, full, event, footer]).is_err(),
            "not streamed"
        );
        assert!(
            take(&[head, req, streamed, end, event, footer]).is_err(),
            "after end"
        );
        assert!(
            take(&[head, req, streamed, end, end, footer]).is_err(),
            "two ends"
        );
        let with_body =
            r#"{"type":"response","exchange":0,"status":200,"headers":[],"stream":true,"body":{}}"#;
        assert!(take(&[head, req, with_body, end, footer]).is_err());
        let bad = r#"{"type":"stream_end","exchange":0,"offset_ms":2,"outcome":"meh"}"#;
        assert!(take(&[head, req, streamed, bad, footer]).is_err());
    }

    #[cfg(unix)]
    fn victim(dir: &Path) -> PathBuf {
        let victim = dir.join("victim.txt");
        std::fs::write(&victim, "precious").unwrap();
        victim
    }

    #[cfg(unix)]
    fn untouched(victim: &Path) {
        assert_eq!(std::fs::read_to_string(victim).unwrap(), "precious");
    }

    #[cfg(unix)]
    fn regular_file(path: &Path) -> bool {
        std::fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_file())
    }

    #[cfg(unix)]
    #[test]
    fn a_linked_partial_is_refused_and_never_written_through() {
        let dir = tempfile::tempdir().unwrap();
        let victim = victim(dir.path());
        let path = dir.path().join("t.take");
        std::os::unix::fs::symlink(&victim, with_suffix(&path, ".partial")).unwrap();
        let err = JsonlTakeStore::default()
            .open(&path, &header(SystemTime::now()))
            .unwrap_err();
        assert!(format!("{err:#}").contains("symbolic link"), "{err:#}");
        untouched(&victim);
    }

    #[cfg(unix)]
    #[test]
    fn a_linked_temporary_copy_is_never_written_through() {
        let dir = tempfile::tempdir().unwrap();
        let victim = victim(dir.path());
        let store = JsonlTakeStore::default();
        let path = dir.path().join("t.take");
        let partial = with_suffix(&path, ".partial");
        let mut w = store.create(&path, &header(SystemTime::now())).unwrap();
        w.append(&exchange(0)).unwrap();
        let refusing = with_suffix(&partial, crate::leftovers::REFUSING_SUFFIX);
        std::os::unix::fs::symlink(&victim, &refusing).unwrap();
        assert_eq!(w.keep("refused").unwrap(), Leftover::Kept(partial.clone()));
        untouched(&victim);
        assert!(regular_file(&partial));
        assert_eq!(
            refused(&TakesDir::holding(&partial), &partial)
                .unwrap()
                .as_deref(),
            Some("refused")
        );
        assert!(std::fs::symlink_metadata(&refusing).is_err());

        let session = dir.path().join(crate::control::SESSION_TAKE);
        let mut w = store.open(&session, &header(SystemTime::now())).unwrap();
        w.append(&exchange(1)).unwrap();
        drop(w);
        let completing = with_suffix(
            &with_suffix(&session, ".partial"),
            crate::leftovers::COMPLETING_SUFFIX,
        );
        std::os::unix::fs::symlink(&victim, &completing).unwrap();
        std::fs::remove_file(&partial).unwrap();
        let outcome = crate::finalize::from_disk(&store, dir.path()).unwrap();
        assert!(!outcome.failed, "{:?}", outcome.lines);
        untouched(&victim);
        assert!(regular_file(&session));
        assert_eq!(store.load(&session).unwrap().exchanges.len(), 1);
    }

    #[cfg(unix)]
    #[test]
    fn linked_takes_are_refused_when_loaded_or_completed() {
        let dir = tempfile::tempdir().unwrap();
        let store = JsonlTakeStore::default();
        let real = dir.path().join("real.take");
        let mut w = store.create(&real, &header(SystemTime::now())).unwrap();
        w.append(&exchange(0)).unwrap();
        w.finish(&TakeFooter::run_exit(0)).unwrap();
        let linked = dir.path().join("linked.take");
        std::os::unix::fs::symlink(&real, &linked).unwrap();
        let err = store.load(&linked).unwrap_err();
        assert!(format!("{err:#}").contains("symbolic link"), "{err:#}");
        let partial = dir.path().join("linked.take.partial");
        std::os::unix::fs::symlink(&real, &partial).unwrap();
        let err = store
            .complete(&partial, &TakeFooter::unfinished_run())
            .unwrap_err();
        assert!(format!("{err:#}").contains("symbolic link"), "{err:#}");
        assert!(refused(&TakesDir::holding(&partial), &partial).is_err());
    }

    #[test]
    fn a_failed_footer_write_keeps_the_partial_marked_refused() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(crate::control::SESSION_TAKE);
        std::fs::write(&path, "old").unwrap();
        let store = JsonlTakeStore::default();
        let mut w = store.open(&path, &header(SystemTime::now())).unwrap();
        w.append(&exchange(0)).unwrap();
        w.lines_until_failure = Some(0);
        let err = format!(
            "{:#}",
            Box::new(w).seal(&TakeFooter::run_exit(0)).unwrap_err()
        );
        assert!(err.contains("a write failed"), "{err}");
        let partial = with_suffix(&path, ".partial");
        let why = refused(&TakesDir::holding(&partial), &partial)
            .unwrap()
            .unwrap();
        assert!(why.starts_with("a write failed: "), "{why}");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "old");
        let outcome = crate::finalize::from_disk(&store, dir.path()).unwrap();
        assert!(outcome.failed, "{:?}", outcome.lines);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "old");
    }

    #[test]
    fn a_kept_partial_loses_a_footer_written_before_the_failure() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("t.take");
        let store = JsonlTakeStore::default();
        let mut w = store.open(&path, &header(SystemTime::now())).unwrap();
        w.append(&exchange(0)).unwrap();
        w.write_line(&Record::Footer {
            run_exit: Some(Some(0)),
            outcome: None,
            unscanned: Vec::new(),
            kept_errors: Vec::new(),
        })
        .unwrap();
        let partial = with_suffix(&path, ".partial");
        assert_eq!(
            Box::new(w).keep("a write failed: disk full").unwrap(),
            Leftover::Kept(partial.clone())
        );
        let take = store.load(&partial).unwrap();
        assert_eq!(take.footer, None, "never finalizable");
        assert_eq!(take.exchanges.len(), 1);
    }

    #[test]
    fn a_discarded_partial_is_kept_when_its_resources_cannot_be_saved() {
        let dir = tempfile::tempdir().unwrap();
        let store = JsonlTakeStore::default().with_takes_dir(dir.path());
        std::fs::create_dir(dir.path().join(crate::resource::RESOURCE_TAKE)).unwrap();
        let path = dir.path().join("t.take");
        let mut w = store.create(&path, &header(SystemTime::now())).unwrap();
        let e = w.append(&exchange(0)).unwrap();
        w.resource(e, &detected("file_a", Action::Created)).unwrap();
        let err = format!("{:#}", w.discard().unwrap_err());
        assert!(err.contains("cannot save its resources"), "{err}");
        let partial = with_suffix(&path, ".partial");
        assert!(err.contains("kept for debugging"), "{err}");
        let why = refused(&TakesDir::holding(&partial), &partial)
            .unwrap()
            .unwrap();
        assert!(why.contains("cannot save its resources"), "{why}");
        assert_eq!(store.load(&partial).unwrap().resources.len(), 1);
    }

    #[test]
    fn a_take_is_not_replaced_when_its_resources_cannot_be_saved() {
        let dir = tempfile::tempdir().unwrap();
        let store = JsonlTakeStore::default().with_takes_dir(dir.path());
        let path = dir.path().join("t.take");
        let mut w = store.create(&path, &header(SystemTime::now())).unwrap();
        let e = w.append(&exchange(0)).unwrap();
        w.resource(e, &detected("file_a", Action::Created)).unwrap();
        w.finish(&TakeFooter::run_exit(0)).unwrap();
        let old = std::fs::read(&path).unwrap();

        std::fs::create_dir(dir.path().join(crate::resource::RESOURCE_TAKE)).unwrap();
        let mut w = store.create(&path, &header(SystemTime::now())).unwrap();
        w.append(&exchange(1)).unwrap();
        let sealed = w.seal(&TakeFooter::run_exit(0)).unwrap();
        let err = format!("{:#}", sealed.commit().unwrap_err());
        assert!(err.contains("resources"), "{err}");
        assert_eq!(
            std::fs::read(&path).unwrap(),
            old,
            "the old take still names file_a"
        );
        assert!(sealed.partial.exists());
    }

    #[test]
    fn each_blob_is_read_once_and_shared_by_the_responses_that_use_it() {
        let dir = tempfile::tempdir().unwrap();
        let blobs = BlobDir::of_takes_dir(dir.path());
        let data = vec![7u8; 4096];
        let r = BlobRef::of(&data, "image/png");
        blobs.write(&r, &data).unwrap();
        let mut text = String::from(
            r#"{"type":"header","format":1,"test_id":"_main","recorded_at":"2026-12-04T10:00:00.000Z"}"#,
        );
        text.push('\n');
        for n in 0..3 {
            let req = serde_json::json!({"type": "request", "exchange": n,
                "provider": "anthropic", "method": "GET", "path": "/v1/files/f/content",
                "headers": []});
            let resp = serde_json::json!({"type": "response", "exchange": n, "status": 200,
                "headers": [], "body_blob": r.to_json()});
            text.push_str(&format!("{req}\n{resp}\n"));
        }
        let take = parse_bytes(text.as_bytes(), Some(&blobs)).unwrap();
        let bodies: Vec<&Bytes> = take
            .exchanges
            .iter()
            .map(|e| e.response.body.full().unwrap())
            .collect();
        assert_eq!(bodies.len(), 3);
        assert!(bodies.iter().all(|b| b.as_ptr() == bodies[0].as_ptr()));
    }

    #[test]
    fn blob_references_stand_for_a_bounded_amount_of_content() {
        let dir = tempfile::tempdir().unwrap();
        let blobs = BlobDir::of_takes_dir(dir.path());
        let data = vec![7u8; 1024];
        let r = BlobRef::of(&data, "image/png");
        blobs.write(&r, &data).unwrap();
        let mut block = r.to_json();
        block["type"] = serde_json::json!("base64");
        let content: Vec<Value> = (0..8)
            .map(|_| serde_json::json!({"type": "image", "source": block}))
            .collect();
        let text = format!(
            "{}\n{}\n{}\n",
            r#"{"type":"header","format":1,"test_id":"_main","recorded_at":"2026-12-04T10:00:00.000Z"}"#,
            serde_json::json!({"type": "request", "exchange": 0, "provider": "anthropic",
                "method": "POST", "path": "/v1/messages", "headers": []}),
            serde_json::json!({"type": "response", "exchange": 0, "status": 200,
                "headers": [], "body": {"content": content}}),
        );
        let take = parse(
            text.as_bytes(),
            Some(&TakeBlobs::with_limit(&blobs, 8 * 1024)),
        )
        .unwrap();
        assert_eq!(take.exchanges.len(), 1);
        let err = parse(
            text.as_bytes(),
            Some(&TakeBlobs::with_limit(&blobs, 7 * 1024)),
        )
        .unwrap_err();
        assert!(
            format!("{err:#}").contains("blob references stand for more than"),
            "{err:#}"
        );
    }

    #[test]
    fn resource_records_need_a_provider_kind_and_id() {
        let head = r#"{"type":"header","format":1,"test_id":"_resource","recorded_at":"2026-12-04T10:00:00.000Z"}"#;
        for bad in [
            r#"{"type":"resource","exchange":0,"provider":"anthropic","kind":"file","id":"","action":"created","take":"t.take"}"#,
            r#"{"type":"resource","exchange":0,"provider":"","kind":"file","id":"f","action":"created","take":"t.take"}"#,
            r#"{"type":"resource","exchange":0,"provider":"anthropic","kind":"","id":"f","action":"created","take":"t.take"}"#,
        ] {
            let text = format!("{head}\n{bad}\n");
            let err = format!("{:#}", parse(text.as_bytes(), None).unwrap_err());
            assert!(err.contains("empty"), "{bad}: {err}");
        }
    }

    #[test]
    fn time_round_trips() {
        for ms in [0, 951_782_400_000, 1_796_385_600_123, 4_102_444_799_999] {
            let t = UNIX_EPOCH + Duration::from_millis(ms);
            let s = format_time(t).unwrap();
            assert_eq!(parse_time(&s).unwrap(), t, "{s}");
        }
        assert_eq!(
            format_time(UNIX_EPOCH + Duration::from_secs(951_782_400)).unwrap(),
            "2000-02-29T00:00:00.000Z"
        );
        for s in [
            "9999999999999999-01-01T00:00:00Z",
            "-9999999999999999-01-01T00:00:00Z",
            "292277026596-12-04T15:30:08Z",
            "9223372036854775807-12-31T23:59:59.999Z",
        ] {
            assert!(parse_time(s).is_err(), "{s}");
        }
    }
}
