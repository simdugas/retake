//! Files in a takes directory, reached without following symbolic links (ADR 0003 item 10).
//!
//! A takes directory is committed, so it can hold anything a commit can: a take,
//! `.partial`, blob, `_resource.take`, or one of their temporary names that is a symbolic
//! link to a file elsewhere, or a directory that is a link. Every path under a takes
//! directory is read, written, created, renamed or removed through a [`TakesDir`], which
//! refuses a path with a link in its directories, refuses to open a symbolic link or
//! anything else that is not a regular file, and creates temporary files only under a
//! name that did not exist.
//!
//! Their errors name a linked directory but not the file, like any other [`io::Error`]:
//! the caller does.

use std::fmt;
use std::fs::{File, OpenOptions, ReadDir};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

/// Why a symbolic link is refused.
pub const LINK: &str = "it is a symbolic link; Retake does not follow links in a takes directory";

/// Names the symbolic link at `path`, escaped (ADR 0015 item 7), and says why it is refused.
pub fn linked(path: &Path) -> String {
    let path = path.to_string_lossy().replace('\\', "/");
    let what = LINK.strip_prefix("it ").unwrap_or(LINK);
    format!("{} {what}", crate::escape::line(&path))
}

/// Whether anything is at `path`. A symbolic link counts wherever it leads, so that one
/// leading nowhere does not pass for a missing file (ADR 0003 item 10).
pub fn present(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok()
}

/// A directory inside a takes directory that is a symbolic link: the error for every path
/// through it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinkedDir(pub PathBuf);

impl fmt::Display for LinkedDir {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&linked(&self.0))
    }
}

impl std::error::Error for LinkedDir {}

impl LinkedDir {
    /// Whether `e` is this error, whose text then already names where the problem is.
    pub fn is(e: &io::Error) -> bool {
        e.get_ref().is_some_and(|e| e.is::<LinkedDir>())
    }

    /// [`LinkedDir::is`], for any cause of `e`.
    pub fn caused(e: &anyhow::Error) -> bool {
        e.chain()
            .any(|c| c.downcast_ref::<io::Error>().is_some_and(LinkedDir::is))
    }
}

/// A takes directory. It may itself be a symbolic link, or be reached through one; no
/// directory inside it may. The check comes before the use, so it does not cover a link
/// that another process puts there between the two.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TakesDir(PathBuf);

impl TakesDir {
    pub fn new(root: &Path) -> TakesDir {
        TakesDir(root.to_path_buf())
    }

    /// The directory holding `file`, for a file of no known takes directory: none of the
    /// directories above it is then refused.
    pub fn holding(file: &Path) -> TakesDir {
        TakesDir::new(file.parent().unwrap_or(Path::new("")))
    }

    /// The takes directory `root` as the beginning of the path `file`, however both are
    /// spelled, or [`TakesDir::holding`] when `file` is not in `root`.
    pub fn around(file: &Path, root: &Path) -> TakesDir {
        let real = |p: &Path| {
            let here = p.as_os_str().is_empty();
            std::fs::canonicalize(if here { Path::new(".") } else { p }).ok()
        };
        let Some(root) = real(root) else {
            return TakesDir::holding(file);
        };
        let within = |file: &Path| {
            let above: Vec<&Path> = file.ancestors().skip(1).collect();
            let found = above
                .into_iter()
                .rev()
                .find(|a| real(a) == Some(root.clone()));
            found.map(TakesDir::new)
        };
        within(file)
            .or_else(|| within(&std::path::absolute(file).ok()?))
            .unwrap_or_else(|| TakesDir::holding(file))
    }

    pub fn path(&self) -> &Path {
        &self.0
    }

    /// Refuses `path` unless it is inside the takes directory and no directory between
    /// the two is a symbolic link.
    pub fn check(&self, path: &Path) -> io::Result<()> {
        self.refuse_links(path.parent().unwrap_or(path))
    }

    fn refuse_links(&self, dir: &Path) -> io::Result<()> {
        let inside = match dir.strip_prefix(&self.0) {
            Ok(p) => p.to_path_buf(),
            Err(_) => std::path::absolute(dir)?
                .strip_prefix(&self.0)
                .map_err(|_| io::Error::other("it is not in the takes directory"))?
                .to_path_buf(),
        };
        let mut at = self.0.clone();
        for part in inside.components() {
            at.push(part);
            match std::fs::symlink_metadata(&at) {
                Ok(m) if m.file_type().is_symlink() => {
                    return Err(io::Error::other(LinkedDir(at)));
                }
                Ok(_) => {}
                Err(e) if e.kind() == io::ErrorKind::NotFound => break,
                Err(e) => return Err(e),
            }
        }
        Ok(())
    }

    /// Opens the regular file at `path` for reading.
    pub fn open(&self, path: &Path) -> io::Result<File> {
        self.check(path)?;
        regular(path)?;
        checked(path, OpenOptions::new().read(true))
    }

    /// The whole content of the regular file at `path`.
    pub fn read(&self, path: &Path) -> io::Result<Vec<u8>> {
        let mut data = Vec::new();
        self.open(path)?.read_to_end(&mut data)?;
        Ok(data)
    }

    /// The content of the regular file at `path`, reading at most `limit + 1` bytes, so a
    /// caller expecting `limit` bytes sees that the file is longer without reading it all.
    pub fn read_at_most(&self, path: &Path, limit: u64) -> io::Result<Vec<u8>> {
        let mut data = Vec::new();
        self.open(path)?
            .take(limit.saturating_add(1))
            .read_to_end(&mut data)?;
        Ok(data)
    }

    /// Creates the file at `path`, or truncates it if it is a regular file.
    pub fn create(&self, path: &Path) -> io::Result<File> {
        self.check(path)?;
        not_a_link(path)?;
        checked(
            path,
            OpenOptions::new().write(true).create(true).truncate(true),
        )
    }

    /// Opens the file at `path` for appending, creating it if needed.
    pub fn append(&self, path: &Path) -> io::Result<File> {
        self.check(path)?;
        not_a_link(path)?;
        checked(path, OpenOptions::new().append(true).create(true))
    }

    /// Creates a new file at `path`, failing if anything, a symbolic link included, is
    /// already there.
    pub fn create_new(&self, path: &Path) -> io::Result<File> {
        self.check(path)?;
        OpenOptions::new().write(true).create_new(true).open(path)
    }

    /// Replaces the file at `path` with `bytes`, written and synced under the temporary
    /// name `tmp` first and then renamed, so `path` is never seen half-written. Whatever
    /// is at `tmp` beforehand (a copy a stopped run left, or a link) is removed, not
    /// written through; the temporary file is removed if the replacement fails.
    pub fn replace(&self, path: &Path, tmp: &Path, bytes: &[u8]) -> io::Result<()> {
        self.check(path)?;
        match self.remove_file(tmp) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
            _ => {}
        }
        let mut file = self.create_new(tmp)?;
        let replaced = file
            .write_all(bytes)
            .and_then(|()| file.sync_all())
            .and_then(|()| self.rename(tmp, path));
        if replaced.is_err() {
            let _ = self.remove_file(tmp);
        }
        replaced
    }

    /// Renames `from` to `to`. A link at either name is renamed or replaced itself.
    pub fn rename(&self, from: &Path, to: &Path) -> io::Result<()> {
        self.check(from)?;
        self.check(to)?;
        std::fs::rename(from, to)
    }

    /// Removes the file at `path`, or the link there, never its target.
    pub fn remove_file(&self, path: &Path) -> io::Result<()> {
        self.check(path)?;
        std::fs::remove_file(path)
    }

    /// Creates the directory `dir` and the missing ones above it.
    pub fn create_dir_all(&self, dir: &Path) -> io::Result<()> {
        self.refuse_links(dir)?;
        std::fs::create_dir_all(dir)
    }

    /// Lists the directory `dir`.
    pub fn read_dir(&self, dir: &Path) -> io::Result<ReadDir> {
        self.refuse_links(dir)?;
        std::fs::read_dir(dir)
    }

    /// Refuses a take at `path` that a recording could not read, and so could not replace
    /// (ADR 0003 items 9 and 10). A missing one is fine.
    pub fn replaceable(&self, path: &Path) -> io::Result<()> {
        match self.open(path) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        }
    }

    /// Whether `path` is a regular file that [`TakesDir::open`] would not refuse.
    pub fn is_file(&self, path: &Path) -> bool {
        self.check(path).and_then(|()| regular(path)).is_ok()
    }
}

fn not_a_link(path: &Path) -> io::Result<()> {
    match std::fs::symlink_metadata(path) {
        Ok(m) if m.file_type().is_symlink() => Err(symlink()),
        Ok(m) if !m.is_file() => Err(not_regular()),
        _ => Ok(()),
    }
}

fn regular(path: &Path) -> io::Result<()> {
    let m = std::fs::symlink_metadata(path)?;
    if m.file_type().is_symlink() {
        return Err(symlink());
    }
    if !m.is_file() {
        return Err(not_regular());
    }
    Ok(())
}

fn checked(path: &Path, options: &mut OpenOptions) -> io::Result<File> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW);
    }
    let file = options.open(path).map_err(|e| {
        if std::fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_symlink()) {
            symlink()
        } else {
            e
        }
    })?;
    if !file.metadata()?.is_file() {
        return Err(not_regular());
    }
    Ok(file)
}

fn symlink() -> io::Error {
    io::Error::other(LINK)
}

fn not_regular() -> io::Error {
    io::Error::other("it is not a regular file")
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink as link;

    #[test]
    fn links_are_refused_and_never_written_through() {
        let dir = tempfile::tempdir().unwrap();
        let takes = TakesDir::new(dir.path());
        let victim = dir.path().join("victim.txt");
        std::fs::write(&victim, b"precious").unwrap();
        let linked = dir.path().join("x.take");
        link(&victim, &linked).unwrap();
        for e in [
            takes.read(&linked).unwrap_err(),
            takes.read_at_most(&linked, 3).unwrap_err(),
            takes.create(&linked).unwrap_err(),
            takes.append(&linked).unwrap_err(),
            takes.create_new(&linked).unwrap_err(),
        ] {
            assert!(
                e.to_string().contains("symbolic link") || e.kind() == io::ErrorKind::AlreadyExists,
                "{e}"
            );
        }
        let tmp = dir.path().join("x.take.tmp");
        link(&victim, &tmp).unwrap();
        let file = dir.path().join("y.take");
        takes.replace(&file, &tmp, b"new").unwrap();
        assert_eq!(std::fs::read(&victim).unwrap(), b"precious");
        assert_eq!(std::fs::read(&file).unwrap(), b"new");
        assert!(std::fs::symlink_metadata(&tmp).is_err());
    }

    #[test]
    fn reads_stop_after_the_limit() {
        let dir = tempfile::tempdir().unwrap();
        let takes = TakesDir::new(dir.path());
        let f = dir.path().join("blob");
        std::fs::write(&f, b"0123456789").unwrap();
        assert_eq!(takes.read_at_most(&f, 3).unwrap(), b"0123");
        assert_eq!(takes.read_at_most(&f, 20).unwrap(), b"0123456789");
        std::fs::create_dir(dir.path().join("d")).unwrap();
        let e = takes.read(&dir.path().join("d")).unwrap_err();
        assert!(e.to_string().contains("not a regular file"), "{e}");
    }

    #[test]
    fn every_operation_refuses_a_linked_directory() {
        let dir = tempfile::tempdir().unwrap();
        let (root, outside) = (dir.path().join("takes"), dir.path().join("outside"));
        std::fs::create_dir_all(root.join("real")).unwrap();
        std::fs::create_dir_all(outside.join("sub")).unwrap();
        std::fs::write(outside.join("a"), b"precious").unwrap();
        std::fs::write(outside.join("sub/a"), b"precious").unwrap();
        std::fs::write(root.join("real/b"), b"own").unwrap();
        link(&outside, root.join("out")).unwrap();
        link("nowhere", root.join("dangling")).unwrap();
        link("loop", root.join("loop")).unwrap();
        link("..", root.join("real/up")).unwrap();
        let takes = TakesDir::new(&root);
        let b = root.join("real/b");
        for at in ["out", "dangling", "loop", "real/up", "out/sub"] {
            let a = root.join(at).join("a");
            let named = root.join(if at == "out/sub" { "out" } else { at });
            let errors = [
                takes.open(&a).map(drop),
                takes.read(&a).map(drop),
                takes.read_at_most(&a, 3).map(drop),
                takes.create(&a).map(drop),
                takes.append(&a).map(drop),
                takes.create_new(&a).map(drop),
                takes.replace(&a, &b, b"new"),
                takes.replace(&b, &a, b"new"),
                takes.rename(&a, &b),
                takes.rename(&b, &a),
                takes.remove_file(&a),
                takes.create_dir_all(&root.join(at)),
                takes.create_dir_all(&a),
                takes.read_dir(&root.join(at)).map(drop),
            ];
            for (n, result) in errors.into_iter().enumerate() {
                let e = result.expect_err(&format!("{at}: operation {n}"));
                assert!(LinkedDir::is(&e), "{at}: operation {n}: {e}");
                assert_eq!(e.to_string(), LinkedDir(named.clone()).to_string());
            }
            assert!(!takes.is_file(&a));
        }
        assert_eq!(std::fs::read(outside.join("a")).unwrap(), b"precious");
        assert_eq!(std::fs::read(outside.join("sub/a")).unwrap(), b"precious");
        assert_eq!(std::fs::read(&b).unwrap(), b"own");
        assert_eq!(std::fs::read_dir(&outside).unwrap().count(), 2);
        assert!(std::fs::symlink_metadata(root.join("nowhere")).is_err());
    }

    #[test]
    fn a_path_outside_the_takes_directory_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let takes = TakesDir::new(&dir.path().join("takes"));
        let e = takes.create(&dir.path().join("x.take")).unwrap_err();
        assert!(e.to_string().contains("not in the takes directory"), "{e}");
        assert!(!dir.path().join("x.take").exists());
    }

    #[test]
    fn around_finds_the_takes_directory_above_a_file() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("takes");
        std::fs::create_dir(&root).unwrap();
        link("takes", dir.path().join("alias")).unwrap();
        link(".", root.join("loop")).unwrap();
        for (file, found) in [
            ("takes/t/a.take", "takes"),
            ("alias/t/a.take", "alias"),
            ("takes/loop/t/a.take", "takes"),
            ("takes/a.take", "takes"),
            ("elsewhere/a.take", "elsewhere"),
        ] {
            let around = TakesDir::around(&dir.path().join(file), &root);
            assert_eq!(around.path(), dir.path().join(found), "{file}");
        }
    }
}
