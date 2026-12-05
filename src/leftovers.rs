//! Leftover `.partial` files (ADR 0003 item 5): `retake clean` and `retake init`.

use std::io::Write;
use std::path::{Path, PathBuf};

/// Suffix of a take still being written, or left behind (ADR 0003 item 2).
pub const PARTIAL_SUFFIX: &str = ".take.partial";

/// The line `retake init` adds to `.gitignore`.
pub const GITIGNORE_LINE: &str = "*.take.partial";

/// Every `*.take.partial` under `dir`, at any depth, sorted. A missing `dir` has none.
pub fn partials(dir: &Path) -> std::io::Result<Vec<PathBuf>> {
    files_ending(dir, PARTIAL_SUFFIX)
}

/// Every file under `dir` whose name ends with `suffix`, at any depth, sorted. A missing
/// `dir` has none.
pub fn files_ending(dir: &Path, suffix: &str) -> std::io::Result<Vec<PathBuf>> {
    let mut found = Vec::new();
    walk(dir, suffix, &mut found)?;
    found.sort();
    Ok(found)
}

fn walk(dir: &Path, suffix: &str, found: &mut Vec<PathBuf>) -> std::io::Result<()> {
    let entries = match std::fs::read_dir(dir) {
        Ok(e) => e,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
    };
    for entry in entries {
        let entry = entry?;
        let path = entry.path();
        let kind = entry.file_type()?;
        if kind.is_dir() {
            walk(&path, suffix, found)?;
        } else if kind.is_file() && path.to_string_lossy().ends_with(suffix) {
            found.push(path);
        }
    }
    Ok(())
}

/// `retake clean`: removes (or with `dry_run` only lists) every leftover `.partial` under
/// `dir`, writing one line per file to `out`. Returns how many it found.
pub fn clean(dir: &Path, dry_run: bool, out: &mut impl Write) -> anyhow::Result<usize> {
    let found = partials(dir).map_err(|e| anyhow::anyhow!("cannot list {}: {e}", dir.display()))?;
    if found.is_empty() {
        writeln!(
            out,
            "retake: no leftover .partial files in {}",
            dir.display()
        )?;
        return Ok(0);
    }
    for path in &found {
        if dry_run {
            writeln!(out, "retake: would remove {}", path.display())?;
        } else {
            std::fs::remove_file(path)
                .map_err(|e| anyhow::anyhow!("cannot remove {}: {e}", path.display()))?;
            writeln!(out, "retake: removed {}", path.display())?;
        }
    }
    // ADR 0009 (binary content, not implemented yet): blobs under `_blobs/` that no take
    // refers to any more will be removed here as well.
    let verb = if dry_run { "would remove" } else { "removed" };
    writeln!(
        out,
        "retake: {verb} {} leftover .partial file(s)",
        found.len()
    )?;
    Ok(found.len())
}

/// `retake init`: adds [`GITIGNORE_LINE`] to `gitignore`, creating the file if needed.
/// Returns whether it changed anything (running it again changes nothing).
pub fn init(gitignore: &Path) -> anyhow::Result<bool> {
    let existing = match std::fs::read_to_string(gitignore) {
        Ok(s) => s,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => anyhow::bail!("cannot read {}: {e}", gitignore.display()),
    };
    if existing.lines().any(|l| l.trim() == GITIGNORE_LINE) {
        return Ok(false);
    }
    let mut text = existing;
    if !text.is_empty() && !text.ends_with('\n') {
        text.push('\n');
    }
    text.push_str("# Takes still being recorded or left behind by retake (`retake clean`)\n");
    text.push_str(GITIGNORE_LINE);
    text.push('\n');
    std::fs::write(gitignore, text)
        .map_err(|e| anyhow::anyhow!("cannot write {}: {e}", gitignore.display()))?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clean_lists_and_removes_partials_at_any_depth() {
        let dir = tempfile::tempdir().unwrap();
        let nested = dir.path().join("t.py/test_x");
        std::fs::create_dir_all(&nested).unwrap();
        for f in ["_session.take.partial", "_session.take", "notes.partial"] {
            std::fs::write(dir.path().join(f), "x").unwrap();
        }
        std::fs::write(nested.join("case-a.take.partial"), "x").unwrap();

        let mut out = Vec::new();
        assert_eq!(clean(dir.path(), true, &mut out).unwrap(), 2);
        let text = String::from_utf8(out).unwrap();
        assert!(text.contains("would remove"), "{text}");
        assert!(text.contains("case-a.take.partial"), "{text}");
        assert!(dir.path().join("_session.take.partial").exists());

        let mut out = Vec::new();
        assert_eq!(clean(dir.path(), false, &mut out).unwrap(), 2);
        assert!(!dir.path().join("_session.take.partial").exists());
        assert!(!nested.join("case-a.take.partial").exists());
        assert!(dir.path().join("_session.take").exists());
        assert!(dir.path().join("notes.partial").exists());

        let mut out = Vec::new();
        assert_eq!(clean(dir.path(), false, &mut out).unwrap(), 0);
        assert_eq!(
            clean(&dir.path().join("missing"), false, &mut out).unwrap(),
            0
        );
    }

    #[test]
    fn init_is_idempotent_and_keeps_existing_lines() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(".gitignore");
        assert!(init(&path).unwrap());
        assert!(!init(&path).unwrap());
        let text = std::fs::read_to_string(&path).unwrap();
        assert_eq!(text.matches(GITIGNORE_LINE).count(), 1);

        std::fs::write(&path, "target").unwrap();
        assert!(init(&path).unwrap());
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.starts_with("target\n#"), "{text}");
        assert!(text.ends_with("*.take.partial\n"), "{text}");
    }
}
