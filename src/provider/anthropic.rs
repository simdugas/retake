//! The Anthropic Messages API.

use super::{Credential, ProviderSpec};
use crate::errors::ErrorClass;
use crate::exchange::Provider;
use crate::matcher::select::{Region, Regions};
use crate::resource::Endpoint;
use serde_json::{Value, json};

pub static SPEC: ProviderSpec = ProviderSpec {
    prefix: "anthropic",
    name: "Anthropic",
    base_url_env: "ANTHROPIC_BASE_URL",
    api_key_env: "ANTHROPIC_API_KEY",
    default_url: "https://api.anthropic.com",
    base_path: "",
    request_headers: &[
        "accept",
        "content-type",
        "anthropic-version",
        "anthropic-beta",
        "content-encoding",
    ],
    response_headers: &[
        "content-type",
        "content-encoding",
        "request-id",
        "retry-after",
        "location",
    ],
    request_id_header: "request-id",
    beta_headers: &["anthropic-beta"],
    version_headers: &["anthropic-version"],
    regions,
    embedded_json_regions: &[Region::ToolResults],
    stream_terminator: None,
    error_class,
    stream_error,
    body_error,
    error_body,
    resources: &RESOURCES,
    credentials: &[
        Credential {
            env: "ANTHROPIC_API_KEY",
            header: "x-api-key",
            bearer: false,
        },
        Credential {
            env: "ANTHROPIC_AUTH_TOKEN",
            header: "authorization",
            bearer: true,
        },
    ],
    reap_headers: &[("anthropic-version", "2023-06-01")],
    env_headers: &[],
};

/// The resources Retake tracks (Anthropic API reference, checked 2026-12-05):
///
/// - Files API: `POST /v1/files` uploads (multipart), `DELETE /v1/files/{file_id}`
///   deletes (`{"id":…,"type":"file_deleted"}`).
/// - Message Batches: `POST /v1/messages/batches` creates, `DELETE
///   /v1/messages/batches/{id}` deletes a batch that has ended processing; one still in
///   progress must first be cancelled with `POST /v1/messages/batches/{id}/cancel`.
static RESOURCES: [Endpoint; 2] = [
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

/// Regions of a Messages API body:
///
/// - `system`: the `system` field (a string or text blocks).
/// - `user_messages` / `assistant_messages`: `content` of messages with that role,
///   when it is a string, else each content block except `tool_result` (user) and
///   `tool_use` (assistant).
/// - `tool_results`: the `content` of `tool_result` blocks.
/// - `tool_call_args`: the `input` of `tool_use` blocks.
/// - `tool_definitions`: the `tools` array.
fn regions(body: &Value) -> Regions {
    let mut out = Vec::new();
    let at = |segs: &[&str]| segs.iter().map(|s| s.to_string()).collect::<Vec<_>>();
    if body.get("system").is_some() {
        out.push((Region::System, at(&["system"])));
    }
    if body.get("tools").is_some() {
        out.push((Region::ToolDefinitions, at(&["tools"])));
    }
    let messages = body.get("messages").and_then(Value::as_array);
    for (i, m) in messages.into_iter().flatten().enumerate() {
        let i = i.to_string();
        let (text_region, special, special_field, special_region) =
            match m.get("role").and_then(Value::as_str) {
                Some("user") => (
                    Region::UserMessages,
                    "tool_result",
                    "content",
                    Region::ToolResults,
                ),
                Some("assistant") => (
                    Region::AssistantMessages,
                    "tool_use",
                    "input",
                    Region::ToolCallArgs,
                ),
                _ => continue,
            };
        match m.get("content") {
            Some(Value::Array(blocks)) => {
                for (j, b) in blocks.iter().enumerate() {
                    let j = j.to_string();
                    if b.get("type").and_then(Value::as_str) == Some(special) {
                        out.push((
                            special_region,
                            at(&["messages", &i, "content", &j, special_field]),
                        ));
                    } else {
                        out.push((text_region, at(&["messages", &i, "content", &j])));
                    }
                }
            }
            Some(_) => out.push((text_region, at(&["messages", &i, "content"]))),
            None => {}
        }
    }
    Regions::new(out)
}

/// Types not listed are transient, like an error the provider has not documented yet.
fn error_class(kind: &str) -> ErrorClass {
    match kind {
        "authentication_error" | "permission_error" | "billing_error" => ErrorClass::Account,
        "invalid_request_error" | "not_found_error" | "request_too_large" => ErrorClass::Kept,
        _ => ErrorClass::Transient,
    }
}

/// An `error` event, or an event whose data has `"type": "error"`: its `error.type`, or
/// `"unknown"` when it has none.
fn stream_error(event: Option<&str>, data: Option<&str>) -> Option<String> {
    let value = data.and_then(|d| serde_json::from_str::<Value>(d).ok());
    let typed = value.as_ref().and_then(|v| v.get("type")?.as_str()) == Some("error");
    if event != Some("error") && !typed {
        return None;
    }
    let kind = value
        .as_ref()
        .and_then(|v| v.get("error")?.get("type")?.as_str())
        .unwrap_or("unknown");
    Some(kind.to_owned())
}

/// The body's `error.type`.
fn body_error(body: &Value) -> Option<String> {
    Some(body.get("error")?.get("type")?.as_str()?.to_owned())
}

fn error_body(error_type: &str, message: &str) -> Value {
    json!({
        "type": "error",
        "error": { "type": error_type, "message": message },
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::matcher::select::Selector;

    fn p(s: &str) -> Vec<String> {
        s.split('/').skip(1).map(str::to_owned).collect()
    }

    #[test]
    fn maps_messages_onto_regions() {
        let body = json!({
            "system": [{"type": "text", "text": "s"}],
            "tools": [{"name": "t"}],
            "messages": [
                {"role": "user", "content": "hi"},
                {"role": "assistant", "content": [
                    {"type": "text", "text": "a"},
                    {"type": "tool_use", "id": "x", "name": "t", "input": {"q": 1}}
                ]},
                {"role": "user", "content": [
                    {"type": "tool_result", "tool_use_id": "x", "content": "r"},
                    {"type": "text", "text": "u"}
                ]}
            ]
        });
        let r = regions(&body);
        let sel = |s: &str, path: &str| Selector::parse(s).unwrap().covers(&p(path), &r);
        assert!(sel("system", "/system/0/text"));
        assert!(sel("user_messages", "/messages/0/content"));
        assert!(sel("user_messages", "/messages/2/content/1/text"));
        assert!(!sel("user_messages", "/messages/2/content/0/content"));
        assert!(sel("tool_results", "/messages/2/content/0/content"));
        assert!(!sel("tool_results", "/messages/2/content/0/tool_use_id"));
        assert!(sel("assistant_messages", "/messages/1/content/0/text"));
        assert!(sel("tool_call_args", "/messages/1/content/1/input/q"));
        assert!(!sel("assistant_messages", "/messages/1/content/1/input/q"));
        assert!(sel("tool_definitions", "/tools/0/name"));
        assert!(sel("all", "/model"));
        assert!(sel("/messages/*/content", "/messages/2/content/1/text"));
        assert!(!sel("/messages/*/role", "/messages/2/content"));
    }

    #[test]
    fn error_bodies_are_anthropic_shaped() {
        let body = error_body("retake_no_match", "nope");
        assert_eq!(body["type"], "error");
        assert_eq!(body["error"]["type"], "retake_no_match");
        assert_eq!(body["error"]["message"], "nope");
        assert_eq!(body_error(&body).as_deref(), Some("retake_no_match"));
    }
}
