//! The OpenAI Chat Completions API (decision round OA, 2026-12-22).

use super::{Credential, ProviderSpec, StreamEnding};
use crate::errors::ErrorClass;
use crate::exchange::Provider;
use crate::matcher::select::{Region, Regions};
use crate::resource::Endpoint;
use serde_json::{Value, json};

pub static SPEC: ProviderSpec = ProviderSpec {
    prefix: "openai",
    name: "OpenAI",
    base_url_env: "OPENAI_BASE_URL",
    api_key_env: "OPENAI_API_KEY",
    default_url: "https://api.openai.com/v1",
    base_path: "/v1",
    request_headers: &[
        "accept",
        "content-type",
        "content-encoding",
        "openai-beta",
        "openai-organization",
        "openai-project",
    ],
    response_headers: &[
        "content-type",
        "content-encoding",
        "x-request-id",
        "retry-after",
        "retry-after-ms",
        "location",
        "openai-processing-ms",
        "openai-version",
        "x-ratelimit-limit-requests",
        "x-ratelimit-limit-tokens",
        "x-ratelimit-remaining-requests",
        "x-ratelimit-remaining-tokens",
        "x-ratelimit-reset-requests",
        "x-ratelimit-reset-tokens",
        "x-ratelimit-limit-project-tokens",
        "x-ratelimit-remaining-project-tokens",
        "x-ratelimit-reset-project-tokens",
    ],
    request_id_header: "x-request-id",
    beta_headers: &["openai-beta"],
    version_headers: &[],
    regions,
    embedded_json_regions: &[Region::ToolResults, Region::ToolCallArgs],
    stream_ending,
    error_class,
    stream_error,
    body_error,
    error_body,
    resources: &RESOURCES,
    credentials: &[Credential {
        env: "OPENAI_API_KEY",
        header: "authorization",
        bearer: true,
    }],
    reap_headers: &[],
    env_headers: &[
        ("OPENAI_ORG_ID", "openai-organization"),
        ("OPENAI_PROJECT_ID", "openai-project"),
    ],
};

/// The resources Retake tracks (decision log row OA12; API reference, checked
/// 2026-12-23): files, uploaded with `POST /v1/files` and deleted with
/// `DELETE /v1/files/{file_id}`. Batches can be cancelled but never deleted, so they are
/// not tracked; their input and output files are files.
static RESOURCES: [Endpoint; 1] = [Endpoint {
    provider: Provider::OpenAi,
    kind: "file",
    create: ("POST", "/v1/files"),
    delete: ("DELETE", "/v1/files/{id}"),
    cancel: None,
}];

/// Regions of a Chat Completions body:
///
/// - `system`: the `content` of `system` and `developer` messages.
/// - `user_messages`: the `content` of `user` messages.
/// - `assistant_messages`: the `content` and `refusal` of `assistant` messages.
/// - `tool_call_args`: the `function.arguments` of an assistant message's `tool_calls`,
///   a string holding JSON.
/// - `tool_results`: the `content` of `tool` messages.
/// - `tool_definitions`: the `tools` array.
///
/// The deprecated `functions`, `function_call` and `role: "function"` have no region;
/// raw paths reach them.
fn regions(body: &Value) -> Regions {
    let mut out = Vec::new();
    let at = |segs: &[&str]| segs.iter().map(|s| s.to_string()).collect::<Vec<_>>();
    if body.get("tools").is_some() {
        out.push((Region::ToolDefinitions, at(&["tools"])));
    }
    let messages = body.get("messages").and_then(Value::as_array);
    for (i, m) in messages.into_iter().flatten().enumerate() {
        let i = i.to_string();
        let region = match m.get("role").and_then(Value::as_str) {
            Some("system" | "developer") => Region::System,
            Some("user") => Region::UserMessages,
            Some("assistant") => Region::AssistantMessages,
            Some("tool") => Region::ToolResults,
            _ => continue,
        };
        if m.get("content").is_some() {
            out.push((region, at(&["messages", &i, "content"])));
        }
        if region != Region::AssistantMessages {
            continue;
        }
        if m.get("refusal").is_some() {
            out.push((region, at(&["messages", &i, "refusal"])));
        }
        let calls = m.get("tool_calls").and_then(Value::as_array);
        for (j, call) in calls.into_iter().flatten().enumerate() {
            if call
                .get("function")
                .and_then(|f| f.get("arguments"))
                .is_some()
            {
                let j = j.to_string();
                out.push((
                    Region::ToolCallArgs,
                    at(&["messages", &i, "tool_calls", &j, "function", "arguments"]),
                ));
            }
        }
    }
    Regions::new(out)
}

/// Error types and codes Retake classifies, from the error-codes guide (checked
/// 2026-12-22). Anything else is transient, like an error the provider has not
/// documented yet.
const CLASSES: &[(&str, ErrorClass)] = &[
    ("insufficient_quota", ErrorClass::Account),
    ("invalid_api_key", ErrorClass::Account),
    ("account_deactivated", ErrorClass::Account),
    ("billing_hard_limit_reached", ErrorClass::Account),
    ("credit_balance_exhausted", ErrorClass::Account),
    ("organization_spend_limit_exceeded", ErrorClass::Account),
    ("project_spend_limit_exceeded", ErrorClass::Account),
    ("api_key_spend_limit_exceeded", ErrorClass::Account),
    ("organization_usage_limit_exceeded", ErrorClass::Account),
    ("invalid_request_error", ErrorClass::Kept),
    ("model_not_found", ErrorClass::Kept),
    ("context_length_exceeded", ErrorClass::Kept),
];

fn error_class(kind: &str) -> ErrorClass {
    CLASSES
        .iter()
        .find(|(name, _)| *name == kind)
        .map_or(ErrorClass::Transient, |(_, class)| *class)
}

/// The kind of an `error` object: its `code` when Retake classifies that code (a
/// `429` with `insufficient_quota` is an account error), else its `type`.
fn kind(error: &Value) -> Option<String> {
    let field = |name: &str| error.get(name).and_then(Value::as_str);
    let classified = |k: &&str| CLASSES.iter().any(|(name, _)| name == k);
    field("code")
        .filter(classified)
        .or_else(|| field("type"))
        .map(str::to_owned)
}

static DONE: StreamEnding = StreamEnding {
    name: "[DONE]",
    is_ending: |data| data == "[DONE]",
};

static RESPONSE_FINISHED: StreamEnding = StreamEnding {
    name: "response.completed",
    is_ending: |data| {
        serde_json::from_str::<Value>(data).is_ok_and(|event| {
            matches!(
                event.get("type").and_then(Value::as_str),
                Some("response.completed" | "response.incomplete" | "response.failed")
            )
        })
    },
};

/// Completions streams end with `data: [DONE]`; Responses API streams end with an event
/// for the finished response instead (decision log row RSE1).
fn stream_ending(path: &str) -> Option<&'static StreamEnding> {
    match path {
        "/v1/chat/completions" | "/v1/completions" => Some(&DONE),
        "/v1/responses" => Some(&RESPONSE_FINISHED),
        _ if path.starts_with("/v1/responses/") => Some(&RESPONSE_FINISHED),
        _ => None,
    }
}

/// The kind of the error a stream event reports, or `"unknown"` when it names none:
///
/// - an event whose data is a JSON object with an `error` member, as the SDKs detect
///   them: its [`kind`];
/// - the Responses API's `response.failed` event: the [`kind`] of its response's `error`,
///   else that error's `code`;
/// - the Responses API's `error` event, which holds the `code` itself.
fn stream_error(_event: Option<&str>, data: Option<&str>) -> Option<String> {
    let value = serde_json::from_str::<Value>(data?).ok()?;
    let code = |error: &Value| Some(error.get("code")?.as_str()?.to_owned());
    let found = match value.get("error").filter(|e| !e.is_null()) {
        Some(error) => kind(error),
        None => match value.get("type").and_then(Value::as_str)? {
            "error" => code(&value),
            "response.failed" => value
                .get("response")
                .and_then(|r| r.get("error"))
                .and_then(|e| kind(e).or_else(|| code(e))),
            _ => return None,
        },
    };
    Some(found.unwrap_or_else(|| "unknown".to_owned()))
}

/// The kind ([`kind`]) of the body's `error` object.
fn body_error(body: &Value) -> Option<String> {
    kind(body.get("error")?)
}

fn error_body(error_type: &str, message: &str) -> Value {
    json!({
        "error": {
            "message": message,
            "type": error_type,
            "param": null,
            "code": error_type,
        },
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
    fn maps_chat_completions_onto_regions() {
        let body = json!({
            "tools": [{"type": "function", "function": {"name": "t"}}],
            "messages": [
                {"role": "system", "content": "s"},
                {"role": "developer", "content": [{"type": "text", "text": "d"}]},
                {"role": "user", "content": "hi"},
                {"role": "assistant", "content": null, "refusal": "no", "tool_calls": [
                    {"id": "call_1", "type": "function",
                     "function": {"name": "t", "arguments": "{\"q\":1}"}}
                ]},
                {"role": "tool", "tool_call_id": "call_1", "content": "r"},
                {"role": "function", "name": "f", "content": "old"}
            ]
        });
        let r = regions(&body);
        let sel = |s: &str, path: &str| Selector::parse(s).unwrap().covers(&p(path), &r);
        assert!(sel("system", "/messages/0/content"));
        assert!(sel("system", "/messages/1/content/0/text"));
        assert!(sel("user_messages", "/messages/2/content"));
        assert!(sel("assistant_messages", "/messages/3/content"));
        assert!(sel("assistant_messages", "/messages/3/refusal"));
        assert!(!sel(
            "assistant_messages",
            "/messages/3/tool_calls/0/function/arguments"
        ));
        assert!(sel(
            "tool_call_args",
            "/messages/3/tool_calls/0/function/arguments"
        ));
        assert!(!sel(
            "tool_call_args",
            "/messages/3/tool_calls/0/function/name"
        ));
        assert!(sel("tool_results", "/messages/4/content"));
        assert!(!sel("tool_results", "/messages/4/tool_call_id"));
        assert!(
            !sel("user_messages", "/messages/5/content"),
            "deprecated role"
        );
        assert!(sel("tool_definitions", "/tools/0/function/name"));
    }

    #[test]
    fn classifies_codes_before_types() {
        use ErrorClass::*;
        let body =
            |t: &str, code: Value| json!({"error": {"message": "m", "type": t, "code": code}});
        for (t, code, want_kind, want) in [
            (
                "insufficient_quota",
                json!("insufficient_quota"),
                "insufficient_quota",
                Account,
            ),
            (
                "invalid_request_error",
                json!("invalid_api_key"),
                "invalid_api_key",
                Account,
            ),
            (
                "requests",
                json!("credit_balance_exhausted"),
                "credit_balance_exhausted",
                Account,
            ),
            (
                "invalid_request_error",
                json!("model_not_found"),
                "model_not_found",
                Kept,
            ),
            (
                "invalid_request_error",
                json!("invalid_value"),
                "invalid_request_error",
                Kept,
            ),
            (
                "invalid_request_error",
                json!(null),
                "invalid_request_error",
                Kept,
            ),
            (
                "rate_limit_error",
                json!("slow_down"),
                "rate_limit_error",
                Transient,
            ),
            (
                "service_unavailable_error",
                json!("server_is_overloaded"),
                "service_unavailable_error",
                Transient,
            ),
            ("server_error", json!(null), "server_error", Transient),
        ] {
            let kind = body_error(&body(t, code)).unwrap();
            assert_eq!(kind, want_kind, "{t}");
            assert_eq!(error_class(&kind), want, "{t}");
        }
        assert_eq!(body_error(&json!({"error": {"message": "m"}})), None);
        assert_eq!(body_error(&json!({"message": "m"})), None);
    }

    #[test]
    fn finds_errors_in_stream_data() {
        let quota =
            r#"{"error":{"message":"m","type":"insufficient_quota","code":"insufficient_quota"}}"#;
        assert_eq!(
            stream_error(None, Some(quota)).as_deref(),
            Some("insufficient_quota")
        );
        assert_eq!(
            stream_error(None, Some(r#"{"error":{}}"#)).as_deref(),
            Some("unknown")
        );
        assert_eq!(stream_error(None, Some(r#"{"error":null,"id":"c"}"#)), None);
        assert_eq!(stream_error(None, Some(r#"{"id":"c","choices":[]}"#)), None);
        assert_eq!(stream_error(None, Some("[DONE]")), None);
        assert_eq!(stream_error(Some("error"), None), None);
    }

    #[test]
    fn finds_errors_in_responses_streams() {
        let e = |data: &str| stream_error(None, Some(data));
        let failed = |error: &str| {
            e(&format!(
                r#"{{"type":"response.failed","response":{{"status":"failed","error":{error}}}}}"#
            ))
        };
        assert_eq!(
            failed(r#"{"code":"server_error","message":"m"}"#).as_deref(),
            Some("server_error")
        );
        assert_eq!(
            failed(r#"{"code":"insufficient_quota","type":"requests"}"#).as_deref(),
            Some("insufficient_quota")
        );
        assert_eq!(failed("null").as_deref(), Some("unknown"));
        assert_eq!(
            e(r#"{"type":"error","code":"rate_limit_exceeded","message":"m"}"#).as_deref(),
            Some("rate_limit_exceeded")
        );
        assert_eq!(
            e(r#"{"type":"error","code":null,"message":"m"}"#).as_deref(),
            Some("unknown")
        );
        assert_eq!(
            e(r#"{"type":"response.completed","response":{"error":null}}"#),
            None
        );
    }

    #[test]
    fn each_endpoint_has_its_own_stream_ending() {
        let ends = |path: &str, data: &str| stream_ending(path).map(|e| (e.is_ending)(data));
        for path in ["/v1/chat/completions", "/v1/completions"] {
            assert_eq!(ends(path, "[DONE]"), Some(true), "{path}");
            assert_eq!(ends(path, r#"{"choices":[]}"#), Some(false), "{path}");
        }
        for path in ["/v1/responses", "/v1/responses/resp_1"] {
            for kind in ["completed", "incomplete", "failed"] {
                let data = format!(r#"{{"type":"response.{kind}"}}"#);
                assert_eq!(ends(path, &data), Some(true), "{path} {kind}");
            }
            let delta = r#"{"type":"response.output_text.delta","delta":"response.completed"}"#;
            assert_eq!(ends(path, delta), Some(false), "{path}");
        }
        assert_eq!(ends("/v1/images/generations", "{}"), None);
    }

    #[test]
    fn error_bodies_are_openai_shaped() {
        let body = error_body("retake_no_match", "nope");
        assert_eq!(body["error"]["message"], "nope");
        assert_eq!(body["error"]["type"], "retake_no_match");
        assert_eq!(body["error"]["code"], "retake_no_match");
        assert!(body["error"]["param"].is_null());
        assert_eq!(body_error(&body).as_deref(), Some("retake_no_match"));
    }
}
