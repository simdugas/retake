//! Secrets in the upstream URL are never printed (review finding L1): not the userinfo of
//! `--record-anthropic-url`, nor a key in a request's query, on stderr or in the 502 body
//! the client gets when the provider cannot be reached.
#![cfg(unix)]

use std::process::{Command, Stdio};

const KEY: &str = "sk-ant-api03-abcdefghijklmnopqrstuvwxyz0123456789ABCDEFGHIJ_-xyz";
const GOOGLE: &str = "AIzaSyA1234567890abcdefghijklmnopqrstuv";

#[test]
fn upstream_url_secrets_stay_off_stderr_and_error_bodies() {
    // A loopback port with nothing listening: every connection is refused.
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let upstream = format!("http://user:{KEY}@127.0.0.1:{port}");
    let dir = tempfile::tempdir().unwrap();
    let body = dir.path().join("body");
    let script = format!(
        "curl -sS --noproxy '*' -o '{}' -X POST \"$ANTHROPIC_BASE_URL/v1/messages?key={GOOGLE}\" \
         -H 'content-type: application/json' --data-binary '{{}}'\n",
        body.display()
    );
    let out = Command::new(env!("CARGO_BIN_EXE_retake"))
        .env_remove("ANTHROPIC_BASE_URL")
        .env_remove("RETAKE_TAKES_DIR")
        .env_remove("RETAKE_ALLOW_ERRORS")
        .stdin(Stdio::null())
        .args(["record", "--yes", "--takes-dir"])
        .arg(dir.path().join("takes"))
        .args([
            "--record-anthropic-url",
            &upstream,
            "--",
            "sh",
            "-c",
            &script,
        ])
        .output()
        .unwrap();
    let err = String::from_utf8_lossy(&out.stderr);
    let body = std::fs::read_to_string(&body).unwrap();
    assert!(err.contains("retake_upstream_error") || body.contains("retake_upstream_error"));
    for (what, text) in [("stderr", err.as_ref()), ("502 body", body.as_str())] {
        for secret in [&KEY[13..], &GOOGLE[4..], "user:"] {
            assert!(!text.contains(secret), "{what} shows {secret:?}:\n{text}");
        }
    }
    // The destination is still shown, without its userinfo.
    assert!(
        err.contains(&format!("via http://127.0.0.1:{port}")),
        "{err}"
    );
}
