//! The view model of `retake show`: what a take says, in terms of the conversation it
//! recorded, independent of how it is displayed.
//!
//! [`build`] turns a take's records into a [`TakeView`]. It keeps everything (nothing is
//! truncated or hidden here); renderers decide what to elide. The terminal renderer is
//! [`super::terminal`]; an HTML renderer would read the same model.
//!
//! The model is built from the records as stored, after [`crate::take::jsonl`] has
//! accepted the take, so it can show what the loaded [`Take`] leaves out: exchanges
//! dropped for a retry, streams that never ended, and blob references (never their
//! content).

mod openai;

use crate::exchange::Provider;
use crate::ls::Entry;
use crate::resource::ResourceRecord;
use crate::take::Take;
use crate::take::blobs::{BlobDir, BlobRef};
use serde_json::Value;
use std::collections::BTreeMap;

/// One take.
#[derive(Debug, Clone)]
pub struct TakeView {
    /// What `retake ls` says about it: test ID, recorded when and by which Retake,
    /// models, outcome or exit code, staleness.
    pub summary: Entry,
    /// `--allow-unscanned` media ranges it was recorded with.
    pub allow_unscanned: Vec<String>,
    /// Parts stored without being scanned, from the footer.
    pub unscanned: usize,
    /// In file order of their requests.
    pub exchanges: Vec<ExchangeView>,
    pub resources: Vec<ResourceRecord>,
    pub session: Option<Session>,
}

/// How a take relates to `_session.take` (ADR 0007 item 12).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Session {
    /// A test take whose requests contain these IDs from `_session.take`.
    Uses(Vec<String>),
    /// `_session.take` itself: the test takes (by test ID) whose requests contain its
    /// IDs.
    UsedBy(Vec<String>),
}

#[derive(Debug, Clone)]
pub struct ExchangeView {
    /// The exchange number in the take file.
    pub index: usize,
    /// The provider the request was sent to.
    pub provider: Provider,
    pub method: String,
    pub path: String,
    pub query: Option<String>,
    /// The provider's API version header, as name and value, when the request sent one.
    pub api_version: Option<(&'static str, String)>,
    pub request: Payload,
    /// `None` when the take has no response record for it.
    pub response: Option<ResponseView>,
    pub fate: Fate,
}

/// Whether replay serves the exchange.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fate {
    Replayed,
    /// Superseded by a successful retry (ADR 0003 item 4).
    Dropped {
        retried_by: usize,
    },
    /// A stream with no `stream_end`: still in flight when the recording stopped.
    Unfinished,
    /// No response record (an incomplete take).
    NoResponse,
}

#[derive(Debug, Clone)]
pub struct ResponseView {
    pub status: u16,
    pub request_id: Option<String>,
    pub payload: Payload,
}

/// A request or response body.
#[derive(Debug, Clone)]
pub enum Payload {
    Empty,
    /// A conversation request: Anthropic Messages or OpenAI Chat Completions.
    Request(MessagesRequest),
    /// A conversation response.
    Message(Message),
    /// An API error body.
    Error(ApiError),
    Stream(StreamView),
    /// Any other JSON body.
    Json(Value),
    Text(String),
    /// Not stored: Retake could not scan it.
    Withheld(Stored),
    /// Stored in a blob file, with `--allow-unscanned`.
    Blob(Stored),
    /// Stored inline as base64 by earlier builds: its size only.
    Base64 {
        bytes: usize,
    },
    Multipart(Vec<Part>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApiError {
    pub kind: String,
    pub message: String,
}

/// Content kept out of the take's text: withheld (hash only) or in a blob file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stored {
    pub media_type: String,
    pub bytes: u64,
    /// `sha256:<hex>`.
    pub sha256: String,
    /// For a blob: its file under `_blobs/`, and whether it is there.
    pub file: Option<(String, bool)>,
}

#[derive(Debug, Clone)]
pub struct Part {
    pub name: Option<String>,
    pub filename: Option<String>,
    pub media_type: Option<String>,
    pub content: Payload,
}

#[derive(Debug, Clone)]
pub struct MessagesRequest {
    pub model: Option<String>,
    pub system: Option<String>,
    pub tools: Vec<String>,
    pub stream: bool,
    pub messages: Vec<Message>,
    /// Messages from this index on are new in this request: those after the last
    /// assistant turn that a later message answers. Earlier ones repeat the history.
    pub new_from: usize,
}

#[derive(Debug, Clone, Default)]
pub struct Message {
    pub role: String,
    pub id: Option<String>,
    pub model: Option<String>,
    pub blocks: Vec<Block>,
    pub stop_reason: Option<String>,
    pub usage: Option<Usage>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Usage {
    pub input: Option<u64>,
    pub output: Option<u64>,
    pub cache_read: Option<u64>,
    pub cache_write: Option<u64>,
}

#[derive(Debug, Clone)]
pub enum Block {
    Text(String),
    Thinking {
        text: String,
        /// `redacted_thinking`: encrypted by the provider, no text.
        redacted: bool,
    },
    ToolUse {
        id: Option<String>,
        name: String,
        input: Value,
    },
    ToolResult {
        tool_use_id: Option<String>,
        is_error: bool,
        content: Vec<Block>,
    },
    /// The model declined to answer (OpenAI's `refusal`).
    Refusal(String),
    /// An image or document.
    Media {
        kind: String,
        title: Option<String>,
        source: Source,
    },
    Other {
        kind: String,
        value: Value,
    },
}

/// Where an image's or document's content is.
#[derive(Debug, Clone)]
pub enum Source {
    /// Text-like content, decoded (ADR 0009 item 7), or a plain-text document.
    Text {
        media_type: String,
        text: String,
    },
    Blob(Stored),
    Withheld(Stored),
    /// Base64 data inline (not written by current builds).
    Inline {
        media_type: String,
        bytes: usize,
    },
    File(String),
    Url(String),
    Other(Value),
}

/// A streamed response, assembled from its events.
#[derive(Debug, Clone)]
pub struct StreamView {
    /// The provider that sent the stream, which decides how its errors count.
    pub provider: Provider,
    pub events: usize,
    /// When the stream ended, from the response headers, in milliseconds.
    pub ended_ms: Option<u64>,
    pub end: StreamEnd,
    /// The message the events build, if they carried one.
    pub message: Option<Message>,
    /// `error` events.
    pub errors: Vec<ApiError>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StreamEnd {
    Complete,
    UpstreamError,
    ClientClosed,
    /// No `stream_end` record.
    Unfinished,
}

/// Builds the view of a take from its loaded form, its records (one JSON value per line,
/// in file order) and what `retake ls` says about it. `blobs` is where its blob files
/// are, to say whether each is present.
pub fn build(
    take: &Take,
    records: &[Value],
    summary: Entry,
    blobs: &BlobDir,
    session: Option<Session>,
) -> TakeView {
    let mut exchanges: BTreeMap<usize, Pending> = BTreeMap::new();
    let mut order = Vec::new();
    let mut dropped = BTreeMap::new();
    let mut unscanned = 0;
    for record in records {
        let n = record
            .get("exchange")
            .and_then(Value::as_u64)
            .and_then(|n| usize::try_from(n).ok());
        match (str_at(record, "type").as_deref(), n) {
            (Some("request"), Some(n)) => {
                order.push(n);
                exchanges.entry(n).or_default().request = Some(record);
            }
            (Some("response"), Some(n)) => exchanges.entry(n).or_default().response = Some(record),
            (Some("event"), Some(n)) => exchanges.entry(n).or_default().events.push(record),
            (Some("stream_end"), Some(n)) => exchanges.entry(n).or_default().end = Some(record),
            (Some("dropped"), Some(n)) => {
                if let Some(by) = record.get("retried_by").and_then(Value::as_u64) {
                    dropped.insert(n, by as usize);
                }
            }
            (Some("footer"), _) => {
                unscanned = record
                    .get("unscanned")
                    .and_then(Value::as_array)
                    .map_or(0, Vec::len);
            }
            _ => {}
        }
    }
    let exchanges = order
        .into_iter()
        .filter_map(|n| {
            let pending = exchanges.remove(&n)?;
            Some(exchange(n, &pending, dropped.get(&n).copied(), blobs))
        })
        .collect();
    TakeView {
        summary,
        allow_unscanned: records
            .first()
            .and_then(|h| h.get("allow_unscanned"))
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|r| r.as_str().map(str::to_owned))
            .collect(),
        unscanned,
        exchanges,
        resources: take.resources.clone(),
        session,
    }
}

#[derive(Default)]
struct Pending<'a> {
    request: Option<&'a Value>,
    response: Option<&'a Value>,
    events: Vec<&'a Value>,
    end: Option<&'a Value>,
}

fn exchange(index: usize, p: &Pending, dropped: Option<usize>, blobs: &BlobDir) -> ExchangeView {
    let request = p.request.expect("exchanges are created by their request");
    let headers = |r: &Value, name: &str| {
        r.get("headers")?.as_array()?.iter().find_map(|h| {
            let pair = h.as_array()?;
            (pair.first()?.as_str()? == name).then(|| pair.get(1)?.as_str().map(str::to_owned))?
        })
    };
    let provider = str_at(request, "provider")
        .and_then(|p| Provider::from_prefix(&p))
        .expect("the take reader accepts known providers only");
    let path = str_at(request, "path").unwrap_or_default();
    let response = p.response.map(|r| {
        let payload = if r.get("stream").and_then(Value::as_bool) == Some(true) {
            Payload::Stream(stream(provider, &p.events, p.end, blobs))
        } else {
            response_body(provider, r, blobs)
        };
        ResponseView {
            status: r
                .get("status")
                .and_then(Value::as_u64)
                .and_then(|s| u16::try_from(s).ok())
                .unwrap_or_default(),
            request_id: headers(r, provider.spec().request_id_header),
            payload,
        }
    });
    let fate = match (dropped, &response) {
        (Some(retried_by), _) => Fate::Dropped { retried_by },
        (None, None) => Fate::NoResponse,
        (None, Some(r)) => match &r.payload {
            Payload::Stream(s) if s.end == StreamEnd::Unfinished => Fate::Unfinished,
            _ => Fate::Replayed,
        },
    };
    let api_version = provider
        .spec()
        .version_headers
        .iter()
        .find_map(|&name| Some((name, headers(request, name)?)));
    ExchangeView {
        index,
        provider,
        method: str_at(request, "method").unwrap_or_default(),
        query: str_at(request, "query"),
        api_version,
        request: request_body(provider, request, &path, blobs),
        path,
        response,
        fate,
    }
}

fn body(record: &Value, blobs: &BlobDir) -> Option<Payload> {
    if let Some(text) = str_at(record, "body_text") {
        return Some(Payload::Text(text));
    }
    if let Some(w) = record.get("body_withheld") {
        return Some(Payload::Withheld(withheld(w)));
    }
    if let Some(b) = record.get("body_blob") {
        return Some(Payload::Blob(blob(b, blobs)));
    }
    if let Some(b) = str_at(record, "body_base64") {
        return Some(Payload::Base64 {
            bytes: base64_len(&b),
        });
    }
    if let Some(parts) = record.get("body_multipart").and_then(Value::as_array) {
        return Some(Payload::Multipart(
            parts.iter().map(|p| part(p, blobs)).collect(),
        ));
    }
    match record.get("body") {
        None => Some(Payload::Empty),
        Some(_) => None,
    }
}

fn first_new_message(messages: &[Message]) -> usize {
    let before_last = messages.len().saturating_sub(1);
    messages[..before_last]
        .iter()
        .rposition(|m| m.role == "assistant")
        .map_or(0, |i| i + 1)
}

fn request_body(provider: Provider, record: &Value, path: &str, blobs: &BlobDir) -> Payload {
    if let Some(p) = body(record, blobs) {
        return p;
    }
    let json = &record["body"];
    if provider == Provider::OpenAi {
        return openai::request(json, path)
            .map_or_else(|| Payload::Json(json.clone()), Payload::Request);
    }
    match json.get("messages").and_then(Value::as_array) {
        Some(messages) if path.ends_with("/messages") => {
            let messages: Vec<Message> = messages.iter().map(|m| message(m, blobs)).collect();
            let new_from = first_new_message(&messages);
            Payload::Request(MessagesRequest {
                model: str_at(json, "model"),
                system: json.get("system").map(system),
                tools: json
                    .get("tools")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .filter_map(|t| str_at(t, "name").or_else(|| str_at(t, "type")))
                    .collect(),
                stream: json.get("stream").and_then(Value::as_bool) == Some(true),
                messages,
                new_from,
            })
        }
        _ => Payload::Json(json.clone()),
    }
}

fn response_body(provider: Provider, record: &Value, blobs: &BlobDir) -> Payload {
    if let Some(p) = body(record, blobs) {
        return p;
    }
    let json = &record["body"];
    if provider == Provider::OpenAi {
        return openai::response(json).unwrap_or_else(|| Payload::Json(json.clone()));
    }
    if let Some(e) = api_error(json) {
        return Payload::Error(e);
    }
    if json.get("content").is_some_and(Value::is_array) && json.get("role").is_some() {
        return Payload::Message(message(json, blobs));
    }
    Payload::Json(json.clone())
}

fn api_error(json: &Value) -> Option<ApiError> {
    if str_at(json, "type").as_deref() != Some("error") {
        return None;
    }
    let error = json.get("error")?;
    Some(ApiError {
        kind: str_at(error, "type").unwrap_or_default(),
        message: str_at(error, "message").unwrap_or_default(),
    })
}

fn system(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Array(blocks) => blocks
            .iter()
            .filter_map(|b| str_at(b, "text"))
            .collect::<Vec<_>>()
            .join("\n"),
        other => other.to_string(),
    }
}

fn message(v: &Value, blobs: &BlobDir) -> Message {
    Message {
        role: str_at(v, "role").unwrap_or_default(),
        id: str_at(v, "id"),
        model: str_at(v, "model"),
        blocks: content(v.get("content"), blobs),
        stop_reason: str_at(v, "stop_reason"),
        usage: v.get("usage").map(usage),
    }
}

fn content(v: Option<&Value>, blobs: &BlobDir) -> Vec<Block> {
    match v {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::String(s)) => vec![Block::Text(s.clone())],
        Some(Value::Array(items)) => items.iter().map(|b| block(b, blobs)).collect(),
        Some(other) => vec![Block::Other {
            kind: String::new(),
            value: other.clone(),
        }],
    }
}

fn block(v: &Value, blobs: &BlobDir) -> Block {
    let kind = str_at(v, "type").unwrap_or_default();
    match kind.as_str() {
        "text" => Block::Text(str_at(v, "text").unwrap_or_default()),
        "thinking" => Block::Thinking {
            text: str_at(v, "thinking").unwrap_or_default(),
            redacted: false,
        },
        "redacted_thinking" => Block::Thinking {
            text: String::new(),
            redacted: true,
        },
        "tool_use" | "server_tool_use" | "mcp_tool_use" => Block::ToolUse {
            id: str_at(v, "id"),
            name: str_at(v, "name").unwrap_or_default(),
            input: v.get("input").cloned().unwrap_or(Value::Null),
        },
        k if k == "tool_result" || k.ends_with("_tool_result") => Block::ToolResult {
            tool_use_id: str_at(v, "tool_use_id"),
            is_error: v.get("is_error").and_then(Value::as_bool) == Some(true),
            content: content(v.get("content"), blobs),
        },
        "image" | "document" => Block::Media {
            title: str_at(v, "title"),
            source: source(v.get("source").unwrap_or(&Value::Null), blobs),
            kind,
        },
        _ => Block::Other {
            kind,
            value: v.clone(),
        },
    }
}

fn source(v: &Value, blobs: &BlobDir) -> Source {
    let media_type = str_at(v, "media_type").unwrap_or_default();
    match str_at(v, "type").as_deref() {
        Some("base64") => {
            if let Some(text) = str_at(v, "text") {
                Source::Text { media_type, text }
            } else if v.get("blob").is_some() {
                Source::Blob(blob(v, blobs))
            } else if v.get("withheld").is_some() {
                Source::Withheld(withheld(v))
            } else {
                Source::Inline {
                    media_type,
                    bytes: str_at(v, "data").map_or(0, |d| base64_len(&d)),
                }
            }
        }
        Some("text") => Source::Text {
            media_type,
            text: str_at(v, "data").unwrap_or_default(),
        },
        Some("file") => Source::File(str_at(v, "file_id").unwrap_or_default()),
        Some("url") => Source::Url(str_at(v, "url").unwrap_or_default()),
        _ => Source::Other(v.clone()),
    }
}

fn part(v: &Value, blobs: &BlobDir) -> Part {
    let content = if let Some(text) = str_at(v, "text") {
        Payload::Text(text)
    } else if v.get("blob").is_some() {
        Payload::Blob(blob(v, blobs))
    } else if v.get("withheld").is_some() {
        Payload::Withheld(withheld(v))
    } else {
        Payload::Empty
    };
    Part {
        name: str_at(v, "name"),
        filename: str_at(v, "filename"),
        media_type: str_at(v, "media_type"),
        content,
    }
}

fn withheld(v: &Value) -> Stored {
    Stored {
        media_type: str_at(v, "media_type").unwrap_or_default(),
        bytes: v.get("bytes").and_then(Value::as_u64).unwrap_or_default(),
        sha256: str_at(v, "withheld").unwrap_or_default(),
        file: None,
    }
}

fn blob(v: &Value, blobs: &BlobDir) -> Stored {
    let file = BlobRef::from_json(v).map(|r| {
        (
            format!("{}/{}", crate::take::blobs::DIR, r.file_name()),
            blobs.holds(&r),
        )
    });
    Stored {
        media_type: str_at(v, "media_type").unwrap_or_default(),
        bytes: v.get("bytes").and_then(Value::as_u64).unwrap_or_default(),
        sha256: str_at(v, "blob").unwrap_or_default(),
        file,
    }
}

fn usage(v: &Value) -> Usage {
    let n = |k| v.get(k).and_then(Value::as_u64);
    Usage {
        input: n("input_tokens"),
        output: n("output_tokens"),
        cache_read: n("cache_read_input_tokens"),
        cache_write: n("cache_creation_input_tokens"),
    }
}

impl Usage {
    fn merge(self, other: Usage) -> Usage {
        Usage {
            input: other.input.or(self.input),
            output: other.output.or(self.output),
            cache_read: other.cache_read.or(self.cache_read),
            cache_write: other.cache_write.or(self.cache_write),
        }
    }
}

fn stream(
    provider: Provider,
    events: &[&Value],
    end: Option<&Value>,
    blobs: &BlobDir,
) -> StreamView {
    let (message, errors) = match provider {
        Provider::Anthropic => anthropic_stream(events, blobs),
        Provider::OpenAi => openai::stream(events),
    };
    StreamView {
        provider,
        events: events.len(),
        ended_ms: end.and_then(|e| e.get("offset_ms")).and_then(Value::as_u64),
        end: match end.and_then(|e| str_at(e, "outcome")).as_deref() {
            None => StreamEnd::Unfinished,
            Some("complete") => StreamEnd::Complete,
            Some("client_closed") => StreamEnd::ClientClosed,
            Some(_) => StreamEnd::UpstreamError,
        },
        message,
        errors,
    }
}

/// The message a Messages API stream's events build, and its `error` events.
fn anthropic_stream(events: &[&Value], blobs: &BlobDir) -> (Option<Message>, Vec<ApiError>) {
    let mut assembled: Option<Message> = None;
    let mut blocks: BTreeMap<u64, (Block, String)> = BTreeMap::new();
    let mut errors = Vec::new();
    for event in events {
        let Some(data) = event.get("data") else {
            continue;
        };
        let index = data
            .get("index")
            .and_then(Value::as_u64)
            .unwrap_or_default();
        match str_at(data, "type").as_deref() {
            Some("message_start") => {
                let mut m = message(data.get("message").unwrap_or(&Value::Null), blobs);
                m.blocks.clear();
                assembled = Some(m);
            }
            Some("content_block_start") => {
                if let Some(b) = data.get("content_block") {
                    blocks.insert(index, (block(b, blobs), String::new()));
                }
            }
            Some("content_block_delta") => {
                let (Some((block, json)), Some(delta)) =
                    (blocks.get_mut(&index), data.get("delta"))
                else {
                    continue;
                };
                let piece = |k| str_at(delta, k).unwrap_or_default();
                match (str_at(delta, "type").as_deref(), block) {
                    (Some("text_delta"), Block::Text(text)) => text.push_str(&piece("text")),
                    (Some("thinking_delta"), Block::Thinking { text, .. }) => {
                        text.push_str(&piece("thinking"));
                    }
                    (Some("input_json_delta"), _) => json.push_str(&piece("partial_json")),
                    _ => {}
                }
            }
            Some("content_block_stop") => {
                if let Some((Block::ToolUse { input, .. }, json)) = blocks.get_mut(&index)
                    && !json.is_empty()
                {
                    *input = serde_json::from_str(json).unwrap_or(Value::String(json.clone()));
                }
            }
            Some("message_delta") => {
                if let Some(m) = assembled.as_mut() {
                    if let Some(reason) = data.pointer("/delta/stop_reason").and_then(Value::as_str)
                    {
                        m.stop_reason = Some(reason.to_owned());
                    }
                    if let Some(u) = data.get("usage") {
                        m.usage = Some(m.usage.unwrap_or_default().merge(usage(u)));
                    }
                }
            }
            Some("error") => errors.extend(api_error(data)),
            _ => {}
        }
    }
    if let Some(m) = assembled.as_mut() {
        m.blocks = blocks.into_values().map(|(b, _)| b).collect();
    }
    (assembled, errors)
}

fn str_at(v: &Value, key: &str) -> Option<String> {
    v.get(key).and_then(Value::as_str).map(str::to_owned)
}

fn base64_len(data: &str) -> usize {
    let data = data.trim_end();
    (data.len() / 4 * 3).saturating_sub(data.bytes().rev().take_while(|&b| b == b'=').count())
}
