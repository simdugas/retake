//! Multipart uploads (ADR 0009 items 11–12): `multipart/form-data` request bodies are
//! parsed into parts, so they can be stored, redacted and matched like JSON.
//!
//! A take stores the parts in order under `body_multipart`, without the boundary, which
//! is random on every run:
//!
//! ```text
//! "body_multipart": [
//!   {"name": "purpose", "text": "user_data"},
//!   {"name": "file", "filename": "photo.png", "media_type": "image/png",
//!    "withheld": "sha256:…", "bytes": 48213}
//! ]
//! ```
//!
//! Text fields (no filename, or text-like content) that are UTF-8 are stored as `text`,
//! redacted; their names and filenames are redacted too. Other parts are binary parts
//! (ADR 0009 items 1–3, 6): `withheld` and `bytes`, or `blob` and `bytes` when
//! `--allow-unscanned` covers their media type. For matching, the parts compare as the
//! JSON document `{"multipart": [...]}`, so normalization rules (raw paths such as
//! `/multipart/0/text`, or `all`) and media rules apply to them.
//!
//! Replay never sends a request body anywhere, so nothing rebuilds a multipart body from
//! a take; [`build`] does it with a fresh boundary for tools that need one.

use super::body::{BodyForm, MediaRange, Side, UnscannedPart, allowed, is_text_like, sha256};
use super::{Placeholders, patterns::PatternSet};
use crate::take::blobs::BlobRef;
use bytes::Bytes;
use serde_json::{Map, Value, json};

/// The key the parts are compared under (`{"multipart": [...]}`).
pub const KEY: &str = "multipart";

/// One part as received.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Part<'a> {
    pub name: Option<String>,
    pub filename: Option<String>,
    /// The part's `content-type`, lowercase, without parameters.
    pub media_type: Option<String>,
    pub data: &'a [u8],
}

/// The boundary of a `multipart/form-data` content type.
pub fn boundary(content_type: &str) -> Option<String> {
    let mut params = content_type.split(';');
    let media = params.next()?.trim();
    if !media.eq_ignore_ascii_case("multipart/form-data") {
        return None;
    }
    params.find_map(|p| {
        let (k, v) = p.split_once('=')?;
        k.trim()
            .eq_ignore_ascii_case("boundary")
            .then(|| v.trim().trim_matches('"').to_owned())
            .filter(|b| !b.is_empty())
    })
}

fn find(haystack: &[u8], needle: &[u8], from: usize) -> Option<usize> {
    haystack
        .get(from..)?
        .windows(needle.len())
        .position(|w| w == needle)
        .map(|i| from + i)
}

/// Splits `body` into its parts, or `None` when it is not well-formed.
pub fn parse<'a>(body: &'a [u8], boundary: &str) -> Option<Vec<Part<'a>>> {
    let delimiter = format!("--{boundary}");
    let delimiter = delimiter.as_bytes();
    // The first delimiter may follow a preamble; later ones follow CRLF.
    let mut at = if body.starts_with(delimiter) {
        0
    } else {
        find(body, &[b"\r\n", delimiter].concat(), 0)? + 2
    };
    let next = [b"\r\n", delimiter].concat();
    let mut parts = Vec::new();
    loop {
        at += delimiter.len();
        let rest = body.get(at..)?;
        if rest.starts_with(b"--") {
            return Some(parts);
        }
        at += if rest.starts_with(b"\r\n") {
            2
        } else {
            return None;
        };
        let head_end = find(body, b"\r\n\r\n", at)?;
        let head = std::str::from_utf8(&body[at..head_end]).ok()?;
        let data_start = head_end + 4;
        let data_end = find(body, &next, data_start)?;
        let mut part = Part {
            name: None,
            filename: None,
            media_type: None,
            data: &body[data_start..data_end],
        };
        for line in head.split("\r\n") {
            let (name, value) = line.split_once(':')?;
            match name.trim().to_ascii_lowercase().as_str() {
                "content-disposition" => {
                    for param in value.split(';').skip(1) {
                        let Some((k, v)) = param.split_once('=') else {
                            continue;
                        };
                        let v = v.trim().trim_matches('"').to_owned();
                        match k.trim().to_ascii_lowercase().as_str() {
                            "name" => part.name = Some(v),
                            "filename" => part.filename = Some(v),
                            _ => {}
                        }
                    }
                }
                "content-type" => {
                    part.media_type = Some(
                        value
                            .split(';')
                            .next()
                            .unwrap_or("")
                            .trim()
                            .to_ascii_lowercase(),
                    );
                }
                _ => {}
            }
        }
        parts.push(part);
        at = data_end + 2;
    }
}

/// The parts of a multipart request as stored (see the module docs). Binary parts go to
/// blobs when `allow` covers them, and are pushed to `unscanned`.
pub fn store(
    parts: &[Part<'_>],
    patterns: &PatternSet,
    allow: &[MediaRange],
    placeholders: &mut Placeholders,
    unscanned: &mut Vec<UnscannedPart>,
) -> BodyForm {
    let mut out = Vec::with_capacity(parts.len());
    for (i, part) in parts.iter().enumerate() {
        let mut stored = Map::new();
        if let Some(name) = &part.name {
            stored.insert("name".into(), Value::String(name.clone()));
        }
        if let Some(filename) = &part.filename {
            stored.insert("filename".into(), Value::String(filename.clone()));
        }
        if let Some(media) = &part.media_type {
            stored.insert("media_type".into(), Value::String(media.clone()));
        }
        let text_like = match &part.media_type {
            None => part.filename.is_none(),
            Some(m) => is_text_like(m),
        };
        match std::str::from_utf8(part.data) {
            Ok(text) if text_like => {
                stored.insert("text".into(), Value::String(text.to_owned()));
            }
            _ => {
                let media = part
                    .media_type
                    .clone()
                    .unwrap_or_else(|| "application/octet-stream".to_owned());
                stored.insert("media_type".into(), Value::String(media.clone()));
                let blob = BlobRef::of(part.data, &media);
                stored.insert("bytes".into(), Value::from(blob.bytes));
                if allowed(allow, &media) {
                    stored.insert("blob".into(), Value::String(blob.hash.clone()));
                    unscanned.push(UnscannedPart {
                        record: Side::Request.name(),
                        pointer: format!("/{i}"),
                        blob,
                        data: Bytes::copy_from_slice(part.data),
                    });
                } else {
                    stored.insert("withheld".into(), Value::String(sha256(part.data)));
                }
            }
        }
        out.push(Value::Object(stored));
    }
    let mut value = Value::Array(out);
    placeholders.redact_json(patterns, &mut value);
    let Value::Array(parts) = value else {
        unreachable!("redaction keeps the shape")
    };
    BodyForm::Multipart(parts)
}

/// The JSON document stored parts compare as.
pub fn comparable(parts: &[Value]) -> Value {
    json!({ KEY: parts })
}

/// A `multipart/form-data` body from stored parts with a fresh boundary: `(content type,
/// body)`. Fails on a withheld part, whose content was never stored; blob parts need
/// their content from `blob`.
pub fn build(
    parts: &[Value],
    blob: impl Fn(&BlobRef) -> anyhow::Result<Vec<u8>>,
) -> anyhow::Result<(String, Vec<u8>)> {
    let boundary = format!("retake-{}", &sha256(&rand_bytes())[7..31]);
    let mut body = Vec::new();
    for part in parts {
        let map = part
            .as_object()
            .ok_or_else(|| anyhow::anyhow!("part is not an object"))?;
        let field = |k: &str| map.get(k).and_then(Value::as_str);
        let data = if let Some(text) = field("text") {
            text.as_bytes().to_vec()
        } else if let Some(r) = BlobRef::from_map(map) {
            blob(&r)?
        } else {
            anyhow::bail!(
                "part {:?} was withheld: its content was not stored",
                field("name")
            );
        };
        body.extend_from_slice(
            format!("--{boundary}\r\ncontent-disposition: form-data").as_bytes(),
        );
        if let Some(name) = field("name") {
            body.extend_from_slice(format!("; name=\"{name}\"").as_bytes());
        }
        if let Some(filename) = field("filename") {
            body.extend_from_slice(format!("; filename=\"{filename}\"").as_bytes());
        }
        body.extend_from_slice(b"\r\n");
        if let Some(media) = field("media_type") {
            body.extend_from_slice(format!("content-type: {media}\r\n").as_bytes());
        }
        body.extend_from_slice(b"\r\n");
        body.extend_from_slice(&data);
        body.extend_from_slice(b"\r\n");
    }
    body.extend_from_slice(format!("--{boundary}--\r\n").as_bytes());
    Ok((format!("multipart/form-data; boundary={boundary}"), body))
}

/// Some bytes that differ between calls, for boundaries (not for secrets).
fn rand_bytes() -> Vec<u8> {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    let mut out = now.as_nanos().to_le_bytes().to_vec();
    out.extend(std::process::id().to_le_bytes());
    out
}

#[cfg(test)]
mod tests {
    use super::super::patterns::{BUILTINS, Pattern};
    use super::*;

    const GH: &str = "ghp_abcdefghijklmnopqrstuvwxyz0123456789";

    fn body(boundary: &str, file: &[u8]) -> Vec<u8> {
        let mut b = format!(
            "preamble\r\n--{boundary}\r\nContent-Disposition: form-data; name=\"purpose\"\r\n\r\n\
             notes {GH}\r\n--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; \
             filename=\"a.png\"\r\nContent-Type: image/png\r\n\r\n"
        )
        .into_bytes();
        b.extend_from_slice(file);
        b.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
        b
    }

    fn set() -> PatternSet {
        PatternSet::new(Vec::new(), BUILTINS.iter().map(Pattern::builtin).collect())
    }

    #[test]
    fn finds_the_boundary() {
        assert_eq!(
            boundary("multipart/form-data; boundary=\"abc\"").as_deref(),
            Some("abc")
        );
        assert_eq!(
            boundary("Multipart/Form-Data;boundary=x-1").as_deref(),
            Some("x-1")
        );
        assert_eq!(boundary("multipart/mixed; boundary=x"), None);
        assert_eq!(boundary("multipart/form-data"), None);
    }

    #[test]
    fn parses_and_stores_parts_whatever_the_boundary() {
        let png = b"\x89PNG\r\n\x1a\n\r\n--not-it\r\n".to_vec();
        let stored = |boundary: &str, allow: &[&str]| {
            let b = body(boundary, &png);
            let parts = parse(&b, boundary).unwrap();
            assert_eq!(parts.len(), 2);
            assert_eq!(parts[1].data, &png[..]);
            let allow: Vec<MediaRange> = allow
                .iter()
                .map(|a| MediaRange::parse(a).unwrap())
                .collect();
            let mut unscanned = Vec::new();
            let form = store(
                &parts,
                &set(),
                &allow,
                &mut Placeholders::default(),
                &mut unscanned,
            );
            (form, unscanned)
        };
        let (a, _) = stored("----a1", &[]);
        let (b, _) = stored("XyZ-other", &[]);
        assert_eq!(a, b);
        let BodyForm::Multipart(parts) = a else {
            panic!()
        };
        assert_eq!(
            parts,
            [
                json!({"name": "purpose", "text": "notes <redacted:github-token:1>"}),
                json!({"name": "file", "filename": "a.png", "media_type": "image/png",
                       "withheld": sha256(&png), "bytes": png.len()})
            ]
        );
        let (form, unscanned) = stored("b", &["image/*"]);
        let BodyForm::Multipart(parts) = form else {
            panic!()
        };
        assert_eq!(parts[1]["blob"], sha256(&png));
        assert_eq!(unscanned[0].pointer, "/1");
        assert_eq!(&unscanned[0].data[..], &png[..]);

        // Rebuilt with a fresh boundary, it parses back to the same parts.
        let data = png.clone();
        let (ct, rebuilt) = build(&parts, |_| Ok(data.clone())).unwrap();
        let again = parse(&rebuilt, &boundary(&ct).unwrap()).unwrap();
        assert_eq!(again[1].data, &png[..]);
        assert_eq!(again[0].name.as_deref(), Some("purpose"));
    }

    #[test]
    fn malformed_bodies_are_not_parts() {
        assert!(parse(b"no delimiter at all", "b").is_none());
        assert!(parse(b"--b\r\nContent-Disposition: form-data\r\n\r\ncut", "b").is_none());
    }
}
