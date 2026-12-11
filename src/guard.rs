//! Confirmation before a recording run replaces `_main.take` (ADR 0002 item 6) or
//! re-records `_session.take` while it has dependents (ADR 0007 item 12).

use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};

/// What to do before replacing a take.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decision {
    /// Nothing to replace, or the user pre-approved with `--yes` / `RETAKE_ASSUME_YES`.
    Proceed,
    /// Interactive run: warn and ask.
    Ask,
    /// Headless run without pre-approval: refuse.
    Refuse,
}

pub fn decide(exists: bool, assume_yes: bool, interactive: bool) -> Decision {
    match (exists, assume_yes, interactive) {
        (false, _, _) | (true, true, _) => Decision::Proceed,
        (true, false, true) => Decision::Ask,
        (true, false, false) => Decision::Refuse,
    }
}

/// The existing take a recording to `path` would replace: `path` itself or its
/// compressed form `path.zst` (ADR 0001 item 6).
pub fn existing_take(path: &Path) -> Option<PathBuf> {
    let mut zst = path.as_os_str().to_owned();
    zst.push(".zst");
    [path.to_path_buf(), PathBuf::from(zst)]
        .into_iter()
        .find(|p| crate::take::files::present(p))
}

/// Warns on `out` and reads a yes/no answer from `input`. Anything but `y`/`yes` is no.
pub fn ask(
    existing: &Path,
    input: &mut impl BufRead,
    out: &mut impl Write,
) -> std::io::Result<bool> {
    let prompt = format!(
        "retake: this recording run will replace {} (recordings of tests not run now are lost).\n\
         Replace it? [y/N] ",
        crate::escape::path(existing)
    );
    confirm(&prompt, input, out)
}

/// Writes `prompt` on `out` and reads a yes/no answer from `input`. Anything but
/// `y`/`yes` is no.
pub fn confirm(
    prompt: &str,
    input: &mut impl BufRead,
    out: &mut impl Write,
) -> std::io::Result<bool> {
    write!(out, "{prompt}")?;
    out.flush()?;
    let mut answer = String::new();
    input.read_line(&mut answer)?;
    Ok(matches!(
        answer.trim().to_ascii_lowercase().as_str(),
        "y" | "yes"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decisions() {
        assert_eq!(decide(false, false, false), Decision::Proceed);
        assert_eq!(decide(true, true, false), Decision::Proceed);
        assert_eq!(decide(true, true, true), Decision::Proceed);
        assert_eq!(decide(true, false, true), Decision::Ask);
        assert_eq!(decide(true, false, false), Decision::Refuse);
    }

    #[test]
    fn ask_accepts_only_yes() {
        for (answer, expected) in [
            ("y\n", true),
            ("YES\n", true),
            ("\n", false),
            ("n\n", false),
            ("", false),
        ] {
            let mut out = Vec::new();
            let got = ask(Path::new("_main.take"), &mut answer.as_bytes(), &mut out).unwrap();
            assert_eq!(got, expected, "answer {answer:?}");
            assert!(String::from_utf8(out).unwrap().contains("_main.take"));
        }
    }

    #[test]
    fn finds_plain_and_compressed_takes() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("_main.take");
        assert_eq!(existing_take(&path), None);
        std::fs::write(dir.path().join("_main.take.zst"), b"").unwrap();
        assert_eq!(
            existing_take(&path),
            Some(dir.path().join("_main.take.zst"))
        );
        std::fs::write(&path, b"").unwrap();
        assert_eq!(existing_take(&path), Some(path));
    }
}
