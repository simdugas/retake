//! Replays the committed take of `examples/refund/main.rs` with the real `retake` binary.
//!
//! No API key and no network: every response comes from
//! `examples/refund/_main.take`, recorded with `claude-haiku-5-5`.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

const MODEL: &str = "claude-haiku-5-5";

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
    // The exchange count and the model's wording depend on the recording; a re-recorded
    // take still replays every exchange and refunds the same amount.
    let summary_line = stderr
        .lines()
        .find(|l| l.starts_with("retake: replayed "))
        .expect("replay summary line");
    let prefix = "retake: replayed ";
    let suffix = format!(
        " exchange(s) from {}",
        takes_dir.join("_main.take").display()
    );
    assert!(
        summary_line.starts_with(prefix)
            && summary_line.ends_with(&suffix)
            && summary_line[prefix.len()..summary_line.len() - suffix.len()]
                .parse::<usize>()
                .is_ok(),
        "every exchange replayed, none unmatched or exhausted: {summary_line}"
    );
    assert!(
        !stderr.contains("never requested"),
        "every recorded exchange was used"
    );
    assert!(
        stdout.contains("order 100 refunded 4000 cents"),
        "the agent refunded half of the order"
    );
}
