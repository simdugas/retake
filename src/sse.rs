//! Server-sent events (SSE): parsing what the provider sends, encoding what replay serves
//! (ADR 0004).
//!
//! Parsing follows the WHATWG "event stream interpretation" rules, with one difference
//! noted on [`SseParser`]. Network chunk boundaries carry no meaning (ADR 0004 item 3):
//! the parser keeps partial lines between [`SseParser::feed`] calls, so an event, a line
//! or a CRLF pair may be split anywhere.

/// One dispatched event, as a client's SSE parser would see it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SseEvent {
    /// The `event:` field, if the event had one. `None` is not the same as `"message"`:
    /// replay leaves the field out, as the provider did.
    pub event: Option<String>,
    /// The `id:` field, if the event had one (ADR 0004 item 1). Only the event's own
    /// `id:` line counts: the last-event-ID a browser carries over to later events is not
    /// repeated on them.
    pub id: Option<String>,
    /// The `data:` lines joined with `\n`, if the event had any. `Some("")` is an event
    /// with an empty `data:` line.
    pub data: Option<String>,
}

const BOM: &[u8] = b"\xEF\xBB\xBF";

/// The most bytes an event may hold while it is being parsed: its unfinished line plus the
/// `data:` lines before it (ADR 0004 item 1).
pub const MAX_EVENT_BYTES: usize = 16 << 20;

/// An event grew past the parser's limit before it ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EventTooLong {
    pub limit: usize,
}

impl std::fmt::Display for EventTooLong {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "an event is longer than {} bytes", self.limit)
    }
}

/// An incremental SSE parser.
///
/// Differences from the WHATWG rules, chosen to keep what SDK parsers see:
/// - An event with an `event:` field but no `data:` line is dispatched (with `data`
///   `None`) instead of being dropped. The Anthropic SDKs dispatch such events too.
/// - An event with only an `id:` field is dispatched too.
/// - `retry:` fields are ignored (ADR 0004 item 1 does not store them).
///
/// Comment lines (starting with `:`) are ignored, as are unknown fields. An event that
/// is not terminated by a blank line when the stream ends is not dispatched, as in the
/// WHATWG rules; [`SseParser::has_partial_event`] tells whether that happened.
#[derive(Debug)]
pub struct SseParser {
    limit: usize,
    line: Vec<u8>,
    after_cr: bool,
    first_line_done: bool,
    event: Option<String>,
    id: Option<String>,
    data: Option<String>,
}

impl Default for SseParser {
    fn default() -> SseParser {
        SseParser::new()
    }
}

impl SseParser {
    /// A parser for events of at most [`MAX_EVENT_BYTES`].
    pub fn new() -> SseParser {
        SseParser::with_limit(MAX_EVENT_BYTES)
    }

    /// A parser that fails once an unfinished event holds more than `limit` bytes.
    pub fn with_limit(limit: usize) -> SseParser {
        SseParser {
            limit,
            line: Vec::new(),
            after_cr: false,
            first_line_done: false,
            event: None,
            id: None,
            data: None,
        }
    }

    /// Feeds the next chunk of the stream, appending each event it completes to `out`.
    /// Fails, keeping the events completed before, once an event grows past the limit;
    /// the parser is then unusable.
    pub fn feed(&mut self, chunk: &[u8], out: &mut Vec<SseEvent>) -> Result<(), EventTooLong> {
        for &byte in chunk {
            let after_cr = std::mem::replace(&mut self.after_cr, false);
            match byte {
                b'\n' if after_cr => {}
                b'\n' => self.end_line(out),
                b'\r' => {
                    self.end_line(out);
                    self.after_cr = true;
                }
                _ => {
                    let held = self.line.len() + self.data.as_ref().map_or(0, String::len);
                    if held >= self.limit {
                        return Err(EventTooLong { limit: self.limit });
                    }
                    self.line.push(byte);
                }
            }
        }
        Ok(())
    }

    /// Whether bytes of an unfinished event are pending (the stream stopped mid-event).
    pub fn has_partial_event(&self) -> bool {
        !self.line.is_empty() || self.event.is_some() || self.id.is_some() || self.data.is_some()
    }

    fn end_line(&mut self, out: &mut Vec<SseEvent>) {
        let mut line = std::mem::take(&mut self.line);
        if !std::mem::replace(&mut self.first_line_done, true) && line.starts_with(BOM) {
            line.drain(..BOM.len());
        }
        if line.is_empty() {
            if self.event.is_some() || self.id.is_some() || self.data.is_some() {
                out.push(SseEvent {
                    event: self.event.take(),
                    id: self.id.take(),
                    data: self.data.take(),
                });
            }
            return;
        }
        let line = String::from_utf8_lossy(&line);
        if line.starts_with(':') {
            return;
        }
        let (field, value) = match line.split_once(':') {
            Some((field, value)) => (field, value.strip_prefix(' ').unwrap_or(value)),
            None => (&*line, ""),
        };
        match field {
            "event" => self.event = Some(value.to_owned()),
            // As in the WHATWG rules, an id containing NUL is ignored.
            "id" if !value.contains('\0') => self.id = Some(value.to_owned()),
            "data" => match &mut self.data {
                Some(data) => {
                    data.push('\n');
                    data.push_str(value);
                }
                None => self.data = Some(value.to_owned()),
            },
            _ => {}
        }
    }
}

/// Encodes one event in the canonical form replay serves:
/// `event: <name>\n`, `id: <id>\n`, one `data: <line>\n` per line of data, then a
/// blank line.
///
/// Parsing the result with [`SseParser`] gives back `event` exactly.
pub fn encode(event: &SseEvent) -> String {
    let mut out = String::new();
    if let Some(name) = &event.event {
        out.push_str("event: ");
        out.push_str(name);
        out.push('\n');
    }
    if let Some(id) = &event.id {
        out.push_str("id: ");
        out.push_str(id);
        out.push('\n');
    }
    if let Some(data) = &event.data {
        for line in data.split('\n') {
            out.push_str("data: ");
            out.push_str(line);
            out.push('\n');
        }
    }
    out.push('\n');
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ev(event: Option<&str>, data: Option<&str>) -> SseEvent {
        SseEvent {
            event: event.map(str::to_owned),
            id: None,
            data: data.map(str::to_owned),
        }
    }

    fn with_id(mut event: SseEvent, id: &str) -> SseEvent {
        event.id = Some(id.to_owned());
        event
    }

    fn parse_chunks(chunks: &[&[u8]]) -> Vec<SseEvent> {
        let mut parser = SseParser::new();
        let mut out = Vec::new();
        for chunk in chunks {
            parser.feed(chunk, &mut out).unwrap();
        }
        out
    }

    const STREAM: &str = "\u{FEFF}event: message_start\r\n\
        data: {\"type\":\"message_start\",\"message\":{\"text\":\"h\u{e9}llo \u{1F600}\"}}\r\n\
        \r\n\
        : a comment\n\
        event: ping\n\
        data:{\"type\": \"ping\"}\n\
        id: 7\n\
        retry: 100\n\
        \n\
        data: first line\n\
        data:  second line\n\
        \n\
        event: content_block_stop\r\
        \r\
        data: [DONE]\n\
        data:\n\
        \n\
        event: half";

    fn expected() -> Vec<SseEvent> {
        vec![
            ev(
                Some("message_start"),
                Some(
                    "{\"type\":\"message_start\",\"message\":{\"text\":\"h\u{e9}llo \u{1F600}\"}}",
                ),
            ),
            with_id(ev(Some("ping"), Some("{\"type\": \"ping\"}")), "7"),
            ev(None, Some("first line\n second line")),
            ev(Some("content_block_stop"), None),
            ev(None, Some("[DONE]\n")),
        ]
    }

    #[test]
    fn parses_a_whole_stream() {
        let mut parser = SseParser::new();
        let mut out = Vec::new();
        parser.feed(STREAM.as_bytes(), &mut out).unwrap();
        assert_eq!(out, expected());
        assert!(
            parser.has_partial_event(),
            "trailing `event: half` is pending"
        );
    }

    #[test]
    fn chunk_boundaries_do_not_matter() {
        let bytes = STREAM.as_bytes();
        for split in 0..=bytes.len() {
            assert_eq!(
                parse_chunks(&[&bytes[..split], &bytes[split..]]),
                expected(),
                "split at {split}"
            );
        }
        let singles: Vec<&[u8]> = bytes.chunks(1).collect();
        assert_eq!(parse_chunks(&singles), expected());
    }

    #[test]
    fn id_belongs_to_its_own_event() {
        let out = parse_chunks(&[b"id: 1\ndata: a\n\ndata: b\n\nid: x\0y\ndata: c\n\n"]);
        assert_eq!(
            out,
            vec![
                with_id(ev(None, Some("a")), "1"),
                ev(None, Some("b")),
                ev(None, Some("c"))
            ]
        );
    }

    #[test]
    fn crlf_split_across_chunks_is_one_line_ending() {
        let out = parse_chunks(&[b"data: a\r", b"\n\r", b"\ndata: b\r\n\r\n"]);
        assert_eq!(out, vec![ev(None, Some("a")), ev(None, Some("b"))]);
    }

    #[test]
    fn events_past_the_limit_are_errors() {
        let mut out = Vec::new();
        let mut parser = SseParser::with_limit(10);
        parser.feed(b"data: abcd\n\ndata: 1234", &mut out).unwrap();
        assert_eq!(out, vec![ev(None, Some("abcd"))]);
        assert_eq!(parser.feed(b"5", &mut out), Err(EventTooLong { limit: 10 }));

        let mut parser = SseParser::with_limit(10);
        parser.feed(b"data: 1234\ndata: ", &mut out).unwrap();
        assert!(parser.feed(b"5", &mut out).is_err(), "data lines add up");
    }

    #[test]
    fn encode_round_trips() {
        for event in expected().into_iter().chain([
            ev(Some(" spaced"), Some(" leading space")),
            ev(None, Some("")),
            ev(Some("error"), Some("{\"type\":\"error\"}")),
            with_id(ev(None, None), "only-an-id"),
            with_id(ev(Some("a"), Some("b")), ""),
        ]) {
            let encoded = encode(&event);
            assert_eq!(parse_chunks(&[encoded.as_bytes()]), vec![event]);
        }
        assert_eq!(
            encode(&ev(Some("ping"), Some("{}"))),
            "event: ping\ndata: {}\n\n"
        );
    }
}
