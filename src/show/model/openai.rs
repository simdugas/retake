//! The OpenAI Chat Completions API in the view model (decision log row OA14): requests,
//! completions and streamed chunks become the same messages and blocks as Anthropic's,
//! so the renderer shows both alike.

use super::{ApiError, Block, Message, MessagesRequest, Payload, Source, Usage, str_at};
use crate::exchange::Provider;
use serde_json::Value;
use std::collections::BTreeMap;

/// A Chat Completions request: `system` and `developer` messages become the system
/// prompt, the others the conversation.
pub(super) fn request(json: &Value, path: &str) -> Option<MessagesRequest> {
    if !path.ends_with("/chat/completions") {
        return None;
    }
    let all = json.get("messages")?.as_array()?;
    let (system, rest): (Vec<&Value>, Vec<&Value>) = all.iter().partition(|m| {
        matches!(
            m.get("role").and_then(Value::as_str),
            Some("system" | "developer")
        )
    });
    let system: Vec<String> = system.iter().map(|m| text_of(m.get("content"))).collect();
    let messages: Vec<Message> = rest.into_iter().map(message).collect();
    Some(MessagesRequest {
        model: str_at(json, "model"),
        system: (!system.is_empty()).then(|| system.join("\n")),
        tools: json
            .get("tools")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|t| {
                t.pointer("/function/name")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
                    .or_else(|| str_at(t, "type"))
            })
            .collect(),
        stream: json.get("stream").and_then(Value::as_bool) == Some(true),
        new_from: super::first_new_message(&messages),
        messages,
    })
}

/// A non-streamed response body: an error, a completion, or neither.
pub(super) fn response(json: &Value) -> Option<Payload> {
    if let Some(e) = error(json) {
        return Some(Payload::Error(e));
    }
    if str_at(json, "object").as_deref() != Some("chat.completion") {
        return None;
    }
    let choice = json.get("choices")?.as_array()?.first()?;
    let mut m = message(choice.get("message").unwrap_or(&Value::Null));
    m.id = str_at(json, "id");
    m.model = str_at(json, "model");
    m.stop_reason = str_at(choice, "finish_reason");
    m.usage = json.get("usage").filter(|u| u.is_object()).map(usage);
    Some(Payload::Message(m))
}

/// The error in a body or a stream chunk: `{"error": {"message", "type", "code"}}`, named
/// by the kind Retake classifies it by.
pub(super) fn error(json: &Value) -> Option<ApiError> {
    let e = json.get("error").filter(|e| e.is_object())?;
    Some(ApiError {
        kind: (Provider::OpenAi.spec().body_error)(json).unwrap_or_default(),
        message: str_at(e, "message").unwrap_or_default(),
    })
}

/// One tool call as it is assembled from stream chunks.
#[derive(Default)]
struct Call {
    id: Option<String>,
    name: String,
    arguments: String,
}

/// The message a stream's chunks build, from their first choice, and the errors they
/// carried. Tool-call fragments are joined by their `index`.
pub(super) fn stream(events: &[&Value]) -> (Option<Message>, Vec<ApiError>) {
    let mut assembled: Option<Message> = None;
    let (mut text, mut refusal) = (String::new(), String::new());
    let mut calls: BTreeMap<u64, Call> = BTreeMap::new();
    let mut errors = Vec::new();
    for data in events.iter().filter_map(|e| e.get("data")) {
        if let Some(e) = error(data) {
            errors.push(e);
            continue;
        }
        if str_at(data, "object").as_deref() != Some("chat.completion.chunk") {
            continue;
        }
        let m = assembled.get_or_insert_with(|| Message {
            role: "assistant".to_owned(),
            id: str_at(data, "id"),
            model: str_at(data, "model"),
            ..Message::default()
        });
        if let Some(u) = data.get("usage").filter(|u| u.is_object()) {
            m.usage = Some(usage(u));
        }
        let first = data.get("choices").and_then(Value::as_array).and_then(|c| {
            c.iter()
                .find(|c| c.get("index").and_then(Value::as_u64) == Some(0))
        });
        let Some(choice) = first else {
            continue;
        };
        if let Some(reason) = str_at(choice, "finish_reason") {
            m.stop_reason = Some(reason);
        }
        let Some(delta) = choice.get("delta") else {
            continue;
        };
        if let Some(role) = str_at(delta, "role") {
            m.role = role;
        }
        text.push_str(&str_at(delta, "content").unwrap_or_default());
        refusal.push_str(&str_at(delta, "refusal").unwrap_or_default());
        for c in delta
            .get("tool_calls")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            let call = calls
                .entry(c.get("index").and_then(Value::as_u64).unwrap_or_default())
                .or_default();
            if let Some(id) = str_at(c, "id") {
                call.id = Some(id);
            }
            if let Some(f) = c.get("function") {
                call.name.push_str(&str_at(f, "name").unwrap_or_default());
                call.arguments
                    .push_str(&str_at(f, "arguments").unwrap_or_default());
            }
        }
    }
    if let Some(m) = assembled.as_mut() {
        if !text.is_empty() {
            m.blocks.push(Block::Text(text));
        }
        if !refusal.is_empty() {
            m.blocks.push(Block::Refusal(refusal));
        }
        m.blocks.extend(calls.into_values().map(|c| Block::ToolUse {
            id: c.id,
            name: c.name,
            input: arguments(&c.arguments),
        }));
    }
    (assembled, errors)
}

/// A request or response message. A `tool` message becomes a tool result.
fn message(v: &Value) -> Message {
    let role = str_at(v, "role").unwrap_or_default();
    let mut blocks = Vec::new();
    if role == "tool" {
        blocks.push(Block::ToolResult {
            tool_use_id: str_at(v, "tool_call_id"),
            is_error: false,
            content: content(v.get("content")),
        });
    } else {
        blocks.extend(content(v.get("content")));
    }
    if let Some(r) = str_at(v, "refusal") {
        blocks.push(Block::Refusal(r));
    }
    for call in v
        .get("tool_calls")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let f = call.get("function").unwrap_or(&Value::Null);
        blocks.push(Block::ToolUse {
            id: str_at(call, "id"),
            name: str_at(f, "name").unwrap_or_default(),
            input: arguments(&str_at(f, "arguments").unwrap_or_default()),
        });
    }
    Message {
        role,
        blocks,
        ..Message::default()
    }
}

/// Tool-call arguments, a string holding JSON: parsed, or kept as the string when they
/// are not JSON.
fn arguments(text: &str) -> Value {
    serde_json::from_str(text).unwrap_or_else(|_| Value::String(text.to_owned()))
}

fn content(v: Option<&Value>) -> Vec<Block> {
    match v {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::String(s)) => vec![Block::Text(s.clone())],
        Some(Value::Array(parts)) => parts.iter().map(part).collect(),
        Some(other) => vec![Block::Other {
            kind: String::new(),
            value: other.clone(),
        }],
    }
}

fn part(v: &Value) -> Block {
    let kind = str_at(v, "type").unwrap_or_default();
    match kind.as_str() {
        "text" => Block::Text(str_at(v, "text").unwrap_or_default()),
        "refusal" => Block::Refusal(str_at(v, "refusal").unwrap_or_default()),
        "image_url" => Block::Media {
            kind: "image".to_owned(),
            title: None,
            source: url_source(
                v.pointer("/image_url/url")
                    .and_then(Value::as_str)
                    .unwrap_or_default(),
            ),
        },
        "file" => match v.pointer("/file/file_id").and_then(Value::as_str) {
            Some(id) => Block::Media {
                kind: "file".to_owned(),
                title: v
                    .pointer("/file/filename")
                    .and_then(Value::as_str)
                    .map(str::to_owned),
                source: Source::File(id.to_owned()),
            },
            None => Block::Other {
                kind,
                value: v.clone(),
            },
        },
        _ => Block::Other {
            kind,
            value: v.clone(),
        },
    }
}

/// A URL, or for a `data:` URL its media type and size, never the data itself.
fn url_source(url: &str) -> Source {
    let Some(data) = url.strip_prefix("data:") else {
        return Source::Url(url.to_owned());
    };
    let (meta, payload) = data.split_once(',').unwrap_or((data, ""));
    Source::Inline {
        media_type: meta.trim_end_matches(";base64").to_owned(),
        bytes: super::base64_len(payload),
    }
}

/// The text of a `system` or `developer` message's content.
fn text_of(v: Option<&Value>) -> String {
    match v {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Array(parts)) => parts
            .iter()
            .filter_map(|p| str_at(p, "text"))
            .collect::<Vec<_>>()
            .join("\n"),
        None | Some(Value::Null) => String::new(),
        Some(other) => other.to_string(),
    }
}

fn usage(v: &Value) -> Usage {
    let n = |p: &str| v.pointer(p).and_then(Value::as_u64);
    Usage {
        input: n("/prompt_tokens"),
        output: n("/completion_tokens"),
        cache_read: n("/prompt_tokens_details/cached_tokens"),
        cache_write: None,
    }
}
