//! Replays the committed take of `examples/curl/ask.sh`, a shell script that calls the
//! Messages API with `curl`, with the real `retake` binary. No API key and no network.
//! Skipped until a maintainer records and commits that take.

use std::path::Path;
use std::process::{Command, Stdio};

const MODEL: &str = "claude-haiku-5-5";

#[test]
fn curl_example_replays_from_committed_take() {
    let example = Path::new(env!("CARGO_MANIFEST_DIR")).join("examples/curl");
    let take = example.join("_main.take");
    if !take.exists() {
        eprintln!(
            "skipped: {} does not exist yet; record it with `ANTHROPIC_MODEL={MODEL} \
             ./target/debug/retake record --takes-dir examples/curl -- examples/curl/ask.sh`",
            take.display()
        );
        return;
    }

    let mut cmd = Command::new(env!("CARGO_BIN_EXE_retake"));
    for var in [
        "ANTHROPIC_API_KEY",
        "ANTHROPIC_BASE_URL",
        "RETAKE_ASSUME_YES",
        "RETAKE_CONFIG",
        "RETAKE_TAKES_DIR",
        "RETAKE_RECORD_ANTHROPIC_URL",
    ] {
        cmd.env_remove(var);
    }
    let out = cmd
        .env("ANTHROPIC_MODEL", MODEL)
        .arg("replay")
        .arg("--takes-dir")
        .arg(&example)
        .arg("--")
        .arg(example.join("ask.sh"))
        .stdin(Stdio::null())
        .output()
        .expect("run retake replay");
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    eprintln!("--- stdout ---\n{stdout}\n--- stderr ---\n{stderr}");

    assert_eq!(out.status.code(), Some(0), "retake replay exit status");
    assert!(
        stderr.contains(&format!(
            "retake: replayed 1 exchange(s) from {}",
            take.display()
        )),
        "the one exchange replayed"
    );
    assert!(!stdout.trim().is_empty(), "the answer printed");
}
