//! Replays the committed take of `examples/refund/main.rs` with the real `retake` binary.
//!
//! No API key and no network: every response comes from
//! `examples/refund/_main.take`, recorded with `claude-haiku-5-5`.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

const MODEL: &str = "claude-haiku-5-5";
const FINAL_ANSWER: &str = "I refunded half of order 100: $40.00 (4000 cents) of its $80.00 total.";
const EXCHANGES: usize = 3;

/// The `refund` example binary, built next to `retake`. `cargo test` builds examples,
/// but `cargo test --test refund_example` does not, so build it if it is missing.
fn refund_example() -> PathBuf {
    let retake = Path::new(env!("CARGO_BIN_EXE_retake"));
    let example = retake
        .parent()
        .expect("retake binary has a parent directory")
        .join("examples")
        .join(format!("refund{}", std::env::consts::EXE_SUFFIX));
    if !example.exists() {
        let status = Command::new(env!("CARGO"))
            .args(["build", "--example", "refund"])
            .current_dir(env!("CARGO_MANIFEST_DIR"))
            .status()
            .expect("run cargo build --example refund");
        assert!(status.success(), "cargo build --example refund failed");
    }
    example
}

#[test]
fn refund_example_replays_from_committed_take() {
    let takes_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("examples/refund");
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_retake"));
    for var in [
        "ANTHROPIC_API_KEY",
        "ANTHROPIC_BASE_URL",
        "RETAKE_ASSUME_YES",
        "RETAKE_TAKES_DIR",
        "RETAKE_RECORD_ANTHROPIC_URL",
    ] {
        cmd.env_remove(var);
    }
    let out = cmd
        .env("ANTHROPIC_MODEL", MODEL)
        .arg("replay")
        .arg("--takes-dir")
        .arg(&takes_dir)
        .arg("--")
        .arg(refund_example())
        .stdin(Stdio::null())
        .output()
        .expect("run retake replay");

    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    eprintln!("--- stdout ---\n{stdout}\n--- stderr ---\n{stderr}");

    assert_eq!(out.status.code(), Some(0), "retake replay exit status");
    let summary = format!(
        "retake: replayed {EXCHANGES} exchange(s) from {}",
        takes_dir.join("_main.take").display()
    );
    let summary_line = stderr
        .lines()
        .find(|l| l.starts_with("retake: replayed "))
        .expect("replay summary line");
    assert_eq!(
        summary_line, summary,
        "every exchange replayed, none unmatched or exhausted"
    );
    assert!(
        !stderr.contains("never requested"),
        "every recorded exchange was used"
    );
    assert!(stdout.contains(FINAL_ANSWER), "final answer in output");
}
