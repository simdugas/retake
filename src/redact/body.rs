//! What becomes of a body before it is stored (ADR 0005 items 3 and 9, ADR 0009).
//!
//! A body Retake can scan (UTF-8 JSON or text) is redacted. One it cannot scan
//! (compressed with an encoding Retake cannot decode, binary media types, invalid UTF-8)
//! is withheld: replaced by its SHA-256 and size. Inside a JSON body, base64 blocks
//! (`{"type":"base64","media_type":…,"data":…}`, e.g. images) are parts of their own
//! (ADR 0009):
//!
//! - text-like ones (`text/*`, `application/json`, `application/xml`, `+json`, `+xml`)
//!   that decode to UTF-8 are stored decoded and redacted, `data` replaced by `text`
//!   (item 7); replay re-encodes them;
//! - others are unscannable (images and PDFs are never decoded to scan them, item 8):
//!   `data` is replaced by the hash and size of the decoded content (`withheld`, `bytes`),
//!   so the rest of the request is still stored and matched (item 6).
//!
//! `--allow-unscanned <media types>` stores matching content in a blob file instead
//! ([`crate::take::blobs`], item 3): the body or block refers to it by hash
//! (`blob`, `bytes`, `media_type`). Every such part is reported so the take can list it.

use super::{Placeholders, patterns::PatternSet};
use crate::exchange::{Headers, header};
use crate::take::blobs::{BlobRef, BlobSource};
use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64;
use bytes::Bytes;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

/// A media range from `--allow-unscanned`: `image/png`, `image/*` or `*/*`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MediaRange(String);

impl MediaRange {
    pub fn parse(s: &str) -> anyhow::Result<MediaRange> {
        let s = s.trim().to_ascii_lowercase();
        let valid = s
            .split_once('/')
            .is_some_and(|(t, sub)| !t.is_empty() && !sub.is_empty() && !sub.contains('/'))
            && s.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"/*.+-_".contains(&b));
        anyhow::ensure!(
            valid,
            "{s:?} is not a media type or range (e.g. `image/png`, `image/*`)"
        );
        Ok(MediaRange(s))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn contains(&self, media_type: &str) -> bool {
        let media_type = media_type.to_ascii_lowercase();
        match self.0.strip_suffix("/*") {
            Some("*") => true,
            Some(main) => media_type.split_once('/').is_some_and(|(t, _)| t == main),
            None => self.0 == media_type,
        }
    }
}

/// Whether any of `ranges` contains `media_type`.
pub fn allowed(ranges: &[MediaRange], media_type: &str) -> bool {
    ranges.iter().any(|r| r.contains(media_type))
}

/// A withheld body or part: `{"withheld":"sha256:…","bytes":N,"media_type":…}`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Withheld {
    /// `sha256:` and 64 hex digits.
    pub hash: String,
    pub bytes: usize,
    pub media_type: String,
}

impl Withheld {
    pub fn of(bytes: &[u8], media_type: &str) -> Withheld {
        Withheld {
            hash: sha256(bytes),
            bytes: bytes.len(),
            media_type: media_type.to_owned(),
        }
    }

    pub fn to_json(&self) -> Value {
        json!({"withheld": self.hash, "bytes": self.bytes, "media_type": self.media_type})
    }

    pub fn from_json(v: &Value) -> Option<Withheld> {
        let o = v.as_object()?;
        if o.len() != 3 {
            return None;
        }
        Some(Withheld {
            hash: o.get("withheld")?.as_str()?.to_owned(),
            bytes: usize::try_from(o.get("bytes")?.as_u64()?).ok()?,
            media_type: o.get("media_type")?.as_str()?.to_owned(),
        })
    }
}

pub fn sha256(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(71);
    out.push_str("sha256:");
    for b in digest {
        out.push_str(&format!("{b:02x}"));
    }
    out
}

/// A body in the form it is stored.
#[derive(Debug, Clone, PartialEq)]
pub enum BodyForm {
    Empty,
    /// Parsed JSON, redacted (base64 blocks decoded, withheld or referring to blobs).
    Json(Value),
    /// UTF-8 text that is not JSON, redacted.
    Text(String),
    /// Not scannable, not allowed: replaced by its hash.
    Withheld(Withheld),
    /// Not scannable, stored in a blob because `--allow-unscanned` covers its media type
    /// (ADR 0009 item 3).
    Blob(BlobRef),
    /// A `multipart/form-data` request, part by part ([`super::multipart`], ADR 0009
    /// item 11).
    Multipart(Vec<Value>),
}

/// A part stored without being scanned, for the take's list (ADR 0005 item 9), with the
/// content its blob file must hold (ADR 0009 item 3).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnscannedPart {
    /// `request` or `response`.
    pub record: &'static str,
    /// JSON Pointer into the body (`""` for the whole body).
    pub pointer: String,
    pub blob: BlobRef,
    pub data: Bytes,
}

impl UnscannedPart {
    pub fn media_type(&self) -> &str {
        &self.blob.media_type
    }

    pub fn bytes(&self) -> usize {
        self.blob.bytes
    }
}

/// Whether base64 content of `media_type` is text Retake decodes and scans (ADR 0009
/// item 7).
pub fn is_text_like(media_type: &str) -> bool {
    let m = media_type
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    let (main, sub) = m.split_once('/').unwrap_or((&m, ""));
    main == "text"
        || matches!(m.as_str(), "application/json" | "application/xml")
        || (!sub.is_empty() && (sub.ends_with("+json") || sub.ends_with("+xml")))
}

fn decode_base64(data: &str) -> Option<Vec<u8>> {
    BASE64.decode(data).ok().or_else(|| {
        let compact: String = data.chars().filter(|c| !c.is_ascii_whitespace()).collect();
        BASE64.decode(compact).ok()
    })
}

/// Which side a body is on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Side {
    Request,
    Response,
    /// The `data` of a streamed response's event (ADR 0009 item 9).
    Event,
}

impl Side {
    pub(crate) fn name(self) -> &'static str {
        match self {
            Side::Request => "request",
            Side::Response => "response",
            Side::Event => "event",
        }
    }
}

/// The media type in `headers`' `content-type`, lowercase and without parameters.
pub fn media_type(headers: &Headers) -> Option<String> {
    header(headers, "content-type").map(|ct| {
        ct.split(';')
            .next()
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase()
    })
}

fn compressed(headers: &Headers) -> bool {
    header(headers, "content-encoding")
        .is_some_and(|e| !e.trim().is_empty() && !e.trim().eq_ignore_ascii_case("identity"))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Unscannable {
    Compressed,
    Multipart,
    Binary,
    NotUtf8,
}

impl Unscannable {
    fn may_store_blob(self) -> bool {
        self != Unscannable::Compressed
    }
}

fn unscannable(body: &[u8], headers: &Headers, media: Option<&str>) -> Option<Unscannable> {
    if compressed(headers) {
        return Some(Unscannable::Compressed);
    }
    if let Some(m) = media {
        let (main, sub) = m.split_once('/').unwrap_or((m, ""));
        if main == "multipart" {
            return Some(Unscannable::Multipart);
        }
        let binary = matches!(main, "image" | "audio" | "video" | "font")
            || matches!(
                (main, sub),
                (
                    "application",
                    "octet-stream" | "pdf" | "zip" | "gzip" | "zstd"
                )
            );
        if binary {
            return Some(Unscannable::Binary);
        }
    }
    if std::str::from_utf8(body).is_err() {
        return Some(Unscannable::NotUtf8);
    }
    None
}

/// Decides how `body` is stored: redacted, withheld or (opted in) in a blob. Parts
/// stored unscanned are pushed to `unscanned`; the caller writes their blobs.
pub fn store(
    side: Side,
    body: &[u8],
    headers: &Headers,
    patterns: &PatternSet,
    allow: &[MediaRange],
    placeholders: &mut Placeholders,
    unscanned: &mut Vec<UnscannedPart>,
) -> BodyForm {
    if body.is_empty() {
        return BodyForm::Empty;
    }
    let media = media_type(headers);
    if side == Side::Request
        && let Some(parts) = header(headers, "content-type")
            .filter(|_| !compressed(headers))
            .and_then(super::multipart::boundary)
            .and_then(|b| super::multipart::parse(body, &b))
    {
        return super::multipart::store(&parts, patterns, allow, placeholders, unscanned);
    }
    if let Some(reason) = unscannable(body, headers, media.as_deref()) {
        let media = media.unwrap_or_else(|| "application/octet-stream".to_owned());
        if reason.may_store_blob() && allowed(allow, &media) {
            let blob = BlobRef::of(body, &media);
            unscanned.push(UnscannedPart {
                record: side.name(),
                pointer: String::new(),
                blob: blob.clone(),
                data: Bytes::copy_from_slice(body),
            });
            return BodyForm::Blob(blob);
        }
        return BodyForm::Withheld(Withheld::of(body, &media));
    }
    let text = std::str::from_utf8(body).expect("checked above");
    match serde_json::from_str::<Value>(text) {
        Ok(mut value) if !value.is_null() => {
            let mut parts = Vec::new();
            if let Err(WithholdWholeBody) = base64_blocks(&mut value, "", allow, side, &mut parts) {
                let media = media.unwrap_or_else(|| "application/json".to_owned());
                return BodyForm::Withheld(Withheld::of(body, &media));
            }
            unscanned.extend(parts);
            placeholders.redact_json(patterns, &mut value);
            BodyForm::Json(value)
        }
        _ => BodyForm::Text(
            placeholders
                .redact(patterns, text)
                .unwrap_or_else(|| text.to_owned()),
        ),
    }
}

struct WithholdWholeBody;

fn base64_blocks(
    value: &mut Value,
    pointer: &str,
    allow: &[MediaRange],
    side: Side,
    parts: &mut Vec<UnscannedPart>,
) -> Result<(), WithholdWholeBody> {
    match value {
        Value::Object(map) => {
            if let Some((media, data)) = base64_block(map) {
                let decoded = decode_base64(&data);
                if is_text_like(&media)
                    && let Some(text) = decoded.as_ref().and_then(|d| std::str::from_utf8(d).ok())
                {
                    map.remove("data");
                    map.insert("text".into(), Value::String(text.to_owned()));
                    return Ok(());
                }
                match decoded {
                    Some(decoded) if allowed(allow, &media) => {
                        let blob = BlobRef::of(&decoded, &media);
                        map.remove("data");
                        map.insert("blob".into(), Value::String(blob.hash.clone()));
                        map.insert("bytes".into(), Value::from(blob.bytes));
                        parts.push(UnscannedPart {
                            record: side.name(),
                            pointer: pointer.to_owned(),
                            blob,
                            data: Bytes::from(decoded),
                        });
                    }
                    _ if side == Side::Response => return Err(WithholdWholeBody),
                    decoded => {
                        let content = decoded.unwrap_or_else(|| data.clone().into_bytes());
                        map.remove("data");
                        map.insert("withheld".into(), Value::String(sha256(&content)));
                        map.insert("bytes".into(), Value::from(content.len()));
                    }
                }
                return Ok(());
            }
            for (key, v) in map.iter_mut() {
                let child = format!("{pointer}/{}", key.replace('~', "~0").replace('/', "~1"));
                base64_blocks(v, &child, allow, side, parts)?;
            }
        }
        Value::Array(items) => {
            for (i, v) in items.iter_mut().enumerate() {
                base64_blocks(v, &format!("{pointer}/{i}"), allow, side, parts)?;
            }
        }
        _ => {}
    }
    Ok(())
}

fn base64_block(map: &Map<String, Value>) -> Option<(String, String)> {
    if map.get("type")?.as_str()? != "base64" {
        return None;
    }
    let data = map.get("data")?.as_str()?.to_owned();
    let media = map
        .get("media_type")
        .and_then(Value::as_str)
        .unwrap_or("application/octet-stream")
        .to_ascii_lowercase();
    Some((media, data))
}

/// The `data` of a streamed event as stored (ADR 0009 item 9): base64 blocks are
/// decoded (text-like), moved to blobs (`allow`ed, pushed to `unscanned`) or withheld
/// (hash only, in place), as in requests. A stream with a withheld block cannot be
/// replayed (see [`withheld_block`]). Redact the rest after.
pub fn event_blocks(data: &mut Value, allow: &[MediaRange], unscanned: &mut Vec<UnscannedPart>) {
    let _ = base64_blocks(data, "", allow, Side::Event, unscanned);
}

/// The first base64 block in `value` withheld by [`event_blocks`], if any.
pub fn withheld_block(value: &Value) -> Option<Withheld> {
    match value {
        Value::Object(map) => {
            if map.get("type").and_then(Value::as_str) == Some("base64")
                && let (Some(hash), Some(bytes)) = (
                    map.get("withheld").and_then(Value::as_str),
                    map.get("bytes").and_then(Value::as_u64),
                )
            {
                return Some(Withheld {
                    hash: hash.to_owned(),
                    bytes: usize::try_from(bytes).unwrap_or(usize::MAX),
                    media_type: map
                        .get("media_type")
                        .and_then(Value::as_str)
                        .unwrap_or("application/octet-stream")
                        .to_owned(),
                });
            }
            map.values().find_map(withheld_block)
        }
        Value::Array(items) => items.iter().find_map(withheld_block),
        _ => None,
    }
}

/// A stored JSON response body back in wire form for replay: decoded text blocks are
/// re-encoded and blob references replaced by their content, as base64 `data` (ADR 0009
/// items 3 and 7). Fails when a blob is missing or changed.
pub fn to_wire(value: &mut Value, blobs: &impl BlobSource) -> anyhow::Result<()> {
    match value {
        Value::Object(map) => {
            if map.get("type").and_then(Value::as_str) == Some("base64")
                && !map.contains_key("data")
            {
                if let Some(Value::String(text)) = map.get("text") {
                    let data = BASE64.encode(text.as_bytes());
                    map.remove("text");
                    map.insert("data".into(), Value::String(data));
                    return Ok(());
                }
                if let Some(blob) = BlobRef::from_map(map) {
                    let data = BASE64.encode(blobs.content(&blob)?);
                    map.remove("blob");
                    map.remove("bytes");
                    map.insert("data".into(), Value::String(data));
                    return Ok(());
                }
            }
            map.values_mut().try_for_each(|v| to_wire(v, blobs))
        }
        Value::Array(items) => items.iter_mut().try_for_each(|v| to_wire(v, blobs)),
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::super::patterns::{BUILTINS, Pattern};
    use super::*;
    use crate::take::blobs::BlobDir;

    const GH: &str = "ghp_abcdefghijklmnopqrstuvwxyz0123456789";

    fn set() -> PatternSet {
        PatternSet::new(Vec::new(), BUILTINS.iter().map(Pattern::builtin).collect())
    }

    fn headers(ct: &str) -> Headers {
        vec![("content-type".into(), ct.into())]
    }

    fn run(side: Side, body: &[u8], h: &Headers, allow: &[&str]) -> (BodyForm, Vec<UnscannedPart>) {
        let allow: Vec<MediaRange> = allow
            .iter()
            .map(|a| MediaRange::parse(a).unwrap())
            .collect();
        let mut parts = Vec::new();
        let form = store(
            side,
            body,
            h,
            &set(),
            &allow,
            &mut Placeholders::default(),
            &mut parts,
        );
        (form, parts)
    }

    #[test]
    fn media_ranges() {
        let r = MediaRange::parse("Image/*").unwrap();
        assert!(r.contains("image/png") && !r.contains("audio/wav"));
        assert!(MediaRange::parse("*/*").unwrap().contains("x/y"));
        assert!(
            MediaRange::parse("application/pdf")
                .unwrap()
                .contains("application/pdf")
        );
        for bad in ["image", "", "a/b/c", "a b/c"] {
            assert!(MediaRange::parse(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn redacts_json_and_text() {
        let body = format!(r#"{{"k":"{GH}"}}"#);
        let (form, _) = run(
            Side::Request,
            body.as_bytes(),
            &headers("application/json"),
            &[],
        );
        assert_eq!(
            form,
            BodyForm::Json(json!({"k": "<redacted:github-token:1>"}))
        );
        let (form, _) = run(
            Side::Response,
            format!("x {GH}").as_bytes(),
            &Vec::new(),
            &[],
        );
        assert_eq!(form, BodyForm::Text("x <redacted:github-token:1>".into()));
    }

    #[test]
    fn redacts_keys_after_json_escapes_in_text_bodies() {
        let ndjson = format!("{{\"c\":\"x\\n{GH}\"}}\n{{\"d\":1}}\n");
        let (form, _) = run(Side::Response, ndjson.as_bytes(), &Vec::new(), &[]);
        assert_eq!(
            form,
            BodyForm::Text("{\"c\":\"x\\n<redacted:github-token:1>\"}\n{\"d\":1}\n".into())
        );
    }

    #[test]
    fn redacts_escaped_secrets_in_text_and_json_bodies() {
        let spelled = format!(r"\u0067\u0068p\u005F{}", &GH[4..]);
        let ndjson = format!("{{\"c\":\"{spelled}\"}}\n{{\"d\":\"{GH}\"}}\n");
        let (form, _) = run(Side::Response, ndjson.as_bytes(), &Vec::new(), &[]);
        let placeholder = "<redacted:github-token:1>";
        assert_eq!(
            form,
            BodyForm::Text(format!(
                "{{\"c\":\"{placeholder}\"}}\n{{\"d\":\"{placeholder}\"}}\n"
            ))
        );
        for (body, what) in [
            (format!(r#"{{"c":"{spelled}"}}"#), "JSON"),
            (
                json!({"c": format!(r#"{{"k":"{spelled}"}}"#)}).to_string(),
                "JSON text in a string",
            ),
            (
                format!(r#"{{"c":"{spelled}","bad":"\ud800"}}"#),
                "JSON with a lone surrogate",
            ),
        ] {
            let (form, _) = run(Side::Request, body.as_bytes(), &Vec::new(), &[]);
            let stored = match form {
                BodyForm::Json(v) => v.to_string(),
                BodyForm::Text(t) => t,
                other => panic!("{what}: {other:?}"),
            };
            assert!(
                stored.contains(placeholder) && !stored.contains(&GH[4..]),
                "{what}: {stored}"
            );
        }
    }

    #[test]
    fn redacts_json_numbers() {
        let set = PatternSet::new(
            vec![Pattern::user("acct", "[0-9]{12}", None).unwrap()],
            Vec::new(),
        );
        let mut parts = Vec::new();
        let form = store(
            Side::Request,
            br#"{"acct": 123456789012, "n": 7, "big": 91234567890123}"#,
            &headers("application/json"),
            &set,
            &[],
            &mut Placeholders::default(),
            &mut parts,
        );
        assert_eq!(
            form,
            BodyForm::Json(json!({"acct": "<redacted:acct:1>", "n": 7,
                                  "big": "<redacted:acct:2>23"}))
        );
    }

    #[test]
    fn withholds_unscannable_bodies() {
        let png = b"\x89PNG\r\n\x1a\n....";
        let (form, parts) = run(Side::Response, png, &headers("image/png"), &[]);
        assert_eq!(form, BodyForm::Withheld(Withheld::of(png, "image/png")));
        assert!(parts.is_empty());
        let (form, parts) = run(Side::Response, png, &headers("image/png"), &["image/*"]);
        assert_eq!(form, BodyForm::Blob(BlobRef::of(png, "image/png")));
        assert_eq!(parts[0].pointer, "");
        assert_eq!(&parts[0].data[..], png);
        let (form, _) = run(
            Side::Request,
            b"a=b",
            &headers("multipart/form-data; boundary=x"),
            &[],
        );
        assert!(matches!(form, BodyForm::Withheld(w) if w.media_type == "multipart/form-data"));
        let (form, _) = run(Side::Request, b"\xff\xfe", &Vec::new(), &[]);
        assert!(
            matches!(form, BodyForm::Withheld(w) if w.media_type == "application/octet-stream")
        );
        let mut gz = headers("application/json");
        gz.push(("content-encoding".into(), "gzip".into()));
        let (form, _) = run(Side::Response, b"{}", &gz, &["*/*"]);
        assert!(
            matches!(form, BodyForm::Withheld(_)),
            "compressed is always withheld"
        );
        let w = Withheld::of(b"abc", "image/png");
        assert_eq!(Withheld::from_json(&w.to_json()), Some(w));
    }

    #[test]
    fn base64_blocks_in_requests_are_hashed_or_listed() {
        let png = BASE64.decode("iVBORw0KGgo=").unwrap();
        let body = json!({"messages": [{"role": "user", "content": [
            {"type": "image", "source": {"type": "base64", "media_type": "image/png", "data": "iVBORw0KGgo="}},
            {"type": "text", "text": GH}
        ]}]})
        .to_string();
        let (form, parts) = run(
            Side::Request,
            body.as_bytes(),
            &headers("application/json"),
            &[],
        );
        let BodyForm::Json(v) = form else { panic!() };
        let source = &v["messages"][0]["content"][0]["source"];
        assert_eq!(
            source,
            &json!({"type": "base64", "media_type": "image/png", "bytes": 8,
                    "withheld": sha256(&png)})
        );
        assert_eq!(
            v["messages"][0]["content"][1]["text"],
            "<redacted:github-token:1>"
        );
        assert!(parts.is_empty());

        let (form, parts) = run(
            Side::Request,
            body.as_bytes(),
            &headers("application/json"),
            &["image/png"],
        );
        let BodyForm::Json(v) = form else { panic!() };
        assert_eq!(
            v["messages"][0]["content"][0]["source"],
            json!({"type": "base64", "media_type": "image/png", "bytes": 8,
                   "blob": sha256(&png)})
        );
        assert_eq!(parts[0].pointer, "/messages/0/content/0/source");
        assert_eq!(parts[0].data, png);

        let (form, _) = run(
            Side::Response,
            body.as_bytes(),
            &headers("application/json"),
            &[],
        );
        assert!(matches!(form, BodyForm::Withheld(_)));
    }

    #[test]
    fn text_like_base64_is_decoded_redacted_and_restored() {
        assert!(is_text_like("text/csv") && is_text_like("application/ld+json"));
        assert!(is_text_like("application/xml") && is_text_like("image/svg+xml"));
        assert!(!is_text_like("application/pdf") && !is_text_like("image/png"));
        let doc = format!("token: {GH}\n");
        let block = |media: &str, data: &str| {
            json!({"content": [{"type": "document",
                "source": {"type": "base64", "media_type": media, "data": data}}]})
        };
        let body = block("text/plain", &BASE64.encode(&doc)).to_string();
        for side in [Side::Request, Side::Response] {
            let (form, parts) = run(side, body.as_bytes(), &headers("application/json"), &[]);
            let BodyForm::Json(mut v) = form else {
                panic!()
            };
            assert!(parts.is_empty());
            assert_eq!(
                v["content"][0]["source"],
                json!({"type": "base64", "media_type": "text/plain",
                       "text": "token: <redacted:github-token:1>\n"})
            );
            let dir = tempfile::tempdir().unwrap();
            to_wire(&mut v, &BlobDir::of_takes_dir(dir.path())).unwrap();
            assert_eq!(
                v,
                block(
                    "text/plain",
                    &BASE64.encode("token: <redacted:github-token:1>\n")
                )
            );
        }
        for b in [
            block("text/plain", &BASE64.encode(b"\xff\xfe")),
            block("application/pdf", &BASE64.encode(GH)),
        ] {
            let (form, _) = run(
                Side::Request,
                b.to_string().as_bytes(),
                &headers("application/json"),
                &[],
            );
            let BodyForm::Json(v) = form else { panic!() };
            assert!(v["content"][0]["source"]["withheld"].is_string(), "{v}");
        }
    }

    #[test]
    fn event_blocks_are_decoded_withheld_or_blobs() {
        let event = |media: &str, data: &[u8]| {
            json!({"type": "content_block_start", "index": 0, "content_block": {"type": "image",
                "source": {"type": "base64", "media_type": media, "data": BASE64.encode(data)}}})
        };
        let png = b"\x89PNG\r\n\x1a\n".to_vec();
        let allow = [MediaRange::parse("image/*").unwrap()];

        let mut v = event("image/png", &png);
        let mut parts = Vec::new();
        event_blocks(&mut v, &[], &mut parts);
        let w = withheld_block(&v).unwrap();
        assert_eq!((w.hash, w.bytes), (sha256(&png), png.len()));
        assert!(parts.is_empty());

        let mut v = event("image/png", &png);
        event_blocks(&mut v, &allow, &mut parts);
        assert_eq!(parts[0].record, "event");
        assert_eq!(parts[0].pointer, "/content_block/source");
        assert_eq!(withheld_block(&v), None);

        let mut v = event("text/plain", b"hello");
        event_blocks(&mut v, &[], &mut Vec::new());
        assert_eq!(withheld_block(&v), None);
        assert_eq!(v["content_block"]["source"]["text"], "hello");
    }

    #[test]
    fn blob_blocks_are_restored_for_replay() {
        let png = b"\x89PNG\r\n\x1a\nimage".to_vec();
        let body = json!({"content": [{"type": "image",
            "source": {"type": "base64", "media_type": "image/png", "data": BASE64.encode(&png)}}]});
        let (form, parts) = run(
            Side::Response,
            body.to_string().as_bytes(),
            &headers("application/json"),
            &["image/*"],
        );
        let BodyForm::Json(mut v) = form else {
            panic!()
        };
        let dir = tempfile::tempdir().unwrap();
        let blobs = BlobDir::of_takes_dir(dir.path());
        assert!(to_wire(&mut v.clone(), &blobs).is_err(), "missing blob");
        blobs.write(&parts[0].blob, &parts[0].data).unwrap();
        to_wire(&mut v, &blobs).unwrap();
        assert_eq!(v, body);
    }
}
