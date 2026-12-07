//! An upstream redirect while recording (review finding M1): the proxy relays the 3xx to
//! the client and records it, and never follows it, so the API key and the body are not
//! sent to another origin. Through the real `retake` binary against two local
//! `wiremock` servers.
#![cfg(unix)]

use serde_json::{Value, json};
use std::path::Path;
use std::process::{Command, Stdio};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

const KEY: &str = "sk-ant-api03-abcdefghijklmnopqrstuvwxyz0123456789ABCDEFGHIJ_-xyz";

fn take_lines(takes: &Path) -> Vec<Value> {
    std::fs::read_to_string(takes.join("_main.take"))
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn redirects_are_relayed_and_recorded_not_followed() {
    for status in [307, 308, 301, 302] {
        let elsewhere = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"id": "msg_x"})))
            .mount(&elsewhere)
            .await;
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"id": "msg_x"})))
            .mount(&elsewhere)
            .await;
        let upstream = MockServer::start().await;
        let location = format!("{}/v1/messages", elsewhere.uri());
        Mock::given(method("POST"))
            .and(path("/v1/messages"))
            .respond_with(ResponseTemplate::new(status).insert_header("location", &location))
            .mount(&upstream)
            .await;

        let dir = tempfile::tempdir().unwrap();
        let takes = dir.path().join("takes");
        let code = dir.path().join("code");
        let body = json!({"model": "m", "max_tokens": 1,
                          "messages": [{"role": "user", "content": "hi"}]});
        let script = format!(
            "curl -sS --noproxy '*' -o /dev/null -w '%{{http_code}}' -X POST \
             \"$ANTHROPIC_BASE_URL/v1/messages\" -H 'content-type: application/json' \
             -H 'x-api-key: {KEY}' --data-binary '{body}' > '{}'\n",
            code.display()
        );
        let out = Command::new(env!("CARGO_BIN_EXE_retake"))
            .env_remove("ANTHROPIC_BASE_URL")
            .env_remove("RETAKE_TAKES_DIR")
            .env_remove("RETAKE_ALLOW_ERRORS")
            .stdin(Stdio::null())
            .args(["record", "--yes", "--takes-dir"])
            .arg(&takes)
            .args(["--record-anthropic-url", &upstream.uri(), "--", "sh", "-c"])
            .arg(&script)
            .output()
            .unwrap();
        let err = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(0), "{status}: {err}");

        let received = elsewhere.received_requests().await.unwrap();
        assert!(
            received.is_empty(),
            "{status}: the redirect target received {} request(s), headers {:?}",
            received.len(),
            received.first().map(|r| &r.headers)
        );
        assert_eq!(
            std::fs::read_to_string(&code).unwrap(),
            status.to_string(),
            "the client gets the redirect"
        );
        let responses: Vec<Value> = take_lines(&takes)
            .into_iter()
            .filter(|l| l["type"] == "response")
            .collect();
        assert_eq!(responses.len(), 1, "{status}: {responses:?}");
        assert_eq!(responses[0]["status"], status, "{responses:?}");
        let recorded = responses[0].to_string();
        assert!(recorded.contains(&location), "{recorded}");
    }
}
