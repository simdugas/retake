use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

const MODEL: &str = "gpt-5.6-luna";

/// The `refund_openai` example binary, built next to `retake`. `cargo test` builds examples,
/// but `cargo test --test refund_openai_example` does not, so build it if it is missing.
fn refund_openai_example() -> PathBuf {
    let retake = Path::new(env!("CARGO_BIN_EXE_retake"));
    let example = retake
        .parent()
        .expect("retake binary has a parent directory")
        .join("examples")
        .join(format!("refund_openai{}", std::env::consts::EXE_SUFFIX));
    if !example.exists() {
        let status = Command::new(env!("CARGO"))
            .args(["build", "--example", "refund_openai"])
            .current_dir(env!("CARGO_MANIFEST_DIR"))
            .status()
            .expect("run cargo build --example refund_openai");
        assert!(
            status.success(),
            "cargo build --example refund_openai failed"
        );
    }
    example
}

#[test]
fn refund_openai_example_replays_from_committed_take() {
    let takes_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("examples/refund_openai");
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_retake"));
    for var in [
        "OPENAI_API_KEY",
        "OPENAI_BASE_URL",
        "RETAKE_ASSUME_YES",
        "RETAKE_TAKES_DIR",
        "RETAKE_RECORD_OPENAI_URL",
    ] {
        cmd.env_remove(var);
    }
    let out = cmd
        .env("OPENAI_MODEL", MODEL)
        .arg("replay")
        .arg("--takes-dir")
        .arg(&takes_dir)
        .arg("--")
        .arg(refund_openai_example())
        .stdin(Stdio::null())
        .output()
        .expect("run retake replay");

    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    eprintln!("--- stdout ---\n{stdout}\n--- stderr ---\n{stderr}");

    assert_eq!(out.status.code(), Some(0), "retake replay exit status");
    let summary_line = stderr
        .lines()
        .find(|l| l.starts_with("retake: replayed "))
        .expect("replay summary line");
    assert!(
        replayed_count(summary_line, &takes_dir.join("_main.take")).is_some(),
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

fn replayed_count(summary_line: &str, take: &std::path::Path) -> Option<usize> {
    summary_line
        .strip_prefix("retake: replayed ")?
        .strip_suffix(&format!(" exchange(s) from {}", take.display()))?
        .parse()
        .ok()
}
