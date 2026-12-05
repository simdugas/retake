//! JSONL take files (ADR 0001, 0002, 0003).
//!
//! One record per line:
//!
//! ```text
//! {"type":"header","format":1,"test_id":"_main","recorded_at":"2026-12-04T10:00:00.000Z"}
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
//! `stream_end` is Retake's own addition: the ADRs do not say how a reader knows a stream
//! is complete. Its `outcome` is `complete`, `upstream_error` or `client_closed`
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
//! Bodies that parse as JSON are stored as JSON values (`body`), so key order and
//! whitespace are not preserved but values are, numbers included (serde_json's
//! `arbitrary_precision` keeps their original text). Other UTF-8 bodies are stored as
//! `body_text`; an empty body has neither key. Bodies that are not UTF-8 are refused
//! (ADR 0005 item 9 says unscannable content is withheld; withholding is a later slice).

use super::{
    ExchangeId, StreamId, Take, TakeFooter, TakeHeader, TakeStore, TakeWriter, TestOutcome,
};
use crate::exchange::{
    Exchange, Headers, Provider, RecordedStream, Request, Response, ResponseBody, StreamEnd,
    StreamEvent, StreamOutcome,
};
use anyhow::{Context, bail};
use bytes::Bytes;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::fs::File;
use std::io::{BufRead, BufReader, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// Version of the record schema written in the header.
pub const FORMAT_VERSION: u32 = 1;

/// `test_id` value of a take recorded without a test-runner plugin (ADR 0002 item 6).
pub const MAIN_TEST_ID: &str = "_main";

const ZSTD_MAGIC: [u8; 4] = [0x28, 0xB5, 0x2F, 0xFD];

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
enum Record {
    Header {
        format: u32,
        test_id: String,
        recorded_at: String,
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
        /// A streamed response: its body is the `event` records that follow.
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
    Footer {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        run_exit: Option<i32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        outcome: Option<StoredOutcome>,
    },
}

/// A per-test take's outcome in the footer.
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

/// A body as stored. A JSON body of literal `null` reads back as empty; no provider API
/// sends one.
#[derive(Debug, Default, Serialize, Deserialize)]
struct StoredBody {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    body: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    body_text: Option<String>,
}

impl StoredBody {
    fn encode(bytes: &[u8]) -> anyhow::Result<StoredBody> {
        if bytes.is_empty() {
            return Ok(StoredBody::default());
        }
        if let Ok(value) = serde_json::from_slice::<Value>(bytes) {
            return Ok(StoredBody {
                body: Some(value),
                body_text: None,
            });
        }
        match std::str::from_utf8(bytes) {
            Ok(text) => Ok(StoredBody {
                body: None,
                body_text: Some(text.to_owned()),
            }),
            Err(_) => bail!("body is not UTF-8; binary bodies cannot be recorded yet"),
        }
    }

    fn decode(self) -> anyhow::Result<Bytes> {
        Ok(match (self.body, self.body_text) {
            (Some(value), None) => Bytes::from(serde_json::to_vec(&value)?),
            (None, Some(text)) => Bytes::from(text),
            (None, None) => Bytes::new(),
            (Some(_), Some(_)) => bail!("record has both body and body_text"),
        })
    }
}

/// An event's `data` as stored: JSON when it parses as JSON, text otherwise (ADR 0004
/// item 1). A JSON `null` is stored as the text `null`, which replays identically.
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

    fn decode(self) -> anyhow::Result<Option<String>> {
        Ok(match (self.data, self.data_text) {
            (Some(value), None) => Some(serde_json::to_string(&value)?),
            (None, Some(text)) => Some(text),
            (None, None) => None,
            (Some(_), Some(_)) => bail!("record has both data and data_text"),
        })
    }
}

/// [`StreamOutcome`] as stored.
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

/// The take store the `retake` binary uses.
#[derive(Debug, Default)]
pub struct JsonlTakeStore;

impl TakeStore for JsonlTakeStore {
    fn create(&self, path: &Path, header: &TakeHeader) -> anyhow::Result<Box<dyn TakeWriter>> {
        let partial = with_suffix(path, ".partial");
        let file = File::create(&partial)
            .with_context(|| format!("cannot create {}", partial.display()))?;
        let mut writer = JsonlTakeWriter {
            path: path.to_owned(),
            partial,
            out: BufWriter::new(file),
            next_exchange: 0,
            open_streams: BTreeSet::new(),
        };
        writer.write_line(&header_record(header)?)?;
        writer.out.flush()?;
        Ok(Box::new(writer))
    }

    fn load(&self, path: &Path) -> anyhow::Result<Take> {
        let file = File::open(path).with_context(|| format!("cannot open {}", path.display()))?;
        let mut reader = BufReader::new(file);
        if reader.fill_buf()?.starts_with(&ZSTD_MAGIC) {
            bail!("compressed takes (ADR 0001 item 6) are not supported yet");
        }
        parse(reader)
    }
}

/// An open `<path>.partial` being appended to (ADR 0003 items 1–2).
#[derive(Debug)]
pub struct JsonlTakeWriter {
    path: PathBuf,
    partial: PathBuf,
    out: BufWriter<File>,
    next_exchange: usize,
    /// Exchange indices of streams begun and not yet ended.
    open_streams: BTreeSet<usize>,
}

impl JsonlTakeWriter {
    fn write_line(&mut self, record: &Record) -> anyhow::Result<()> {
        // Serialize first so a failure never leaves half a line behind.
        let mut line = serde_json::to_vec(record)?;
        line.push(b'\n');
        self.out.write_all(&line)?;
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

fn request_record(index: usize, request: &Request) -> anyhow::Result<Record> {
    Ok(Record::Request {
        exchange: index,
        provider: request.provider.prefix().to_owned(),
        method: request.method.clone(),
        path: request.path.clone(),
        query: request.query.clone(),
        headers: request.headers.clone(),
        body: StoredBody::encode(&request.body).context("request")?,
    })
}

impl TakeWriter for JsonlTakeWriter {
    fn append(&mut self, exchange: &Exchange) -> anyhow::Result<ExchangeId> {
        let index = self.next_exchange;
        let Exchange { request, response } = exchange;
        let Some(body) = response.body.full() else {
            bail!("streamed responses are recorded with begin_stream, not append");
        };
        let request_record = request_record(index, request)?;
        let response_record = Record::Response {
            exchange: index,
            status: response.status,
            headers: response.headers.clone(),
            stream: false,
            body: StoredBody::encode(body).context("response")?,
        };
        self.write_line(&request_record)?;
        self.write_line(&response_record)?;
        // Hand the bytes to the OS now: a crash of retake loses nothing appended so far.
        self.out.flush()?;
        self.next_exchange += 1;
        Ok(ExchangeId(index))
    }

    fn begin_stream(
        &mut self,
        request: &Request,
        status: u16,
        headers: &Headers,
    ) -> anyhow::Result<StreamId> {
        let index = self.next_exchange;
        let request_record = request_record(index, request)?;
        let response_record = Record::Response {
            exchange: index,
            status,
            headers: headers.clone(),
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

    fn append_event(&mut self, stream: StreamId, event: &StreamEvent) -> anyhow::Result<()> {
        let exchange = self.open_stream(stream)?;
        self.write_line(&Record::Event {
            exchange,
            offset_ms: to_millis(event.offset),
            event: event.event.clone(),
            id: event.id.clone(),
            data: StoredData::encode(event.data.as_deref()),
        })?;
        self.out.flush()?;
        Ok(())
    }

    fn end_stream(&mut self, stream: StreamId, end: &StreamEnd) -> anyhow::Result<()> {
        let exchange = self.open_stream(stream)?;
        self.write_line(&Record::StreamEnd {
            exchange,
            offset_ms: to_millis(end.offset),
            outcome: end.outcome.into(),
        })?;
        self.out.flush()?;
        self.open_streams.remove(&exchange);
        Ok(())
    }

    fn drop_exchange(&mut self, dropped: ExchangeId, retry: ExchangeId) -> anyhow::Result<()> {
        anyhow::ensure!(
            dropped.0 < self.next_exchange && !self.open_streams.contains(&dropped.0),
            "exchange {} is not a completed exchange",
            dropped.0
        );
        self.write_line(&Record::Dropped {
            exchange: dropped.0,
            retried_by: retry.0,
        })?;
        self.out.flush()?;
        Ok(())
    }

    fn discard(self: Box<Self>) -> anyhow::Result<()> {
        let JsonlTakeWriter { partial, out, .. } = *self;
        drop(out);
        std::fs::remove_file(&partial)
            .with_context(|| format!("cannot remove {}", partial.display()))
    }

    /// Appends the footer, syncs the `.partial` to disk and renames it over `<path>`
    /// (ADR 0003 item 2).
    fn exchanges(&self) -> usize {
        self.next_exchange
    }

    fn finish(mut self: Box<Self>, footer: &TakeFooter) -> anyhow::Result<()> {
        self.write_line(&Record::Footer {
            run_exit: footer.run_exit,
            outcome: footer.outcome.map(Into::into),
        })?;
        self.out.flush()?;
        self.out.get_ref().sync_all()?;
        std::fs::rename(&self.partial, &self.path).with_context(|| {
            format!(
                "cannot rename {} to {}",
                self.partial.display(),
                self.path.display()
            )
        })?;
        Ok(())
    }
}

fn header_record(header: &TakeHeader) -> anyhow::Result<Record> {
    Ok(Record::Header {
        format: FORMAT_VERSION,
        test_id: header
            .test_id
            .clone()
            .unwrap_or_else(|| MAIN_TEST_ID.to_owned()),
        recorded_at: format_time(header.recorded_at)?,
    })
}

fn with_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut s = OsString::from(path.as_os_str());
    s.push(suffix);
    PathBuf::from(s)
}

/// Parses a take.
///
/// A finished take ends with a footer, and every exchange in it must be complete. A take
/// without a footer is incomplete (ADR 0001 item 4): it still loads, with
/// [`Take::footer`] `None`, so the caller decides (replay refuses it). In that case a last line without a
/// trailing newline that does not parse (an interrupted write) is dropped, and so is a
/// trailing exchange whose response never made it to disk. Streamed exchanges without a
/// `stream_end` are dropped and counted, footer or not. Any other bad line, or any record
/// after the footer, is an error.
fn parse(mut reader: impl BufRead) -> anyhow::Result<Take> {
    let mut header = None;
    let mut requests: BTreeMap<usize, Request> = BTreeMap::new();
    let mut responses: BTreeMap<usize, PendingResponse> = BTreeMap::new();
    let mut dropped: BTreeMap<usize, usize> = BTreeMap::new();
    let mut footer = None;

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
        let record: Record = match serde_json::from_slice(text) {
            Ok(r) => r,
            Err(_) if !complete => break,
            Err(e) => bail!("line {number}: {e}"),
        };
        match record {
            Record::Header {
                format,
                test_id,
                recorded_at,
            } => {
                if number != 1 {
                    bail!("line {number}: header record must be the first line");
                }
                if format != FORMAT_VERSION {
                    bail!("unsupported take format {format} (this retake reads {FORMAT_VERSION})");
                }
                header = Some(TakeHeader {
                    recorded_at: parse_time(&recorded_at)
                        .with_context(|| format!("line {number}: recorded_at"))?,
                    test_id: (test_id != MAIN_TEST_ID).then_some(test_id),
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
                let provider = Provider::from_prefix(&provider)
                    .with_context(|| format!("line {number}: unknown provider {provider:?}"))?;
                let request = Request {
                    provider,
                    method,
                    path,
                    query,
                    headers,
                    body: body.decode().with_context(|| format!("line {number}"))?,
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
                let body = body.decode().with_context(|| format!("line {number}"))?;
                let body = if stream {
                    anyhow::ensure!(
                        body.is_empty(),
                        "line {number}: streamed response with a body"
                    );
                    PendingBody::Stream {
                        events: Vec::new(),
                        end: None,
                    }
                } else {
                    PendingBody::Full(body)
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
                let (events, _) = open_stream(&mut responses, exchange)
                    .with_context(|| format!("line {number}: event"))?;
                events.push(StreamEvent {
                    offset: Duration::from_millis(offset_ms),
                    event,
                    id,
                    data: data.decode().with_context(|| format!("line {number}"))?,
                });
            }
            Record::StreamEnd {
                exchange,
                offset_ms,
                outcome,
            } => {
                let (_, end) = open_stream(&mut responses, exchange)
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
            Record::Footer { run_exit, outcome } => {
                footer = Some(TakeFooter {
                    run_exit,
                    outcome: outcome.map(Into::into),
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
                    PendingBody::Stream {
                        events,
                        end: Some(end),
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
            // An interrupted recording can stop between request and response.
            None if footer.is_none() && Some(index) == last => {}
            None => bail!("exchange {index} has a request but no response"),
        }
    }
    if let Some(index) = responses.keys().next() {
        bail!("exchange {index} has a response but no request");
    }
    Ok(Take {
        header,
        exchanges,
        footer,
        unfinished_streams,
        dropped_exchanges,
    })
}

/// A response being rebuilt from its records.
struct PendingResponse {
    status: u16,
    headers: Headers,
    body: PendingBody,
}

enum PendingBody {
    Full(Bytes),
    Stream {
        events: Vec<StreamEvent>,
        end: Option<StreamEnd>,
    },
}

/// The events and end slot of `exchange`'s stream, if it is streamed and not yet ended.
fn open_stream(
    responses: &mut BTreeMap<usize, PendingResponse>,
    exchange: usize,
) -> anyhow::Result<(&mut Vec<StreamEvent>, &mut Option<StreamEnd>)> {
    match responses.get_mut(&exchange).map(|r| &mut r.body) {
        Some(PendingBody::Stream { events, end }) if end.is_none() => Ok((events, end)),
        Some(PendingBody::Stream { .. }) => bail!("exchange {exchange}'s stream already ended"),
        Some(PendingBody::Full(_)) => bail!("exchange {exchange} is not streamed"),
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
    let days = days_from_civil(y, mo as u32, da as u32);
    let secs = days * 86_400 + h * 3600 + mi * 60 + se;
    let secs = u64::try_from(secs).map_err(|_| bad())?;
    Ok(UNIX_EPOCH + Duration::from_secs(secs) + Duration::from_millis(millis))
}

// Civil-date conversions after Howard Hinnant's `chrono`-compatible algorithms.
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

fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let m = i64::from(m);
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + i64::from(d) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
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
        let store = JsonlTakeStore;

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
        let mut w = JsonlTakeStore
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
        let mut w = JsonlTakeStore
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
    fn per_test_takes_carry_their_outcome_and_test_id() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("t.take");
        let id = "test_refund.py::test_partial[full]";
        let header = TakeHeader {
            recorded_at: UNIX_EPOCH + Duration::from_secs(1),
            test_id: Some(id.to_owned()),
        };
        let mut w = JsonlTakeStore.create(&path, &header).unwrap();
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
        let take = JsonlTakeStore.load(&path).unwrap();
        assert_eq!(take.header.test_id.as_deref(), Some(id));
        assert!(!take.header.is_shared());
        assert_eq!(take.footer, Some(TakeFooter::outcome(TestOutcome::Failed)));

        let session = TakeHeader {
            recorded_at: UNIX_EPOCH,
            test_id: Some(crate::take::SESSION_TEST_ID.to_owned()),
        };
        assert!(session.is_shared());
        assert!(header_record(&header).is_ok());
    }

    #[test]
    fn footer_is_last_line_and_marks_completion() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("_main.take");
        let mut w = JsonlTakeStore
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

        // Records after the footer are an error.
        let extra = format!("{text}{}\n", text.lines().nth(1).unwrap());
        assert!(parse(extra.as_bytes()).is_err());
    }

    #[test]
    fn take_without_footer_is_incomplete_and_tolerates_truncation() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("_main.take");
        let mut w = JsonlTakeStore
            .create(&path, &header(SystemTime::now()))
            .unwrap();
        w.append(&exchange(0)).unwrap();
        w.append(&exchange(1)).unwrap();
        // Simulate a crash: never finish, read the .partial.
        drop(w);
        let full = std::fs::read(with_suffix(&path, ".partial")).unwrap();

        let take = parse(&full[..]).unwrap();
        assert_eq!(take.footer, None);
        assert_eq!(take.exchanges.len(), 2);

        // Cut inside the last (response) line: no crash, exchange 1 is dropped.
        let take = parse(&full[..full.len() - 10]).unwrap();
        assert_eq!(take.footer, None);
        assert_eq!(take.exchanges.len(), 1);

        // A complete but corrupt line in the middle is an error.
        let text = String::from_utf8(full).unwrap();
        let mut lines: Vec<&str> = text.lines().collect();
        lines[1] = "{not json";
        assert!(parse(lines.join("\n").as_bytes()).is_err());
    }

    #[test]
    fn stores_non_json_and_empty_bodies() {
        for body in [&b""[..], b"plain text"] {
            let stored = StoredBody::encode(body).unwrap();
            assert_eq!(stored.decode().unwrap(), Bytes::copy_from_slice(body));
        }
        assert!(StoredBody::encode(&[0xff, 0xfe]).is_err());
    }

    #[test]
    fn rejects_missing_header_and_compressed_files() {
        assert!(parse(&b""[..]).is_err());
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("_main.take");
        std::fs::write(&path, [0x28, 0xB5, 0x2F, 0xFD, 0]).unwrap();
        let err = JsonlTakeStore.load(&path).unwrap_err();
        assert!(err.to_string().contains("compressed"));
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

        let mut w = JsonlTakeStore
            .create(&path, &header(SystemTime::now()))
            .unwrap();
        let streamed = exchange(0).request;
        let id = w.begin_stream(&streamed, 200, &sse_headers()).unwrap();
        w.append_event(id, &events[0]).unwrap();
        // A non-streamed exchange completes while the stream is open.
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

        let take = JsonlTakeStore.load(&path).unwrap();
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
            let mut w = JsonlTakeStore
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
            let take = JsonlTakeStore.load(&path).unwrap();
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
        let mut w = JsonlTakeStore
            .create(&path, &header(SystemTime::now()))
            .unwrap();
        let id = w
            .begin_stream(&exchange(0).request, 200, &sse_headers())
            .unwrap();
        w.append_event(id, &stream_event(1, None, Some("x")))
            .unwrap();
        w.append(&exchange(1)).unwrap();
        // The recording ends with the stream still open.
        w.finish(&TakeFooter::run_exit(0)).unwrap();
        let take = JsonlTakeStore.load(&path).unwrap();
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
        let mut w = JsonlTakeStore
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
        let take = JsonlTakeStore.load(&path).unwrap();
        assert_eq!(take.dropped_exchanges, 1);
        assert_eq!(take.exchanges.len(), 2);
        assert!(
            take.exchanges
                .iter()
                .all(|e| e.response.body.full().is_some())
        );

        // A dropped record must follow its exchange, once.
        let lines: Vec<&str> = text.lines().collect();
        let dropped = lines[lines.len() - 2];
        let mut moved = lines.clone();
        moved.remove(lines.len() - 2);
        moved.insert(1, dropped);
        assert!(parse(moved.join("\n").as_bytes()).is_err());
        let mut twice = lines.clone();
        twice.insert(lines.len() - 1, dropped);
        assert!(parse(twice.join("\n").as_bytes()).is_err());
    }

    #[test]
    fn discard_removes_the_partial_and_keeps_the_old_take() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("_main.take");
        std::fs::write(&path, "old").unwrap();
        let mut w = JsonlTakeStore
            .create(&path, &header(SystemTime::now()))
            .unwrap();
        w.append(&exchange(0)).unwrap();
        w.discard().unwrap();
        assert!(!with_suffix(&path, ".partial").exists());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "old");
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
        let take = |lines: &[&str]| parse(format!("{}\n", lines.join("\n")).as_bytes());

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
    }
}
