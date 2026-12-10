//! Files in a takes directory, opened without following symbolic links (ADR 0003 item 10).
//!
//! A takes directory is committed, so it can hold anything a commit can: a take,
//! `.partial`, blob, `_resource.take`, or one of their temporary names that is a symbolic
//! link to a file elsewhere. Every take file is read or written through these functions,
//! which refuse a symbolic link or anything else that is not a regular file, and create
//! temporary files only under a name that did not exist.
//!
//! Their errors do not name the file, like any other [`io::Error`]: the caller does.

use std::fs::{File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::Path;

/// Why a symbolic link is refused.
pub const LINK: &str = "it is a symbolic link; Retake does not follow links in a takes directory";

/// Opens the regular file at `path` for reading.
pub fn open(path: &Path) -> io::Result<File> {
    regular(path)?;
    checked(path, OpenOptions::new().read(true))
}

/// The whole content of the regular file at `path`.
pub fn read(path: &Path) -> io::Result<Vec<u8>> {
    let mut data = Vec::new();
    open(path)?.read_to_end(&mut data)?;
    Ok(data)
}

/// The content of the regular file at `path`, reading at most `limit + 1` bytes, so a
/// caller expecting `limit` bytes sees that the file is longer without reading it all.
pub fn read_at_most(path: &Path, limit: u64) -> io::Result<Vec<u8>> {
    let mut data = Vec::new();
    open(path)?
        .take(limit.saturating_add(1))
        .read_to_end(&mut data)?;
    Ok(data)
}

/// Creates the file at `path`, or truncates it if it is a regular file.
pub fn create(path: &Path) -> io::Result<File> {
    not_a_link(path)?;
    checked(
        path,
        OpenOptions::new().write(true).create(true).truncate(true),
    )
}

/// Opens the file at `path` for appending, creating it if needed.
pub fn append(path: &Path) -> io::Result<File> {
    not_a_link(path)?;
    checked(path, OpenOptions::new().append(true).create(true))
}

/// Creates a new file at `path`, failing if anything, a symbolic link included, is
/// already there.
pub fn create_new(path: &Path) -> io::Result<File> {
    OpenOptions::new().write(true).create_new(true).open(path)
}

/// Replaces the file at `path` with `bytes`, written and synced under the temporary name
/// `tmp` first and then renamed, so `path` is never seen half-written. Whatever is at
/// `tmp` beforehand (a copy a stopped run left, or a link) is removed, not written
/// through; the temporary file is removed if the replacement fails.
pub fn replace(path: &Path, tmp: &Path, bytes: &[u8]) -> io::Result<()> {
    match std::fs::remove_file(tmp) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
        _ => {}
    }
    let mut file = create_new(tmp)?;
    let replaced = file
        .write_all(bytes)
        .and_then(|()| file.sync_all())
        .and_then(|()| std::fs::rename(tmp, path));
    if replaced.is_err() {
        let _ = std::fs::remove_file(tmp);
    }
    replaced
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
        let victim = dir.path().join("victim.txt");
        std::fs::write(&victim, b"precious").unwrap();
        let linked = dir.path().join("x.take");
        link(&victim, &linked).unwrap();
        for e in [
            read(&linked).unwrap_err(),
            read_at_most(&linked, 3).unwrap_err(),
            create(&linked).unwrap_err(),
            append(&linked).unwrap_err(),
            create_new(&linked).unwrap_err(),
        ] {
            assert!(
                e.to_string().contains("symbolic link") || e.kind() == io::ErrorKind::AlreadyExists,
                "{e}"
            );
        }
        let tmp = dir.path().join("x.take.tmp");
        link(&victim, &tmp).unwrap();
        replace(&dir.path().join("y.take"), &tmp, b"new").unwrap();
        assert_eq!(std::fs::read(&victim).unwrap(), b"precious");
        assert_eq!(std::fs::read(dir.path().join("y.take")).unwrap(), b"new");
        assert!(std::fs::symlink_metadata(&tmp).is_err());
    }

    #[test]
    fn reads_stop_after_the_limit() {
        let dir = tempfile::tempdir().unwrap();
        let f = dir.path().join("blob");
        std::fs::write(&f, b"0123456789").unwrap();
        assert_eq!(read_at_most(&f, 3).unwrap(), b"0123");
        assert_eq!(read_at_most(&f, 20).unwrap(), b"0123456789");
        let e = read(dir.path()).unwrap_err();
        assert!(e.to_string().contains("not a regular file"), "{e}");
    }
}
