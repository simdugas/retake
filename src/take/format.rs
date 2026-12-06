//! Take format versions (ADR 0011).
//!
//! The header's `format` is one integer, raised only for breaking changes (item 1).
//! Retake reads the current and the previous format (item 3), refuses newer ones with a
//! message naming both versions (item 4), and always writes the current one (item 5).
//! Format 1 is the only format so far, so there is no previous format to read yet: when
//! format 2 arrives, [`PREVIOUS`] becomes `Some(1)`, the format-1 reader is kept beside
//! the new one, and `retake upgrade` ([`crate::upgrade`]) gains the rewrite.

use serde_json::Value;

/// The format Retake writes.
pub const CURRENT: u32 = 1;

/// The previous format, read with a warning (ADR 0011 item 3). `None` while format 1 is
/// the only one.
pub const PREVIOUS: Option<u32> = None;

/// The Retake version doing the reading and writing.
pub const RETAKE_VERSION: &str = env!("CARGO_PKG_VERSION");

/// The record types of the current format (ADR 0001 item 4). Any other type refuses the
/// take (ADR 0011 item 2).
pub const RECORD_TYPES: &[&str] = &[
    "header",
    "request",
    "response",
    "event",
    "stream_end",
    "dropped",
    "resource",
    "footer",
];

/// How a take's format relates to this Retake.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Readable {
    /// The format Retake writes.
    Current,
    /// The previous format: readable, with a warning, and `retake upgrade` rewrites it.
    Previous(u32),
}

/// The formats this Retake reads, for messages: `format 1` or `formats 1–2`.
pub fn reads() -> String {
    match PREVIOUS {
        Some(p) => format!("formats {p}–{CURRENT}"),
        None => format!("format {CURRENT}"),
    }
}

/// Whether a take in `format`, recorded by `retake_version`, can be read; the error is
/// the refusal message of ADR 0011 items 3–4.
pub fn readable(format: u32, retake_version: Option<&str>) -> anyhow::Result<Readable> {
    if format == CURRENT {
        return Ok(Readable::Current);
    }
    if Some(format) == PREVIOUS {
        return Ok(Readable::Previous(format));
    }
    let by = match retake_version {
        Some(v) => format!("Retake {v}"),
        None => "an unknown Retake version".to_owned(),
    };
    if format > CURRENT {
        anyhow::bail!(
            "recorded with format {format} by {by}; this is Retake {RETAKE_VERSION}, which \
             reads {}; upgrade Retake",
            reads()
        );
    }
    anyhow::bail!(
        "recorded with format {format} by {by}; this is Retake {RETAKE_VERSION}, which \
         reads {}; upgrade the take with a Retake release that still reads format \
         {format} (`retake upgrade`), or re-record it",
        reads()
    )
}

/// The refusal for a record whose `type` this Retake does not know (ADR 0011 item 2), or
/// `None` when `line` is not a JSON object with a string `type` outside
/// [`RECORD_TYPES`].
pub fn unknown_record_type(line: &[u8]) -> Option<String> {
    let value: Value = serde_json::from_slice(line).ok()?;
    let kind = value.get("type")?.as_str()?;
    (!RECORD_TYPES.contains(&kind)).then(|| {
        format!(
            "unknown record type {kind:?}; this take needs a newer Retake (this is Retake \
             {RETAKE_VERSION}); upgrade Retake"
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn current_format_is_readable_and_others_are_refused() {
        assert_eq!(readable(CURRENT, None).unwrap(), Readable::Current);
        let newer = readable(3, Some("0.6.0")).unwrap_err().to_string();
        assert_eq!(
            newer,
            format!(
                "recorded with format 3 by Retake 0.6.0; this is Retake {RETAKE_VERSION}, \
                 which reads format 1; upgrade Retake"
            )
        );
        let unknown = readable(2, None).unwrap_err().to_string();
        assert!(
            unknown.contains("by an unknown Retake version"),
            "{unknown}"
        );
        let older = readable(0, None).unwrap_err().to_string();
        assert!(older.contains("re-record it"), "{older}");
    }

    #[test]
    fn names_unknown_record_types_only() {
        let msg = unknown_record_type(br#"{"type":"lease","id":"x"}"#).unwrap();
        assert!(msg.starts_with("unknown record type \"lease\""), "{msg}");
        assert!(msg.contains("upgrade Retake"), "{msg}");
        assert_eq!(unknown_record_type(br#"{"type":"footer"}"#), None);
        assert_eq!(unknown_record_type(br#"{"type":"resource"}"#), None);
        assert_eq!(unknown_record_type(br#"{"type":3}"#), None);
        assert_eq!(unknown_record_type(b"not json"), None);
    }
}
