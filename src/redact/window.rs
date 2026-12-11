//! The stream window (ADR 0005 items 4–6): redacting secrets split across events.
//!
//! A content block's text arrives in deltas (`text_delta.text`, `input_json_delta.
//! partial_json`, `thinking_delta.thinking`, `signature_delta.signature`). A secret can
//! start in one delta and end in a later one. The stage holds deltas back until the text
//! after the oldest one is at least the window (the longest possible match, item 6,
//! counted with JSON escapes decoded, since a match's characters may be escaped), or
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
//! Every field is scanned through JSON escapes (item 5, [`super::escapes`]), since text
//! can quote JSON. `partial_json` is a raw JSON fragment: a match in it is widened so it
//! never starts or ends inside an escape sequence, an escape sequence cut off at the end
//! of a delta is moved whole into the next one, and placeholders contain no quotes or
//! backslashes, so the reassembled JSON stays valid.
//! Context kept between deltas starts between escape sequences at every depth, so
//! backslashes are read with the right parity.
//!
//! Events are released in the order they arrived: an event behind a held delta waits for
//! it. The client is never delayed: it gets the provider's bytes as they come
//! ([`crate::stream`]); only writing to the take waits. Everything else in an event is
//! redacted by the take writer, one event at a time.

use super::patterns::PatternSet;
use super::{Placeholders, Token, escapes, tokens_in};
use crate::exchange::StreamEvent;
use crate::stream::EventStage;
use serde_json::Value;
use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};

const RELEASED_CONTEXT_BYTES: usize = 16;

#[derive(Debug)]
struct Slot {
    index: u64,
    field: &'static str,
    raw_json: bool,
    data: Value,
    text: String,
    /// The bytes `text` adds to its block ([`escapes::Meter`]).
    bytes: usize,
}

#[derive(Debug)]
struct Held {
    event: StreamEvent,
    slot: Option<Slot>,
    stops_block: Option<u64>,
}

/// The redacting [`EventStage`] of one stream.
pub struct RedactingStage {
    patterns: Arc<PatternSet>,
    placeholders: Arc<Mutex<Placeholders>>,
    window: usize,
    queue: VecDeque<Held>,
    meters: HashMap<u64, escapes::Meter>,
    queued_bytes: HashMap<u64, usize>,
    queued_stops: HashMap<u64, usize>,
    context: HashMap<u64, Context>,
}

#[derive(Debug)]
enum Context {
    Released(String),
    Carried(String),
}

impl Default for Context {
    fn default() -> Context {
        Context::Released(String::new())
    }
}

impl Context {
    fn text(&self) -> &str {
        match self {
            Context::Released(t) | Context::Carried(t) => t,
        }
    }
}

impl RedactingStage {
    pub fn new(patterns: Arc<PatternSet>, placeholders: Arc<Mutex<Placeholders>>) -> Self {
        let window = patterns.window() + escapes::MARGIN;
        RedactingStage {
            patterns,
            placeholders,
            window,
            queue: VecDeque::new(),
            meters: HashMap::new(),
            queued_bytes: HashMap::new(),
            queued_stops: HashMap::new(),
            context: HashMap::new(),
        }
    }

    fn ready(&self, held: &Held) -> bool {
        let Some(slot) = &held.slot else {
            return true;
        };
        let after = self.queued_bytes.get(&slot.index).copied().unwrap_or(0) - slot.bytes;
        after >= self.window || self.queued_stops.get(&slot.index).copied().unwrap_or(0) > 0
    }

    fn release(&mut self, mut held: Held, out: &mut Vec<StreamEvent>) {
        if let Some(stop) = held.stops_block {
            if let Some(n) = self.queued_stops.get_mut(&stop) {
                *n -= 1;
            }
            self.context.remove(&stop);
            self.meters.remove(&stop);
        }
        if let Some(slot) = held.slot.take() {
            let slot = self.redact_head(slot);
            held.event.data = Some(slot_data(slot));
        }
        out.push(held.event);
    }

    fn redact_head(&mut self, mut head: Slot) -> Slot {
        let index = head.index;
        *self.queued_bytes.entry(index).or_default() -= head.bytes;
        let previous = self.context.remove(&index).unwrap_or_default();
        let context = previous.text();
        let start = context.len();
        let end = start + head.text.len();
        let mut hay = context.to_owned();
        hay.push_str(&head.text);
        let mut after = 0;
        for held in &self.queue {
            if after >= self.window {
                break;
            }
            if let Some(s) = held.slot.as_ref().filter(|s| s.index == index) {
                hay.push_str(&s.text);
                after += s.bytes;
            }
        }

        let mut matches: Vec<(usize, usize, String)> = Vec::new();
        {
            let mut ph = self.placeholders.lock().unwrap_or_else(|e| e.into_inner());
            let from = match previous {
                Context::Carried(_) => 0,
                Context::Released(_) => start,
            };
            for (range, token) in tokens_in(&self.patterns, &hay, from..end) {
                let Token::Secret { name, value } = token else {
                    continue;
                };
                if range.end <= start {
                    continue;
                }
                let mut span = range.start.max(start)..range.end;
                if head.raw_json {
                    span = escapes::widen(&hay, span);
                    span.start = span.start.max(start);
                }
                matches.push((span.start, span.end, ph.get(name, &value)));
            }
        }
        if matches.is_empty() {
            if head.raw_json {
                self.move_cut_off_escape(&mut head, context);
            }
            self.context.insert(index, released(&head.text, context));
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
        head.text = text;
        let next = if overflow > 0 {
            self.carry_overflow(index, &hay, end, overflow)
        } else {
            if head.raw_json {
                self.move_cut_off_escape(&mut head, context);
            }
            released(&head.text, context)
        };
        self.context.insert(index, next);
        head
    }

    /// Moves an escape sequence cut off at the end of `head` to the front of the block's
    /// next held delta, so no escape is split between two released deltas.
    fn move_cut_off_escape(&mut self, head: &mut Slot, context: &str) {
        let mut all = String::with_capacity(context.len() + head.text.len());
        all.push_str(context);
        all.push_str(&head.text);
        let len = escapes::cut_off_tail(&all).min(head.text.len());
        if len == 0 {
            return;
        }
        let index = head.index;
        let Some(next) = self
            .queue
            .iter_mut()
            .find_map(|h| h.slot.as_mut().filter(|s| s.index == index))
        else {
            return;
        };
        let tail = head.text.split_off(head.text.len() - len);
        next.text.insert_str(0, &tail);
    }

    fn carry_overflow(&mut self, index: u64, hay: &str, end: usize, overflow: usize) -> Context {
        let cut = end + overflow;
        let from = escapes::tail_start(&hay[..cut], self.window);
        self.trim(index, overflow);
        let context = &hay[from..cut];
        self.measure(index, context);
        Context::Carried(context.to_owned())
    }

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
            bytes -= cut;
        }
    }

    /// Counts the bytes of a block's held deltas again, after `before`.
    fn measure(&mut self, index: u64, before: &str) {
        let mut meter = escapes::Meter::default();
        meter.add(before);
        let mut total = 0;
        for held in &mut self.queue {
            if let Some(slot) = held.slot.as_mut().filter(|s| s.index == index) {
                slot.bytes = meter.add(&slot.text);
                total += slot.bytes;
            }
        }
        self.queued_bytes.insert(index, total);
        self.meters.insert(index, meter);
    }
}

impl EventStage for RedactingStage {
    fn push(&mut self, event: StreamEvent, out: &mut Vec<StreamEvent>) {
        let (mut slot, stops_block) = classify(&event);
        if let Some(s) = &mut slot {
            s.bytes = self.meters.entry(s.index).or_default().add(&s.text);
            *self.queued_bytes.entry(s.index).or_default() += s.bytes;
        }
        if let Some(i) = stops_block {
            *self.queued_stops.entry(i).or_default() += 1;
        }
        self.queue.push_back(Held {
            event,
            slot,
            stops_block,
        });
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
                bytes: 0,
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

fn released(text: &str, before: &str) -> Context {
    let mut all = String::with_capacity(before.len() + text.len());
    all.push_str(before);
    all.push_str(text);
    let from = escapes::tail_start(&all, RELEASED_CONTEXT_BYTES);
    Context::Released(all[from..].to_owned())
}

fn floor_char(s: &str, mut i: usize) -> usize {
    while !s.is_char_boundary(i) {
        i -= 1;
    }
    i
}

#[cfg(test)]
mod tests;
