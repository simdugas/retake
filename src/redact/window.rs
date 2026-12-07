//! The stream window (ADR 0005 items 4–6): redacting secrets split across events.
//!
//! A content block's text arrives in deltas (`text_delta.text`, `input_json_delta.
//! partial_json`, `thinking_delta.thinking`, `signature_delta.signature`). A secret can
//! start in one delta and end in a later one. The stage holds deltas back until the text
//! after the oldest one is at least the window (the longest possible match, item 6), or
//! its block has ended, so every match starting in that delta is visible when it is
//! released. Each such match is replaced by its placeholder *whole* in the delta where it
//! starts; the rest of the secret is trimmed from the deltas that follow (item 4, ADR
//! 0004 item 2). A delta can be left with empty text; clients reassemble the block as
//! before, with the placeholder in place of the secret.
//!
//! Overlapping matches are one span ([`PatternSet::find_in`]). A chain of them can run
//! past the visible text; the original text before the cut is then kept as the next
//! delta's context, so the rest of the chain is redacted there.
//!
//! `text` and `thinking` are scanned as decoded text. `partial_json` is a raw JSON
//! fragment and is scanned as such (item 5); a match is widened so it never ends inside
//! an escape sequence, and placeholders contain no quotes or backslashes, so the
//! reassembled JSON stays valid.
//!
//! Events are released in the order they arrived: an event behind a held delta waits for
//! it. The client is never delayed: it gets the provider's bytes as they come
//! ([`crate::stream`]); only writing to the take waits. Everything else in an event is
//! redacted by the take writer, one event at a time.

use super::patterns::PatternSet;
use super::{Placeholders, Token, tokens_in};
use crate::exchange::StreamEvent;
use crate::stream::EventStage;
use serde_json::Value;
use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};

/// Bytes of released text kept before a delta, so `\b` and similar see what precedes it.
const CONTEXT: usize = 16;
/// Extra bytes beyond the window, for `\b` after a match and escape widening.
const MARGIN: usize = 8;

/// The streamed string of a delta.
#[derive(Debug)]
struct Slot {
    index: u64,
    field: &'static str,
    /// JSON fragment rather than decoded text.
    raw_json: bool,
    data: Value,
    text: String,
}

#[derive(Debug)]
struct Held {
    event: StreamEvent,
    slot: Option<Slot>,
    /// `content_block_stop` of this block index.
    stops: Option<u64>,
}

/// The redacting [`EventStage`] of one stream.
pub struct RedactingStage {
    patterns: Arc<PatternSet>,
    placeholders: Arc<Mutex<Placeholders>>,
    window: usize,
    queue: VecDeque<Held>,
    /// Per block: bytes of delta text in the queue.
    pending: HashMap<u64, usize>,
    /// Per block: how many of its stop events are in the queue.
    stopping: HashMap<u64, usize>,
    /// Per block: the text already released, as context for the next delta.
    context: HashMap<u64, Context>,
}

/// What precedes a block's next delta.
#[derive(Debug, Default)]
struct Context {
    text: String,
    /// `text` is the original text up to the end of a redacted span that was cut where
    /// the visible text ended, not the released (redacted) tail. A match in it that runs
    /// into the next delta continues that span, and its rest is redacted there too.
    carried: bool,
}

impl RedactingStage {
    pub fn new(patterns: Arc<PatternSet>, placeholders: Arc<Mutex<Placeholders>>) -> Self {
        let window = patterns.window() + MARGIN;
        RedactingStage {
            patterns,
            placeholders,
            window,
            queue: VecDeque::new(),
            pending: HashMap::new(),
            stopping: HashMap::new(),
            context: HashMap::new(),
        }
    }

    fn ready(&self, held: &Held) -> bool {
        let Some(slot) = &held.slot else {
            return true;
        };
        let after = self.pending.get(&slot.index).copied().unwrap_or(0) - slot.text.len();
        after >= self.window || self.stopping.get(&slot.index).copied().unwrap_or(0) > 0
    }

    fn release(&mut self, mut held: Held, out: &mut Vec<StreamEvent>) {
        if let Some(stop) = held.stops {
            if let Some(n) = self.stopping.get_mut(&stop) {
                *n -= 1;
            }
            self.context.remove(&stop);
        }
        if let Some(slot) = held.slot.take() {
            let slot = self.redact_head(slot);
            held.event.data = Some(slot_data(slot));
        }
        out.push(held.event);
    }

    /// Redacts every match that starts in `head` (popped from the queue's front),
    /// trimming the rest of a secret from the deltas of its block still queued.
    fn redact_head(&mut self, mut head: Slot) -> Slot {
        let index = head.index;
        *self.pending.entry(index).or_default() -= head.text.len();
        let Context {
            text: context,
            carried,
        } = self.context.remove(&index).unwrap_or_default();
        let start = context.len();
        let end = start + head.text.len();
        let mut hay = context.clone();
        hay.push_str(&head.text);
        for held in &self.queue {
            if hay.len() >= end + self.window {
                break;
            }
            if let Some(s) = held.slot.as_ref().filter(|s| s.index == index) {
                hay.push_str(&s.text);
            }
        }

        let mut matches: Vec<(usize, usize, String)> = Vec::new();
        {
            let mut ph = self.placeholders.lock().unwrap_or_else(|e| e.into_inner());
            let from = if carried { 0 } else { start };
            for (range, token) in tokens_in(&self.patterns, &hay, from..end) {
                let Token::Secret { name, value } = token else {
                    continue;
                };
                if range.end <= start {
                    // Redacted with the delta before.
                    continue;
                }
                // A span carried over from the delta before is redacted from here on.
                let s = range.start.max(start);
                let (s, e) = if head.raw_json {
                    widen_escapes(&hay, s, range.end, start)
                } else {
                    (s, range.end)
                };
                matches.push((s, e, ph.get(name, value)));
            }
        }
        if matches.is_empty() {
            self.context.insert(index, released(&head.text, &context));
            return head;
        }

        let mut text = String::with_capacity(head.text.len());
        let mut copied = start;
        let mut overflow = 0;
        for (s, e, placeholder) in matches {
            text.push_str(&hay[copied..s]);
            text.push_str(&placeholder);
            copied = e.min(end);
            overflow = e.saturating_sub(end);
        }
        text.push_str(&hay[copied..end]);
        if overflow > 0 {
            // The span may go on past what is visible here, through a chain of
            // overlapping matches. Keep the original text before the cut, a window's
            // worth, so the next delta's scan sees any match running on from it.
            let cut = end + overflow;
            let from = ceil_char(&hay, cut.saturating_sub(self.window));
            let carry = Context {
                text: hay[from..cut].to_owned(),
                carried: true,
            };
            self.trim(index, overflow);
            self.context.insert(index, carry);
        } else {
            self.context.insert(index, released(&text, &context));
        }
        head.text = text;
        head
    }

    /// Removes the first `bytes` of block `index`'s queued delta text.
    fn trim(&mut self, index: u64, mut bytes: usize) {
        for held in &mut self.queue {
            if bytes == 0 {
                break;
            }
            let Some(slot) = held.slot.as_mut().filter(|s| s.index == index) else {
                continue;
            };
            let cut = floor_char(&slot.text, bytes.min(slot.text.len()));
            slot.text.drain(..cut);
            *self.pending.entry(index).or_default() -= cut;
            bytes -= cut;
        }
    }
}

impl EventStage for RedactingStage {
    fn push(&mut self, event: StreamEvent, out: &mut Vec<StreamEvent>) {
        let (slot, stops) = classify(&event);
        if let Some(s) = &slot {
            *self.pending.entry(s.index).or_default() += s.text.len();
        }
        if let Some(i) = stops {
            *self.stopping.entry(i).or_default() += 1;
        }
        self.queue.push_back(Held { event, slot, stops });
        while self.queue.front().is_some_and(|h| self.ready(h)) {
            let held = self.queue.pop_front().expect("front exists");
            self.release(held, out);
        }
    }

    fn finish(&mut self, out: &mut Vec<StreamEvent>) {
        while let Some(held) = self.queue.pop_front() {
            self.release(held, out);
        }
    }
}

/// The streamed string of a content-block delta, and the block a stop event ends.
fn classify(event: &StreamEvent) -> (Option<Slot>, Option<u64>) {
    let Some(data) = event.data.as_deref() else {
        return (None, None);
    };
    let Ok(value) = serde_json::from_str::<Value>(data) else {
        return (None, None);
    };
    let index = value.get("index").and_then(Value::as_u64);
    match (value.get("type").and_then(Value::as_str), index) {
        (Some("content_block_stop"), Some(i)) => (None, Some(i)),
        (Some("content_block_delta"), Some(index)) => {
            let kind = value.pointer("/delta/type").and_then(Value::as_str);
            let (field, raw_json) = match kind {
                Some("text_delta") => ("text", false),
                Some("input_json_delta") => ("partial_json", true),
                Some("thinking_delta") => ("thinking", false),
                Some("signature_delta") => ("signature", false),
                _ => return (None, None),
            };
            let Some(text) = value
                .get("delta")
                .and_then(|d| d.get(field))
                .and_then(Value::as_str)
            else {
                return (None, None);
            };
            let text = text.to_owned();
            let slot = Slot {
                index,
                field,
                raw_json,
                data: value,
                text,
            };
            (Some(slot), None)
        }
        _ => (None, None),
    }
}

fn slot_data(mut slot: Slot) -> String {
    if let Some(delta) = slot.data.get_mut("delta").and_then(Value::as_object_mut) {
        delta.insert(slot.field.to_owned(), Value::String(slot.text));
    }
    serde_json::to_string(&slot.data).unwrap_or_default()
}

/// The last [`CONTEXT`] bytes of `before` followed by the released `text`.
fn released(text: &str, before: &str) -> Context {
    let mut all = String::with_capacity(before.len() + text.len());
    all.push_str(before);
    all.push_str(text);
    let from = ceil_char(&all, all.len().saturating_sub(CONTEXT));
    Context {
        text: all[from..].to_owned(),
        carried: false,
    }
}

fn floor_char(s: &str, mut i: usize) -> usize {
    while !s.is_char_boundary(i) {
        i -= 1;
    }
    i
}

fn ceil_char(s: &str, mut i: usize) -> usize {
    while !s.is_char_boundary(i) {
        i += 1;
    }
    i
}

/// In a raw JSON fragment, widens `start..end` so it neither starts nor ends inside an
/// escape sequence (`\n`, `\"`, `\uXXXX`). `start` never moves before `floor`.
fn widen_escapes(hay: &str, mut start: usize, mut end: usize, floor: usize) -> (usize, usize) {
    let bytes = hay.as_bytes();
    let backslashes_before =
        |i: usize| bytes[..i].iter().rev().take_while(|b| **b == b'\\').count();
    if start > floor && backslashes_before(start) % 2 == 1 {
        start -= 1;
    }
    // Ends right after an escaping backslash: take the escaped character too.
    if backslashes_before(end) % 2 == 1 && end < bytes.len() {
        end += if bytes[end] == b'u' { 5 } else { 1 };
    } else {
        // Ends inside `\uXXXX`.
        for back in 1..=4 {
            if end > back
                && bytes[end - back] == b'u'
                && bytes[end - back - 1] == b'\\'
                && backslashes_before(end - back - 1) % 2 == 0
            {
                end += 5 - back;
                break;
            }
        }
    }
    (start, end.min(bytes.len()))
}

#[cfg(test)]
mod tests;
