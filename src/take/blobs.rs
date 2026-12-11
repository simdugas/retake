//! Blob files (ADR 0009 items 3–5): content stored unscanned by opt-in
//! (`--allow-unscanned`) lives in one content-addressed directory, `_blobs/` at the root
//! of the takes directory, shared by every take:
//!
//! ```text
//! tests/takes/_blobs/sha256-<64 hex>.png
//! ```
//!
//! The take refers to a blob with `{"blob":"sha256:…","bytes":N,"media_type":"image/png"}`,
//! either as a whole body (`body_blob`) or inside a JSON body, where it takes the place of
//! a base64 block's `data`. The file holds the decoded bytes, so the extension comes from
//! the media type (`bin` when unknown) and a reviewer can open it.
//!
//! Blobs are written before the record that refers to them (item 4), so a finished take
//! never refers to a missing blob, and every blob a take refers to is checked when the
//! take is loaded (item 5).

use super::files::{LinkedDir, TakesDir};
use crate::redact::body::sha256;
use anyhow::Context;
use bytes::Bytes;
use serde_json::{Map, Value, json};
use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

/// The blob directory's name, at the root of the takes directory.
pub const DIR: &str = "_blobs";

/// A reference to a blob, as stored in a take.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct BlobRef {
    /// `sha256:` and 64 lowercase hex digits, of the decoded content.
    pub hash: String,
    pub bytes: usize,
    pub media_type: String,
}

impl BlobRef {
    pub fn of(data: &[u8], media_type: &str) -> BlobRef {
        BlobRef {
            hash: sha256(data),
            bytes: data.len(),
            media_type: media_type.to_owned(),
        }
    }

    pub fn to_json(&self) -> Value {
        json!({"blob": self.hash, "bytes": self.bytes, "media_type": self.media_type})
    }

    /// The reference in `map`, if it holds one: `blob`, `bytes` and `media_type`, other
    /// keys allowed (a base64 block keeps its `type`).
    pub fn from_map(map: &Map<String, Value>) -> Option<BlobRef> {
        let hash = map.get("blob")?.as_str()?;
        Some(BlobRef {
            hash: valid_hash(hash)?.to_owned(),
            bytes: usize::try_from(map.get("bytes")?.as_u64()?).ok()?,
            media_type: map.get("media_type")?.as_str()?.to_owned(),
        })
    }

    pub fn from_json(v: &Value) -> Option<BlobRef> {
        BlobRef::from_map(v.as_object()?)
    }

    /// `sha256-<hex>.<ext>`.
    pub fn file_name(&self) -> String {
        let hex = self.hash.strip_prefix("sha256:").unwrap_or(&self.hash);
        format!("sha256-{hex}.{}", extension(&self.media_type))
    }
}

fn valid_hash(hash: &str) -> Option<&str> {
    let hex = hash.strip_prefix("sha256:")?;
    (hex.len() == 64
        && hex
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)))
    .then_some(hash)
}

/// The file extension for a media type: the common ones by name, `bin` otherwise.
pub fn extension(media_type: &str) -> &'static str {
    let media = media_type
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    match media.as_str() {
        "image/png" => "png",
        "image/jpeg" | "image/jpg" => "jpg",
        "image/gif" => "gif",
        "image/webp" => "webp",
        "image/svg+xml" => "svg",
        "image/bmp" => "bmp",
        "image/tiff" => "tiff",
        "image/heic" => "heic",
        "application/pdf" => "pdf",
        "application/zip" => "zip",
        "application/gzip" => "gz",
        "application/json" => "json",
        "audio/wav" | "audio/x-wav" | "audio/wave" => "wav",
        "audio/mpeg" | "audio/mp3" => "mp3",
        "audio/ogg" => "ogg",
        "audio/flac" => "flac",
        "audio/webm" | "video/webm" => "webm",
        "video/mp4" => "mp4",
        "text/plain" => "txt",
        "text/csv" => "csv",
        "text/html" => "html",
        "text/markdown" => "md",
        _ => "bin",
    }
}

/// Every blob reference anywhere in `value`.
pub fn references(value: &Value, out: &mut BTreeSet<BlobRef>) {
    match value {
        Value::Object(map) => {
            if let Some(r) = BlobRef::from_map(map) {
                out.insert(r);
            }
            for v in map.values() {
                references(v, out);
            }
        }
        Value::Array(items) => items.iter().for_each(|v| references(v, out)),
        _ => {}
    }
}

/// The `_blobs/` directory of one takes directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BlobDir {
    pub dir: PathBuf,
    takes_dir: TakesDir,
}

impl BlobDir {
    /// `<takes_dir>/_blobs`.
    pub fn of_takes_dir(takes_dir: &Path) -> BlobDir {
        BlobDir {
            dir: takes_dir.join(DIR),
            takes_dir: TakesDir::new(takes_dir),
        }
    }

    /// For a take with no takes directory given: the nearest ancestor of the take's
    /// directory holding `_blobs/`, else the take's own directory.
    pub fn near(take: &Path) -> BlobDir {
        let parent = take.parent().unwrap_or(Path::new("."));
        parent
            .ancestors()
            .find(|a| holds_blobs(a))
            .map_or_else(|| BlobDir::of_takes_dir(parent), BlobDir::of_takes_dir)
    }

    /// For a take found under `root` (e.g. by `retake check --takes-dir root`, which may
    /// span several takes directories): the `_blobs/` of the take's own takes directory,
    /// i.e. the nearest ancestor of the take's directory, up to `root`, holding `_blobs/`;
    /// else `root`'s.
    pub fn within(root: &Path, take: &Path) -> BlobDir {
        take.parent()
            .into_iter()
            .flat_map(Path::ancestors)
            .take_while(|a| a.starts_with(root))
            .find(|a| holds_blobs(a))
            .map_or_else(
                || BlobDir::of_takes_dir(root),
                |a| BlobDir {
                    dir: a.join(DIR),
                    takes_dir: TakesDir::new(root),
                },
            )
    }

    pub fn path(&self, r: &BlobRef) -> PathBuf {
        self.dir.join(r.file_name())
    }

    /// Writes `data` as the blob `r` unless an intact copy is already there. The file is
    /// written under a temporary name of its own and renamed, so it is never seen
    /// half-written, and writers of the same blob, in this process or another, do not
    /// disturb each other.
    pub fn write(&self, r: &BlobRef, data: &[u8]) -> anyhow::Result<()> {
        static WRITES: AtomicU64 = AtomicU64::new(0);
        let path = self.path(r);
        if self.read(r).is_ok() {
            return Ok(());
        }
        match self.takes_dir.create_dir_all(&self.dir) {
            Err(e) if LinkedDir::is(&e) => return Err(e.into()),
            created => {
                created
                    .with_context(|| format!("cannot create {}", crate::escape::path(&self.dir)))?;
            }
        }
        let tmp = self.dir.join(format!(
            ".{}.{}-{}.tmp",
            r.file_name(),
            std::process::id(),
            WRITES.fetch_add(1, Ordering::Relaxed)
        ));
        let written = self
            .takes_dir
            .create_new(&tmp)
            .and_then(|mut f| std::io::Write::write_all(&mut f, data).and_then(|()| f.sync_all()))
            .with_context(|| format!("cannot write {}", crate::escape::path(&tmp)))
            .and_then(|()| {
                self.takes_dir
                    .rename(&tmp, &path)
                    .with_context(|| format!("cannot write {}", crate::escape::path(&path)))
            });
        if written.is_err() {
            let _ = self.takes_dir.remove_file(&tmp);
            if self.read(r).is_ok() {
                return Ok(());
            }
        }
        written
    }

    /// The blob's content, checked against its hash and size (ADR 0009 item 5). A blob
    /// that is a symbolic link, or in a linked `_blobs/`, is refused, and no more than its size and one byte is read.
    pub fn read(&self, r: &BlobRef) -> anyhow::Result<Vec<u8>> {
        let path = self.path(r);
        let limit = u64::try_from(r.bytes).unwrap_or(u64::MAX);
        let data = match self.takes_dir.read_at_most(&path, limit) {
            Ok(d) => d,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                anyhow::bail!("blob {} is missing", crate::escape::path(&path))
            }
            Err(e) if LinkedDir::is(&e) => {
                anyhow::bail!("cannot read blob {}: {e}", r.file_name())
            }
            Err(e) => anyhow::bail!("cannot read blob {}: {e}", crate::escape::path(&path)),
        };
        anyhow::ensure!(
            data.len() == r.bytes && sha256(&data) == r.hash,
            "blob {} was changed: it no longer matches its hash",
            crate::escape::path(&path)
        );
        Ok(data)
    }

    /// Whether the blob's file is there. Its content is not checked.
    pub fn holds(&self, r: &BlobRef) -> bool {
        self.takes_dir.is_file(&self.path(r))
    }

    /// Every file in the directory, sorted; none when it does not exist.
    pub fn files(&self) -> anyhow::Result<Vec<PathBuf>> {
        let entries = match self.takes_dir.read_dir(&self.dir) {
            Ok(e) => e,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => anyhow::bail!("cannot read {}: {e}", crate::escape::path(&self.dir)),
        };
        let mut files: Vec<PathBuf> = entries
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.is_file())
            .collect();
        files.sort();
        Ok(files)
    }
}

/// Whether `dir` has a `_blobs/`. A symbolic link there counts wherever it leads, so that
/// it is refused (ADR 0003 item 10).
fn holds_blobs(dir: &Path) -> bool {
    let blobs = dir.join(DIR);
    blobs.is_dir() || blobs.is_symlink()
}

/// Where blob content comes from when a stored body is put back in wire form.
pub trait BlobSource {
    /// The content of the blob `r`, verified (ADR 0009 item 5).
    fn content(&self, r: &BlobRef) -> anyhow::Result<Bytes>;
}

impl BlobSource for BlobDir {
    fn content(&self, r: &BlobRef) -> anyhow::Result<Bytes> {
        self.read(r).map(Bytes::from)
    }
}

/// How many bytes of blob content the references in one take may stand for in total
/// when it is loaded (ADR 0009 item 5).
pub const LOAD_LIMIT: u64 = 1 << 30;

/// The blobs of one take while it is loaded (ADR 0009 item 5): each distinct blob is read
/// and verified once and its content shared by every reference to it, and the content
/// the references stand for, counted once per reference, may not exceed a limit
/// ([`LOAD_LIMIT`]), so a small take cannot make a load allocate without bound.
pub struct TakeBlobs<'a> {
    dir: &'a BlobDir,
    read: RefCell<BTreeMap<BlobRef, Bytes>>,
    used: Cell<u64>,
    limit: u64,
}

impl<'a> TakeBlobs<'a> {
    pub fn new(dir: &'a BlobDir) -> TakeBlobs<'a> {
        TakeBlobs::with_limit(dir, LOAD_LIMIT)
    }

    pub fn with_limit(dir: &'a BlobDir, limit: u64) -> TakeBlobs<'a> {
        TakeBlobs {
            dir,
            read: RefCell::new(BTreeMap::new()),
            used: Cell::new(0),
            limit,
        }
    }

    /// Checks that the blob `r` exists and matches its hash, reading it the first time.
    pub fn verify(&self, r: &BlobRef) -> anyhow::Result<Bytes> {
        if let Some(data) = self.read.borrow().get(r) {
            return Ok(data.clone());
        }
        let data = Bytes::from(self.dir.read(r)?);
        self.read.borrow_mut().insert(r.clone(), data.clone());
        Ok(data)
    }
}

impl BlobSource for TakeBlobs<'_> {
    fn content(&self, r: &BlobRef) -> anyhow::Result<Bytes> {
        let used = self
            .used
            .get()
            .saturating_add(u64::try_from(r.bytes).unwrap_or(u64::MAX));
        anyhow::ensure!(
            used <= self.limit,
            "its blob references stand for more than {} MiB of content in total; a take \
             that refers to the same blob this many times is refused",
            self.limit >> 20
        );
        self.used.set(used);
        self.verify(r)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_and_references() {
        let r = BlobRef::of(b"png bytes", "image/png");
        assert!(r.file_name().starts_with("sha256-") && r.file_name().ends_with(".png"));
        assert_eq!(BlobRef::from_json(&r.to_json()), Some(r.clone()));
        assert_eq!(extension("application/x-unknown"), "bin");
        assert_eq!(extension("Image/JPEG"), "jpg");
        let bad = json!({"blob": "sha256:../../etc/passwd", "bytes": 1, "media_type": "x/y"});
        assert_eq!(BlobRef::from_json(&bad), None);
        let mut found = BTreeSet::new();
        let mut block = r.to_json();
        block["type"] = json!("base64");
        references(
            &json!({"a": [{"source": block}], "b": r.to_json()}),
            &mut found,
        );
        assert_eq!(found.into_iter().collect::<Vec<_>>(), [r]);
    }

    #[test]
    fn writes_once_and_verifies() {
        let dir = tempfile::tempdir().unwrap();
        let blobs = BlobDir::of_takes_dir(dir.path());
        let r = BlobRef::of(b"content", "application/pdf");
        assert!(
            blobs
                .read(&r)
                .unwrap_err()
                .to_string()
                .contains("is missing")
        );
        blobs.write(&r, b"content").unwrap();
        blobs.write(&r, b"content").unwrap();
        assert_eq!(blobs.read(&r).unwrap(), b"content");
        assert_eq!(blobs.files().unwrap().len(), 1);
        std::fs::write(blobs.path(&r), b"changed").unwrap();
        let e = blobs.read(&r).unwrap_err().to_string();
        assert!(e.contains("was changed"), "{e}");
        blobs.write(&r, b"content").unwrap();
        assert_eq!(blobs.read(&r).unwrap(), b"content");

        let take = dir.path().join("sub/dir/x.take");
        assert_eq!(BlobDir::near(&take), blobs);
    }

    #[cfg(unix)]
    #[test]
    fn links_are_never_read_or_written_through() {
        let dir = tempfile::tempdir().unwrap();
        let blobs = BlobDir::of_takes_dir(dir.path());
        std::fs::create_dir(&blobs.dir).unwrap();
        let r = BlobRef::of(b"content", "application/pdf");
        let elsewhere = dir.path().join("elsewhere.pdf");
        std::fs::write(&elsewhere, b"content").unwrap();
        std::os::unix::fs::symlink(&elsewhere, blobs.path(&r)).unwrap();
        let e = format!("{:#}", blobs.read(&r).unwrap_err());
        assert!(e.contains("symbolic link"), "{e}");

        let victim = dir.path().join("victim.txt");
        std::fs::write(&victim, b"precious").unwrap();
        let old_tmp = format!(".{}.{}.tmp", r.file_name(), std::process::id());
        std::os::unix::fs::symlink(&victim, blobs.dir.join(old_tmp)).unwrap();
        blobs.write(&r, b"content").unwrap();
        assert_eq!(std::fs::read(&victim).unwrap(), b"precious");
        assert_eq!(std::fs::read(&elsewhere).unwrap(), b"content");
        assert!(std::fs::symlink_metadata(blobs.path(&r)).unwrap().is_file());
        assert_eq!(blobs.read(&r).unwrap(), b"content");
    }

    #[test]
    fn concurrent_writers_of_one_blob_all_succeed() {
        let dir = tempfile::tempdir().unwrap();
        let blobs = BlobDir::of_takes_dir(dir.path());
        let data = vec![7u8; 1 << 20];
        let r = BlobRef::of(&data, "image/png");
        for _ in 0..25 {
            let _ = std::fs::remove_file(blobs.path(&r));
            let start = std::sync::Barrier::new(4);
            let failed: Vec<String> = std::thread::scope(|s| {
                let writers: Vec<_> = (0..4)
                    .map(|_| {
                        s.spawn(|| {
                            start.wait();
                            blobs.write(&r, &data)
                        })
                    })
                    .collect();
                writers
                    .into_iter()
                    .filter_map(|w| w.join().unwrap().err().map(|e| format!("{e:#}")))
                    .collect()
            });
            assert!(failed.is_empty(), "{failed:?}");
            assert_eq!(blobs.read(&r).unwrap(), data);
        }
        assert_eq!(blobs.files().unwrap(), [blobs.path(&r)]);
    }

    #[test]
    fn within_finds_the_takes_directory_of_a_take() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("examples");
        let nested = root.join("docs/takes");
        std::fs::create_dir_all(nested.join(DIR)).unwrap();
        std::fs::create_dir_all(root.join("refund")).unwrap();
        let take = nested.join("test_a.py/test_b.take");
        let nested_blobs = BlobDir {
            dir: nested.join(DIR),
            takes_dir: TakesDir::new(&root),
        };
        assert_eq!(BlobDir::within(&root, &take), nested_blobs);
        assert_eq!(
            BlobDir::within(&root, &nested.join("_session.take")),
            nested_blobs
        );
        std::fs::create_dir_all(dir.path().join(DIR)).unwrap();
        let take = root.join("refund/_main.take");
        assert_eq!(BlobDir::within(&root, &take), BlobDir::of_takes_dir(&root));
    }
}
