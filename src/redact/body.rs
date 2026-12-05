//! What becomes of a body before it is stored (ADR 0005 items 3 and 9).
//!
//! A body Retake can scan (UTF-8 JSON or text) is redacted. One it cannot scan
//! (compressed, multipart, binary media types, invalid UTF-8) is withheld: replaced by
//! its SHA-256 and size. Inside a JSON request, base64 media blocks
//! (`{"type":"base64","media_type":…,"data":…}`, e.g. images) are unscannable parts:
//! their `data` is replaced by its hash, so the rest of the request is still stored and
//! matched. Decoding base64 to scan it is left to the binary-content ADR.
//!
//! `--allow-unscanned <media types>` keeps matching content as it is; every such part is
//! reported so the take can list it.

use super::{Placeholders, patterns::PatternSet};
use crate::exchange::{Headers, header};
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
    /// Parsed JSON, redacted (and, in requests, base64 blocks withheld or kept).
    Json(Value),
    /// UTF-8 text that is not JSON, redacted.
    Text(String),
    /// Not scannable, not allowed: replaced by its hash.
    Withheld(Withheld),
    /// Not scannable, stored as-is because `--allow-unscanned` covers its media type.
    Unscanned(bytes::Bytes),
}

/// A part stored without being scanned, for the take's list (ADR 0005 item 9).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnscannedPart {
    /// `request` or `response`.
    pub record: &'static str,
    /// JSON Pointer into the body (`""` for the whole body).
    pub pointer: String,
    pub media_type: String,
    pub bytes: usize,
}

/// Which side a body is on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Side {
    Request,
    Response,
}

impl Side {
    fn name(self) -> &'static str {
        match self {
            Side::Request => "request",
            Side::Response => "response",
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

/// Why a body cannot be scanned as a whole, if it cannot.
fn unscannable(body: &[u8], headers: &Headers, media: Option<&str>) -> Option<&'static str> {
    if header(headers, "content-encoding")
        .is_some_and(|e| !e.trim().is_empty() && !e.trim().eq_ignore_ascii_case("identity"))
    {
        return Some("compressed");
    }
    if let Some(m) = media {
        let (main, sub) = m.split_once('/').unwrap_or((m, ""));
        if main == "multipart" {
            return Some("multipart");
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
            return Some("binary");
        }
    }
    if std::str::from_utf8(body).is_err() {
        return Some("not UTF-8");
    }
    None
}

/// Decides how `body` is stored: redacted, withheld or (opted in) unscanned. Parts stored
/// unscanned are pushed to `unscanned`.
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
    if let Some(reason) = unscannable(body, headers, media.as_deref()) {
        let media = media.unwrap_or_else(|| "application/octet-stream".to_owned());
        // Compressed content could not be replayed faithfully (its encoding header is not
        // served), so it is always withheld.
        if reason != "compressed" && allowed(allow, &media) {
            unscanned.push(UnscannedPart {
                record: side.name(),
                pointer: String::new(),
                media_type: media,
                bytes: body.len(),
            });
            return BodyForm::Unscanned(bytes::Bytes::copy_from_slice(body));
        }
        return BodyForm::Withheld(Withheld::of(body, &media));
    }
    let text = std::str::from_utf8(body).expect("checked above");
    match serde_json::from_str::<Value>(text) {
        Ok(mut value) if !value.is_null() => {
            let mut parts = Vec::new();
            let mut blocks = 0;
            base64_blocks(&mut value, "", allow, side, &mut parts, &mut blocks);
            if side == Side::Response && blocks > parts.len() {
                // A response cannot be served with a part missing: withhold all of it.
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

/// Finds base64 media blocks. In requests, blocks whose media type is not allowed have
/// their `data` replaced by `withheld` and `bytes`; allowed ones are kept and listed.
/// `blocks` counts every block found.
fn base64_blocks(
    value: &mut Value,
    pointer: &str,
    allow: &[MediaRange],
    side: Side,
    parts: &mut Vec<UnscannedPart>,
    blocks: &mut usize,
) {
    match value {
        Value::Object(map) => {
            if let Some((media, data)) = base64_block(map) {
                *blocks += 1;
                if allowed(allow, &media) {
                    parts.push(UnscannedPart {
                        record: side.name(),
                        pointer: pointer.to_owned(),
                        media_type: media,
                        bytes: data.len(),
                    });
                } else if side == Side::Request {
                    map.remove("data");
                    map.insert("withheld".into(), Value::String(sha256(data.as_bytes())));
                    map.insert("bytes".into(), Value::from(data.len()));
                }
                return;
            }
            for (key, v) in map.iter_mut() {
                let child = format!("{pointer}/{}", key.replace('~', "~0").replace('/', "~1"));
                base64_blocks(v, &child, allow, side, parts, blocks);
            }
        }
        Value::Array(items) => {
            for (i, v) in items.iter_mut().enumerate() {
                base64_blocks(v, &format!("{pointer}/{i}"), allow, side, parts, blocks);
            }
        }
        _ => {}
    }
}

/// `(media_type, data)` if `map` is a base64 source block.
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

#[cfg(test)]
mod tests {
    use super::super::patterns::{BUILTINS, Pattern};
    use super::*;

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
    fn withholds_unscannable_bodies() {
        let png = b"\x89PNG\r\n\x1a\n....";
        let (form, parts) = run(Side::Response, png, &headers("image/png"), &[]);
        assert_eq!(form, BodyForm::Withheld(Withheld::of(png, "image/png")));
        assert!(parts.is_empty());
        let (form, parts) = run(Side::Response, png, &headers("image/png"), &["image/*"]);
        assert!(matches!(form, BodyForm::Unscanned(_)));
        assert_eq!(parts[0].pointer, "");
        // Text in a binary media type, multipart, bad UTF-8, compression.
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
            &json!({"type": "base64", "media_type": "image/png", "bytes": 12,
                    "withheld": sha256(b"iVBORw0KGgo=")})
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
            v["messages"][0]["content"][0]["source"]["data"],
            "iVBORw0KGgo="
        );
        assert_eq!(parts[0].pointer, "/messages/0/content/0/source");

        // In a response, an unscannable part withholds the whole body.
        let (form, _) = run(
            Side::Response,
            body.as_bytes(),
            &headers("application/json"),
            &[],
        );
        assert!(matches!(form, BodyForm::Withheld(_)));
    }
}
