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
//! Bodies that parse as JSON are stored as JSON values (`body`), so key order and
//! whitespace are not preserved but values are, numbers included (serde_json's
//! `arbitrary_precision` keeps their original text). Other UTF-8 bodies are stored as
//! `body_text`; an empty body has neither key. Bodies that are not UTF-8 are refused
//! (ADR 0005 item 9 says unscannable content is withheld; withholding is a later slice).

use super::{Take, TakeFooter, TakeHeader, TakeStore, TakeWriter};
use crate::exchange::{Exchange, Headers, Provider, Request, Response};
use anyhow::{Context, bail};
use bytes::Bytes;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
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
        #[serde(flatten)]
        body: StoredBody,
    },
    Footer {
        run_exit: i32,
    },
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
}

impl JsonlTakeWriter {
    fn write_line(&mut self, record: &Record) -> anyhow::Result<()> {
        // Serialize first so a failure never leaves half a line behind.
        let mut line = serde_json::to_vec(record)?;
        line.push(b'\n');
        self.out.write_all(&line)?;
        Ok(())
    }
}

impl TakeWriter for JsonlTakeWriter {
    fn append(&mut self, exchange: &Exchange) -> anyhow::Result<()> {
        let index = self.next_exchange;
        let Exchange { request, response } = exchange;
        let request_record = Record::Request {
            exchange: index,
            provider: request.provider.prefix().to_owned(),
            method: request.method.clone(),
            path: request.path.clone(),
            query: request.query.clone(),
            headers: request.headers.clone(),
            body: StoredBody::encode(&request.body).context("request")?,
        };
        let response_record = Record::Response {
            exchange: index,
            status: response.status,
            headers: response.headers.clone(),
            body: StoredBody::encode(&response.body).context("response")?,
        };
        self.write_line(&request_record)?;
        self.write_line(&response_record)?;
        // Hand the bytes to the OS now: a crash of retake loses nothing appended so far.
        self.out.flush()?;
        self.next_exchange += 1;
        Ok(())
    }

    /// Appends the footer, syncs the `.partial` to disk and renames it over `<path>`
    /// (ADR 0003 item 2).
    fn finish(mut self: Box<Self>, run_exit: i32) -> anyhow::Result<()> {
        self.write_line(&Record::Footer { run_exit })?;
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
/// trailing exchange whose response never made it to disk. Any other bad line, or any
/// record after the footer, is an error.
fn parse(mut reader: impl BufRead) -> anyhow::Result<Take> {
    let mut header = None;
    let mut requests: BTreeMap<usize, Request> = BTreeMap::new();
    let mut responses: BTreeMap<usize, Response> = BTreeMap::new();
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
                body,
            } => {
                let response = Response {
                    status,
                    headers,
                    body: body.decode().with_context(|| format!("line {number}"))?,
                };
                if responses.insert(exchange, response).is_some() {
                    bail!("line {number}: duplicate response for exchange {exchange}");
                }
            }
            Record::Footer { run_exit } => footer = Some(TakeFooter { run_exit }),
        }
        if header.is_none() {
            bail!("line 1 is not a header record");
        }
    }

    let header = header.context("take is empty (no header record)")?;
    let mut exchanges = Vec::with_capacity(requests.len());
    let last = requests.keys().next_back().copied();
    for (index, request) in requests {
        match responses.remove(&index) {
            Some(response) => exchanges.push(Exchange { request, response }),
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
    })
}

/// `2026-12-04T10:00:00.123Z` (UTC, millisecond precision).
fn format_time(t: SystemTime) -> anyhow::Result<String> {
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
                body: Bytes::from(format!(r#"{{"id":"msg_{n}","content":[]}}"#)),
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
        w.finish(3).unwrap();

        assert!(!with_suffix(&path, ".partial").exists());
        let take = store.load(&path).unwrap();
        assert_eq!(take.header.recorded_at, at);
        assert_eq!(take.header.test_id, None);
        assert_eq!(take.footer, Some(TakeFooter { run_exit: 3 }));
        assert_eq!(take.exchanges.len(), 2);
        for (i, got) in take.exchanges.iter().enumerate() {
            let want = exchange(i as u32);
            assert_eq!(got.request.headers, want.request.headers);
            assert_eq!(got.response.headers, want.response.headers);
            assert_eq!(json(&got.request.body), json(&want.request.body));
            assert_eq!(json(&got.response.body), json(&want.response.body));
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
        w.finish(0).unwrap();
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
        w.finish(0).unwrap();
        assert_ne!(std::fs::read_to_string(&path).unwrap(), "old");
    }

    #[test]
    fn footer_is_last_line_and_marks_completion() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("_main.take");
        let mut w = JsonlTakeStore
            .create(&path, &header(SystemTime::now()))
            .unwrap();
        w.append(&exchange(0)).unwrap();
        w.finish(5).unwrap();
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
