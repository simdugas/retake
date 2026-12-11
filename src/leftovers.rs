//! Leftover `.partial` files (ADR 0003 item 5) and unreferenced blobs (ADR 0009 item 4):
//! `retake clean` and `retake init`.

use crate::take::files::{LinkedDir, TakesDir};
use std::io::Write;
use std::path::{Path, PathBuf};

/// Suffix of a take still being written, or left behind (ADR 0003 item 2).
pub const PARTIAL_SUFFIX: &str = ".take.partial";

/// Suffix of the temporary copy a `.partial` is rewritten through to mark it refused
/// (decision D4), after its own name: `<name>.take.partial.refusing`.
pub const REFUSING_SUFFIX: &str = ".refusing";

/// Suffix of the temporary copy a crashed run's `.partial` is completed through by
/// `retake finalize`, after its own name.
pub const COMPLETING_SUFFIX: &str = ".completing";

/// The line `retake init` adds to `.gitignore`.
pub const GITIGNORE_LINE: &str = "*.take.partial";

/// The `.gitignore` line for the reap worklist (ADR 0002 item 8): it describes the
/// recording account's state, not test behaviour.
pub const RESOURCE_GITIGNORE_LINE: &str = crate::resource::RESOURCE_TAKE;

/// Every `*.take.partial` under `dir`, at any depth, sorted. A missing `dir` has none.
pub fn partials(dir: &Path) -> std::io::Result<Vec<PathBuf>> {
    files_ending(dir, PARTIAL_SUFFIX)
}

/// Every temporary copy of a `.partial` under `dir` ([`REFUSING_SUFFIX`],
/// [`COMPLETING_SUFFIX`]), sorted.
pub fn partial_copies(dir: &Path) -> std::io::Result<Vec<PathBuf>> {
    let mut found = files_ending(dir, &format!("{PARTIAL_SUFFIX}{REFUSING_SUFFIX}"))?;
    found.extend(files_ending(
        dir,
        &format!("{PARTIAL_SUFFIX}{COMPLETING_SUFFIX}"),
    )?);
    found.sort();
    Ok(found)
}

/// Every file under `dir` whose name ends with `suffix`, at any depth, sorted. A missing
/// `dir` has none.
pub fn files_ending(dir: &Path, suffix: &str) -> std::io::Result<Vec<PathBuf>> {
    let mut found = Vec::new();
    walk(dir, &mut |path, kind| {
        if kind.is_file() && path.to_string_lossy().ends_with(suffix) {
            found.push(path);
        }
    })?;
    found.sort();
    Ok(found)
}

/// Every symbolic link under `dir`, at any depth, sorted. None is followed. A missing
/// `dir` has none.
pub fn links(dir: &Path) -> std::io::Result<Vec<PathBuf>> {
    let mut found = Vec::new();
    walk(dir, &mut |path, kind| {
        if kind.is_symlink() {
            found.push(path);
        }
    })?;
    found.sort();
    Ok(found)
}

/// Those of `links` whose names end with `suffix`.
pub fn links_ending(links: &[PathBuf], suffix: &str) -> Vec<PathBuf> {
    links
        .iter()
        .filter(|l| l.to_string_lossy().ends_with(suffix))
        .cloned()
        .collect()
}

/// The links under `dir` that Retake refuses as directories (ADR 0003 item 10), sorted:
/// those that lead to a directory, or nowhere, where Retake cannot tell what they were
/// meant for. A link in a take's or `.partial`'s place is refused as a file instead.
pub fn linked_dirs(dir: &Path) -> std::io::Result<Vec<LinkedDir>> {
    Ok(links(dir)?
        .into_iter()
        .filter(|l| !is_take_name(l) && std::fs::metadata(l).map_or(true, |m| m.is_dir()))
        .map(LinkedDir)
        .collect())
}

/// The links under `dir` in a take's place, whether they lead to a file or not, sorted.
/// `dir/_resource.take`, which is not a take, is left out.
pub fn linked_takes(dir: &Path) -> std::io::Result<Vec<PathBuf>> {
    let links = links(dir)?;
    let mut found = links_ending(&links, ".take");
    found.extend(links_ending(&links, ".take.zst"));
    found.retain(|l| l != &dir.join(crate::resource::RESOURCE_TAKE));
    found.sort();
    Ok(found)
}

fn is_take_name(path: &Path) -> bool {
    let name = path.to_string_lossy();
    let copy = |suffix| {
        name.strip_suffix(suffix)
            .is_some_and(|n| n.ends_with(PARTIAL_SUFFIX))
    };
    [".take", ".take.zst", PARTIAL_SUFFIX]
        .iter()
        .any(|s| name.ends_with(s))
        || copy(REFUSING_SUFFIX)
        || copy(COMPLETING_SUFFIX)
}

fn walk(dir: &Path, found: &mut impl FnMut(PathBuf, std::fs::FileType)) -> std::io::Result<()> {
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
            walk(&path, found)?;
        } else {
            found(path, kind);
        }
    }
    Ok(())
}

/// `retake clean`: removes (or with `dry_run` only lists) every leftover `.partial` under
/// `dir` and every temporary copy of one ([`partial_copies`]), then every blob in
/// `dir/_blobs/` that no take refers to (ADR 0009 item 4), writing one line per file to
/// `out`. A linked `.partial` or copy is removed itself, never its target. Fails when a
/// take or a directory under `dir` is a link, without removing blobs (ADR 0003 item 10).
/// Returns how many files it found.
pub fn clean(dir: &Path, dry_run: bool, out: &mut impl Write) -> anyhow::Result<usize> {
    let listed = |found: std::io::Result<Vec<PathBuf>>| {
        found.map_err(|e| anyhow::anyhow!("cannot list {}: {e}", crate::escape::path(dir)))
    };
    let files = TakesDir::new(dir);
    let links = listed(links(dir))?;
    let mut linked = listed(linked_takes(dir))?;
    let dirs = linked_dirs(dir)
        .map_err(|e| anyhow::anyhow!("cannot list {}: {e}", crate::escape::path(dir)))?;
    linked.extend(dirs.into_iter().map(|d| d.0));
    linked.sort();
    let mut partials = listed(partials(dir))?;
    partials.extend(links_ending(&links, PARTIAL_SUFFIX));
    partials.sort();
    let mut copies = listed(partial_copies(dir))?;
    for suffix in [REFUSING_SUFFIX, COMPLETING_SUFFIX] {
        copies.extend(links_ending(&links, &format!("{PARTIAL_SUFFIX}{suffix}")));
    }
    copies.sort();
    let verb = if dry_run { "would remove" } else { "removed" };
    if partials.is_empty() && copies.is_empty() && linked.is_empty() {
        writeln!(
            out,
            "retake: no leftover .partial files in {}",
            crate::escape::path(dir)
        )?;
    }
    for path in &partials {
        // ADR 0003 item 9: a leftover's resources stay findable by `retake reap`.
        if !links.contains(path) {
            let file = dir.join(crate::resource::RESOURCE_TAKE);
            let (saved, verb) = if dry_run {
                (crate::resource::unsaved(path, &file), "would save")
            } else {
                (crate::resource::stash_take(path, &file), "saved")
            };
            match saved {
                Ok(0) => {}
                Ok(n) => writeln!(
                    out,
                    "retake: {verb} {n} resource record(s) of {} to {}",
                    crate::escape::path(path),
                    crate::escape::path(&file)
                )?,
                Err(e) => anyhow::bail!(
                    "not removing {}: cannot save its resources: {e:#}",
                    crate::escape::path(path)
                ),
            }
        }
        remove(&files, path, dry_run, out)?;
    }
    for path in &copies {
        remove(&files, path, dry_run, out)?;
    }
    let found = partials.len() + copies.len();
    if found > 0 {
        writeln!(out, "retake: {verb} {found} leftover .partial file(s)")?;
    }
    if !linked.is_empty() {
        for l in &linked {
            writeln!(out, "retake: {}", crate::take::files::linked(l))?;
        }
        anyhow::bail!(
            "{} linked take(s) or directory(ies) in {} were not read, so no blobs were \
             removed, since a take behind a link may use one; replace each link with the \
             real file or directory, or remove it, and run `retake clean` again",
            linked.len(),
            crate::escape::path(dir)
        );
    }
    let blobs = match unreferenced_blobs(dir)? {
        Unreferenced::Blobs(blobs) => blobs,
        Unreferenced::Unknown(why) => {
            writeln!(out, "retake: blobs were not cleaned: {why}")?;
            return Ok(found);
        }
    };
    for path in &blobs {
        remove(&files, path, dry_run, out)?;
    }
    if !blobs.is_empty() {
        writeln!(
            out,
            "retake: {verb} {} blob(s) no take refers to",
            blobs.len()
        )?;
    }
    Ok(found + blobs.len())
}

fn remove(
    files: &TakesDir,
    path: &Path,
    dry_run: bool,
    out: &mut impl Write,
) -> anyhow::Result<()> {
    let name = crate::escape::path(path);
    if dry_run {
        writeln!(out, "retake: would remove {name}")?;
    } else {
        files
            .remove_file(path)
            .map_err(|e| anyhow::anyhow!("cannot remove {}: {e}", crate::escape::path(path)))?;
        writeln!(out, "retake: removed {name}")?;
    }
    Ok(())
}

enum Unreferenced {
    Blobs(Vec<PathBuf>),
    Unknown(String),
}

fn unreferenced_blobs(dir: &Path) -> anyhow::Result<Unreferenced> {
    use crate::take::blobs::{BlobDir, references};
    let blob_dir = BlobDir::of_takes_dir(dir);
    let files = blob_dir.files()?;
    if files.is_empty() {
        return Ok(Unreferenced::Blobs(Vec::new()));
    }
    let list = |suffix| {
        files_ending(dir, suffix)
            .map_err(|e| anyhow::anyhow!("cannot list {}: {e}", crate::escape::path(dir)))
    };
    if let Some(z) = list(".take.zst")?.first() {
        return Ok(Unreferenced::Unknown(format!(
            "{} is compressed, which is not supported yet",
            crate::escape::path(z)
        )));
    }
    let takes_dir = TakesDir::new(dir);
    let mut refs = std::collections::BTreeSet::new();
    for take in list(".take")? {
        let text = match takes_dir
            .read(&take)
            .and_then(|b| String::from_utf8(b).map_err(std::io::Error::other))
        {
            Ok(t) => t,
            Err(e) => {
                return Ok(Unreferenced::Unknown(format!(
                    "cannot read {}: {e}",
                    crate::escape::path(&take)
                )));
            }
        };
        for (n, line) in text.lines().enumerate() {
            if line.trim().is_empty() {
                continue;
            }
            match serde_json::from_str::<serde_json::Value>(line) {
                Ok(v) => references(&v, &mut refs),
                Err(e) => {
                    return Ok(Unreferenced::Unknown(format!(
                        "{}:{}: {e}",
                        crate::escape::path(&take),
                        n + 1
                    )));
                }
            }
        }
    }
    let keep: std::collections::BTreeSet<PathBuf> = refs.iter().map(|r| blob_dir.path(r)).collect();
    Ok(Unreferenced::Blobs(
        files.into_iter().filter(|f| !keep.contains(f)).collect(),
    ))
}

/// `retake init`: adds [`GITIGNORE_LINE`] to `gitignore`, creating the file if needed.
/// Returns whether it changed anything (running it again changes nothing).
pub fn init(gitignore: &Path) -> anyhow::Result<bool> {
    add_line(
        gitignore,
        "# Takes still being recorded or left behind by retake (`retake clean`)",
        GITIGNORE_LINE,
    )
}

/// `retake init`: adds [`RESOURCE_GITIGNORE_LINE`] to `gitignore`. Returns whether it
/// changed anything.
pub fn init_resource_take(gitignore: &Path) -> anyhow::Result<bool> {
    add_line(
        gitignore,
        "# Server-side resources left by recordings, for `retake reap`",
        RESOURCE_GITIGNORE_LINE,
    )
}

/// The `.gitattributes` line `retake init` adds: the blob files of `takes_dir` (relative
/// to the current directory `cwd`) are binary, so Git never diffs or merges them as text.
pub fn gitattributes_line(takes_dir: &Path, cwd: &Path) -> anyhow::Result<String> {
    let relative = if takes_dir.is_absolute() {
        takes_dir.strip_prefix(cwd).map_err(|_| {
            anyhow::anyhow!(
                "the takes directory {} is not under the current directory",
                takes_dir.display()
            )
        })?
    } else {
        takes_dir
    };
    let mut parts = Vec::new();
    for c in relative.components() {
        match c {
            std::path::Component::CurDir => {}
            std::path::Component::Normal(p) => {
                let p = p.to_str().ok_or_else(|| {
                    anyhow::anyhow!("the takes directory {} is not UTF-8", takes_dir.display())
                })?;
                anyhow::ensure!(
                    !p.contains(|ch: char| ch.is_whitespace() || "*?[]\\\"!#".contains(ch)),
                    "the takes directory {} cannot be written as a .gitattributes pattern",
                    takes_dir.display()
                );
                parts.push(p);
            }
            _ => anyhow::bail!(
                "the takes directory {} is not under the current directory",
                takes_dir.display()
            ),
        }
    }
    parts.push(crate::take::blobs::DIR);
    Ok(format!("{}/** binary", parts.join("/")))
}

/// `retake init`: adds `line` (from [`gitattributes_line`]) to `gitattributes`, creating
/// the file if needed. Returns whether it changed anything.
pub fn init_gitattributes(gitattributes: &Path, line: &str) -> anyhow::Result<bool> {
    add_line(
        gitattributes,
        "# Blob files stored by retake (`--allow-unscanned`)",
        line,
    )
}

fn add_line(file: &Path, comment: &str, line: &str) -> anyhow::Result<bool> {
    let existing = match std::fs::read_to_string(file) {
        Ok(s) => s,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => anyhow::bail!("cannot read {}: {e}", file.display()),
    };
    let same = |l: &str| l.split_whitespace().eq(line.split_whitespace());
    if existing.lines().any(same) {
        return Ok(false);
    }
    let mut text = existing;
    if !text.is_empty() && !text.ends_with('\n') {
        text.push('\n');
    }
    text.push_str(comment);
    text.push('\n');
    text.push_str(line);
    text.push('\n');
    std::fs::write(file, text)
        .map_err(|e| anyhow::anyhow!("cannot write {}: {e}", file.display()))?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gitattributes_line_for_the_takes_dir() {
        let cwd = Path::new("/proj");
        let line = |d: &str| gitattributes_line(Path::new(d), cwd);
        assert_eq!(line("tests/takes").unwrap(), "tests/takes/_blobs/** binary");
        assert_eq!(line("./t/").unwrap(), "t/_blobs/** binary");
        assert_eq!(line("/proj/a/takes").unwrap(), "a/takes/_blobs/** binary");
        assert!(line("/elsewhere/takes").is_err());
        assert!(line("../takes").is_err());
        assert!(line("my takes").is_err());

        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join(".gitattributes");
        std::fs::write(&file, "*.png binary").unwrap();
        let l = "t/_blobs/** binary";
        assert!(init_gitattributes(&file, l).unwrap());
        assert!(!init_gitattributes(&file, l).unwrap());
        let text = std::fs::read_to_string(&file).unwrap();
        assert!(text.starts_with("*.png binary\n#"), "{text}");
        assert_eq!(text.matches(l).count(), 1, "{text}");
    }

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
    fn clean_removes_temporary_copies_of_partials() {
        let dir = tempfile::tempdir().unwrap();
        let copies = [
            dir.path().join("_session.take.partial.refusing"),
            dir.path().join("t.py/test_x.take.partial.completing"),
        ];
        std::fs::create_dir_all(dir.path().join("t.py")).unwrap();
        for copy in &copies {
            std::fs::write(copy, "x").unwrap();
        }
        std::fs::write(dir.path().join("notes.refusing"), "x").unwrap();
        assert_eq!(partial_copies(dir.path()).unwrap(), copies);

        let mut out = Vec::new();
        assert_eq!(clean(dir.path(), true, &mut out).unwrap(), 2);
        let text = String::from_utf8(out).unwrap();
        assert!(!text.contains("no leftover"), "{text}");
        assert!(text.contains("would remove 2 leftover"), "{text}");

        let mut out = Vec::new();
        assert_eq!(clean(dir.path(), false, &mut out).unwrap(), 2);
        let text = String::from_utf8(out).unwrap();
        assert!(!text.contains("no leftover"), "{text}");
        assert!(text.contains("removed 2 leftover"), "{text}");
        assert!(copies.iter().all(|c| !c.exists()));
        assert!(dir.path().join("notes.refusing").exists());
    }

    #[test]
    fn clean_removes_blobs_no_take_refers_to() {
        use crate::take::blobs::{BlobDir, BlobRef};
        let dir = tempfile::tempdir().unwrap();
        let blobs = BlobDir::of_takes_dir(dir.path());
        let kept = BlobRef::of(b"kept", "image/png");
        let only_partial = BlobRef::of(b"partial", "image/png");
        let orphan = BlobRef::of(b"orphan", "application/pdf");
        for (r, data) in [
            (&kept, "kept"),
            (&only_partial, "partial"),
            (&orphan, "orphan"),
        ] {
            blobs.write(r, data.as_bytes()).unwrap();
        }
        let line =
            |r: &BlobRef| format!("{{\"type\":\"response\",\"body_blob\":{}}}\n", r.to_json());
        std::fs::create_dir_all(dir.path().join("t.py")).unwrap();
        std::fs::write(dir.path().join("t.py/test_a.take"), line(&kept)).unwrap();
        std::fs::write(dir.path().join("x.take.partial"), line(&only_partial)).unwrap();

        let mut out = Vec::new();
        assert_eq!(clean(dir.path(), true, &mut out).unwrap(), 3);
        let text = String::from_utf8(out).unwrap();
        assert!(
            text.contains("would remove 2 blob(s) no take refers to"),
            "{text}"
        );
        assert_eq!(blobs.files().unwrap().len(), 3);

        let mut out = Vec::new();
        clean(dir.path(), false, &mut out).unwrap();
        assert_eq!(blobs.files().unwrap(), [blobs.path(&kept)]);

        blobs.write(&orphan, b"orphan").unwrap();
        std::fs::write(dir.path().join("bad.take"), "{not json\n").unwrap();
        let mut out = Vec::new();
        clean(dir.path(), false, &mut out).unwrap();
        let text = String::from_utf8(out).unwrap();
        assert!(text.contains("blobs were not cleaned"), "{text}");
        assert_eq!(blobs.files().unwrap().len(), 2);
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
