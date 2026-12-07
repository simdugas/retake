//! The terminal renderer of `retake show`: a [`TakeView`] as indented text, optionally
//! coloured with ANSI escapes.
//!
//! Unless `full`, long parts are elided, always saying so: the system prompt after its
//! first line, messages before the new turn, thinking, text past [`TEXT_LINES`] lines
//! (tool results past [`RESULT_LINES`]) and JSON past [`JSON_CHARS`] characters.
//!
//! Every string from the take is shown with its control characters escaped
//! ([`escape`]), so a take (model output, or a take edited by hand) cannot send the
//! terminal a control sequence. The only escapes written are the renderer's own colours.

use super::model::{
    ApiError, Block, ExchangeView, Fate, Message, MessagesRequest, Part, Payload, ResponseView,
    Session, Source, Stored, StreamEnd, StreamView, TakeView, Usage,
};
use crate::ls::Entry;
use crate::resource::ResourceRecord;
use serde_json::Value;
use std::fmt::Write;

/// Lines of a text block shown unless `full`.
pub const TEXT_LINES: usize = 20;
/// Lines of a tool result's text shown unless `full`.
pub const RESULT_LINES: usize = 6;
/// Characters of compact JSON (tool inputs, other bodies) shown unless `full`.
pub const JSON_CHARS: usize = 200;
/// Characters of the system prompt's first line shown unless `full`.
pub const SYSTEM_CHARS: usize = 100;

#[derive(Debug, Clone, Copy, Default)]
pub struct Options {
    /// Elide nothing.
    pub full: bool,
    /// Only the exchange with this number.
    pub exchange: Option<usize>,
    /// ANSI colours.
    pub color: bool,
}

/// `view` as text, ending with a newline.
pub fn render(view: &TakeView, options: &Options) -> String {
    let view = &escaped(view);
    let mut out = Out {
        text: String::new(),
        options: *options,
    };
    header(&mut out, view);
    for exchange in &view.exchanges {
        if options.exchange.is_none_or(|n| n == exchange.index) {
            out.blank();
            render_exchange(&mut out, exchange);
        }
    }
    out.text
}

struct Out {
    text: String,
    options: Options,
}

#[derive(Clone, Copy)]
enum Style {
    Bold,
    Dim,
    Red,
    Green,
    Yellow,
    Cyan,
    Magenta,
}

impl Out {
    fn paint(&self, style: Style, text: &str) -> String {
        if !self.options.color || text.is_empty() {
            return text.to_owned();
        }
        let code = match style {
            Style::Bold => "1",
            Style::Dim => "2",
            Style::Red => "31",
            Style::Green => "32",
            Style::Yellow => "33",
            Style::Cyan => "36",
            Style::Magenta => "35",
        };
        format!("\x1b[{code}m{text}\x1b[0m")
    }

    fn line(&mut self, indent: usize, text: &str) {
        let text = text.trim_end();
        if !text.is_empty() {
            self.text.push_str(&" ".repeat(indent));
        }
        self.text.push_str(text);
        self.text.push('\n');
    }

    fn blank(&mut self) {
        self.text.push('\n');
    }

    /// A labelled line: `label` padded to a column, then `value`.
    fn field(&mut self, indent: usize, label: &str, value: &str) {
        let label = self.paint(Style::Dim, &format!("{label:<9}"));
        self.line(indent, &format!("{label} {value}"));
    }

    /// `text`'s lines, at most `limit` of them unless `full`, then how many were left
    /// out.
    fn text(&mut self, indent: usize, text: &str, limit: usize) {
        let lines: Vec<&str> = text.lines().collect();
        let shown = if self.options.full {
            lines.len()
        } else {
            limit.min(lines.len())
        };
        for line in &lines[..shown] {
            self.line(indent, line);
        }
        if shown < lines.len() {
            let more = self.paint(
                Style::Dim,
                &format!("[{} more lines; --full shows them]", lines.len() - shown),
            );
            self.line(indent, &more);
        }
        if lines.is_empty() {
            let empty = self.paint(Style::Dim, "(empty)");
            self.line(indent, &empty);
        }
    }

    /// `value` as one line of JSON, cut at [`JSON_CHARS`] unless `full`. JSON escapes C0
    /// controls in strings; [`escape`] takes care of DEL and C1.
    fn json(&self, value: &Value) -> String {
        let text = escape(&value.to_string());
        if self.options.full {
            return text;
        }
        cut(&text, JSON_CHARS)
    }
}

/// `text` with its control characters other than newline and tab (C0, DEL and C1)
/// written as `\x1b`, so none reaches the terminal.
pub fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        if c.is_control() && c != '\n' && c != '\t' {
            let _ = write!(out, "\\x{:02x}", u32::from(c));
        } else {
            out.push(c);
        }
    }
    out
}

/// `view` with every string from the take passed through [`escape`]; JSON values are
/// escaped as they are rendered ([`Out::json`]). The patterns name every field, so a new
/// one cannot be missed.
fn escaped(view: &TakeView) -> TakeView {
    fn one(s: &mut String) {
        if s.contains(|c: char| c.is_control() && c != '\n' && c != '\t') {
            *s = escape(s);
        }
    }
    fn opt(s: &mut Option<String>) {
        s.iter_mut().for_each(one);
    }
    fn all(v: &mut [String]) {
        v.iter_mut().for_each(one);
    }
    fn entry(e: &mut Entry) {
        let Entry {
            path,
            test_id,
            recorded_at,
            age_seconds: _,
            retake_version,
            models,
            outcome: _,
            run_exit: _,
            complete: _,
            stale,
            error,
        } = e;
        one(path);
        opt(test_id);
        opt(recorded_at);
        opt(retake_version);
        all(models);
        opt(stale);
        opt(error);
    }
    fn resource(r: &mut ResourceRecord) {
        let ResourceRecord {
            exchange: _,
            provider,
            kind,
            id,
            action: _,
            take,
            test_id,
        } = r;
        one(provider);
        one(kind);
        one(id);
        opt(take);
        opt(test_id);
    }
    fn exchange(e: &mut ExchangeView) {
        let ExchangeView {
            index: _,
            method,
            path,
            query,
            api_version,
            request,
            response,
            fate: _,
        } = e;
        one(method);
        one(path);
        opt(query);
        opt(api_version);
        payload(request);
        if let Some(ResponseView {
            status: _,
            request_id,
            payload: p,
        }) = response
        {
            opt(request_id);
            payload(p);
        }
    }
    fn payload(p: &mut Payload) {
        match p {
            Payload::Empty | Payload::Json(_) | Payload::Base64 { bytes: _ } => {}
            Payload::Request(r) => request(r),
            Payload::Message(m) => message(m),
            Payload::Error(e) => api_error(e),
            Payload::Stream(StreamView {
                events: _,
                ended_ms: _,
                end: _,
                message: m,
                errors,
            }) => {
                m.iter_mut().for_each(message);
                errors.iter_mut().for_each(api_error);
            }
            Payload::Text(t) => one(t),
            Payload::Withheld(s) | Payload::Blob(s) => stored(s),
            Payload::Multipart(parts) => {
                for Part {
                    name,
                    filename,
                    media_type,
                    content,
                } in parts
                {
                    opt(name);
                    opt(filename);
                    opt(media_type);
                    payload(content);
                }
            }
        }
    }
    fn request(r: &mut MessagesRequest) {
        let MessagesRequest {
            model,
            system,
            tools,
            stream: _,
            messages,
            new_from: _,
        } = r;
        opt(model);
        opt(system);
        all(tools);
        messages.iter_mut().for_each(message);
    }
    fn message(m: &mut Message) {
        let Message {
            role,
            id,
            model,
            blocks,
            stop_reason,
            usage: _,
        } = m;
        one(role);
        opt(id);
        opt(model);
        blocks.iter_mut().for_each(block);
        opt(stop_reason);
    }
    fn block(b: &mut Block) {
        match b {
            Block::Text(t) => one(t),
            Block::Thinking { text, redacted: _ } => one(text),
            Block::ToolUse { id, name, input: _ } => {
                opt(id);
                one(name);
            }
            Block::ToolResult {
                tool_use_id,
                is_error: _,
                content,
            } => {
                opt(tool_use_id);
                content.iter_mut().for_each(block);
            }
            Block::Media {
                kind,
                title,
                source,
            } => {
                one(kind);
                opt(title);
                match source {
                    Source::Text { media_type, text } => {
                        one(media_type);
                        one(text);
                    }
                    Source::Blob(s) | Source::Withheld(s) => stored(s),
                    Source::Inline {
                        media_type,
                        bytes: _,
                    } => one(media_type),
                    Source::File(s) | Source::Url(s) => one(s),
                    Source::Other(_) => {}
                }
            }
            Block::Other { kind, value: _ } => one(kind),
        }
    }
    fn api_error(e: &mut ApiError) {
        let ApiError { kind, message } = e;
        one(kind);
        one(message);
    }
    fn stored(s: &mut Stored) {
        let Stored {
            media_type,
            bytes: _,
            sha256,
            file,
        } = s;
        one(media_type);
        one(sha256);
        if let Some((file, _)) = file {
            one(file);
        }
    }

    let mut view = view.clone();
    let TakeView {
        summary,
        allow_unscanned,
        unscanned: _,
        exchanges,
        resources,
        session,
    } = &mut view;
    entry(summary);
    all(allow_unscanned);
    exchanges.iter_mut().for_each(exchange);
    resources.iter_mut().for_each(resource);
    match session {
        Some(Session::Uses(ids) | Session::UsedBy(ids)) => all(ids),
        None => {}
    }
    view
}

/// `text` cut to `max` characters, marked with `…` when cut.
fn cut(text: &str, max: usize) -> String {
    match text.char_indices().nth(max) {
        Some((at, _)) => format!("{}…", &text[..at]),
        None => text.to_owned(),
    }
}

fn plural(n: usize, one: &str) -> String {
    if n == 1 {
        format!("1 {one}")
    } else {
        format!("{n} {one}s")
    }
}

/// `985 bytes`, `12.3 KiB`, `4.0 MiB`.
pub fn size(bytes: u64) -> String {
    match bytes {
        b if b < 1024 => plural(b as usize, "byte"),
        b if b < 1024 * 1024 => format!("{:.1} KiB", b as f64 / 1024.0),
        b => format!("{:.1} MiB", b as f64 / (1024.0 * 1024.0)),
    }
}

fn header(out: &mut Out, view: &TakeView) {
    let s = &view.summary;
    let title = out.paint(Style::Bold, &s.path);
    out.line(0, &title);
    out.field(2, "test", s.test_id.as_deref().unwrap_or("-"));
    let mut recorded = s.recorded_at.clone().unwrap_or_else(|| "-".to_owned());
    if let Some(age) = s.age_seconds {
        recorded.push_str(&format!(" ({} ago)", crate::ls::age(age)));
    }
    recorded.push_str(&format!(
        " by Retake {}",
        s.retake_version.as_deref().unwrap_or("(unknown version)")
    ));
    out.field(2, "recorded", &recorded);
    let result = crate::ls::result(s);
    let good = s.outcome == Some("passed") || s.run_exit == Some(Some(0));
    let result = out.paint(if good { Style::Green } else { Style::Yellow }, &result);
    out.field(2, "result", &result);
    let stale = match &s.stale {
        Some(why) => out.paint(Style::Yellow, &format!("{why}; re-record it")),
        None => "no".to_owned(),
    };
    out.field(2, "stale", &stale);
    if !s.models.is_empty() {
        out.field(2, "models", &s.models.join(", "));
    }
    let mut exchanges = view.exchanges.len().to_string();
    let skipped = view
        .exchanges
        .iter()
        .filter(|e| e.fate != Fate::Replayed)
        .count();
    if skipped > 0 {
        exchanges.push_str(&format!(", {skipped} not replayed"));
    }
    out.field(2, "exchanges", &exchanges);
    if !view.allow_unscanned.is_empty() || view.unscanned > 0 {
        out.field(
            2,
            "unscanned",
            &format!(
                "allowed for {}; {} stored unscanned",
                view.allow_unscanned.join(", "),
                match view.unscanned {
                    0 => "no part".to_owned(),
                    n => plural(n, "part"),
                }
            ),
        );
    }
    for r in &view.resources {
        let action = serde_json::to_value(r.action)
            .ok()
            .and_then(|v| v.as_str().map(str::to_owned))
            .unwrap_or_default();
        out.field(2, "resource", &format!("{action} {}", r.describe()));
    }
    match &view.session {
        Some(Session::Uses(ids)) => out.field(
            2,
            "session",
            &format!(
                "uses {} from _session.take: {}",
                plural(ids.len(), "ID"),
                ids.join(", ")
            ),
        ),
        Some(Session::UsedBy(tests)) => out.field(
            2,
            "session",
            &format!(
                "{} use its IDs: {}",
                plural(tests.len(), "test take"),
                tests.join(", ")
            ),
        ),
        None => {}
    }
}

fn render_exchange(out: &mut Out, e: &ExchangeView) {
    let mut title = format!("#{} {} {}", e.index, e.method, e.path);
    if let Some(q) = &e.query {
        title.push('?');
        title.push_str(q);
    }
    let title = out.paint(Style::Bold, &title);
    let status = match &e.response {
        Some(r) => {
            let style = if (200..300).contains(&r.status) {
                Style::Green
            } else {
                Style::Red
            };
            out.paint(style, &r.status.to_string())
        }
        None => out.paint(Style::Yellow, "no response"),
    };
    let streamed = match e.response.as_ref().map(|r| &r.payload) {
        Some(Payload::Stream(_)) => ", streamed",
        _ => "",
    };
    out.line(0, &format!("{title} -> {status}{streamed}"));

    let mut meta = Vec::new();
    let requested = match &e.request {
        Payload::Request(r) => r.model.clone(),
        _ => None,
    };
    let served = e.response.as_ref().and_then(|r| match &r.payload {
        Payload::Message(m) => m.model.clone(),
        Payload::Stream(s) => s.message.as_ref().and_then(|m| m.model.clone()),
        _ => None,
    });
    match (requested, served) {
        (Some(r), Some(s)) if r != s => meta.push(format!("model {r} (served by {s})")),
        (Some(m), _) | (None, Some(m)) => meta.push(format!("model {m}")),
        (None, None) => {}
    }
    if let Some(id) = e.response.as_ref().and_then(|r| r.request_id.as_ref()) {
        meta.push(format!("request-id {id}"));
    }
    if let Some(v) = &e.api_version {
        meta.push(format!("anthropic-version {v}"));
    }
    if !meta.is_empty() {
        let meta = out.paint(Style::Dim, &meta.join(", "));
        out.line(3, &meta);
    }
    match e.fate {
        Fate::Dropped { retried_by } => {
            let note = out.paint(
                Style::Yellow,
                &format!("dropped: retried by #{retried_by}, not replayed"),
            );
            out.line(3, &note);
        }
        Fate::NoResponse => {
            let note = out.paint(
                Style::Yellow,
                "no response record: the recording stopped first; not replayed",
            );
            out.line(3, &note);
        }
        Fate::Replayed | Fate::Unfinished => {}
    }

    match &e.request {
        Payload::Request(r) => request(out, r),
        other => payload(out, 3, "request", other),
    }
    if let Some(r) = &e.response {
        match &r.payload {
            Payload::Message(m) => message(out, m),
            Payload::Stream(s) => stream(out, s),
            Payload::Error(err) => body_error(out, r.status, err),
            other => payload(out, 3, "response", other),
        }
    }
}

/// A non-streamed error response, with how recording classifies it (ADR 0003 item 4):
/// by its status and its error type, the stricter winning.
fn body_error(out: &mut Out, status: u16, e: &ApiError) {
    use crate::errors::{ErrorClass, classify};
    let kind = (status >= 400 && !e.kind.is_empty()).then_some(e.kind.as_str());
    let by_status = classify(status, None, None);
    let class = match classify(status, None, kind) {
        ErrorClass::Success => return api_error(out, 3, e),
        ErrorClass::Kept => "a request error, kept".to_owned(),
        c if c != by_status => format!(
            "{}; by its status alone, {}",
            c.described(),
            by_status.described()
        ),
        c => c.described().to_owned(),
    };
    let line = out.paint(
        Style::Red,
        &format!("error {}: {} ({class})", e.kind, e.message),
    );
    out.line(3, &line);
}

fn request(out: &mut Out, r: &MessagesRequest) {
    if let Some(system) = &r.system {
        if out.options.full {
            out.field(3, "system", "");
            out.text(5, system, usize::MAX);
        } else {
            let mut lines = system.lines();
            let mut first = cut(lines.next().unwrap_or_default(), SYSTEM_CHARS);
            let more = lines.count();
            if more > 0 {
                let note = format!(" [+{}]", plural(more, "line"));
                first.push_str(&out.paint(Style::Dim, &note));
            }
            out.field(3, "system", &first);
        }
    }
    if !r.tools.is_empty() {
        out.field(3, "tools", &r.tools.join(", "));
    }
    let from = if out.options.full { 0 } else { r.new_from };
    if from > 0 {
        let note = out.paint(
            Style::Dim,
            &format!(
                "({} before this turn; --full shows them)",
                plural(from, "message")
            ),
        );
        out.line(3, &note);
    }
    for m in &r.messages[from..] {
        message(out, m);
    }
}

fn usage(u: &Usage) -> String {
    let mut parts = Vec::new();
    if let Some(n) = u.input {
        parts.push(format!("{n} in"));
    }
    if let Some(n) = u.output {
        parts.push(format!("{n} out"));
    }
    if let Some(n) = u.cache_read.filter(|&n| n > 0) {
        parts.push(format!("{n} cache read"));
    }
    if let Some(n) = u.cache_write.filter(|&n| n > 0) {
        parts.push(format!("{n} cache write"));
    }
    format!("tokens {}", parts.join(", "))
}

fn message(out: &mut Out, m: &Message) {
    let style = if m.role == "user" {
        Style::Cyan
    } else {
        Style::Magenta
    };
    let mut role = out.paint(style, if m.role.is_empty() { "?" } else { &m.role });
    let mut meta = Vec::new();
    if let Some(reason) = &m.stop_reason {
        meta.push(format!("stop {reason}"));
    }
    if let Some(u) = &m.usage {
        meta.push(usage(u));
    }
    if !meta.is_empty() {
        role.push_str("  ");
        role.push_str(&out.paint(Style::Dim, &meta.join(", ")));
    }
    out.line(3, &role);
    for b in &m.blocks {
        block(out, 5, b, TEXT_LINES);
    }
    if m.blocks.is_empty() {
        let empty = out.paint(Style::Dim, "(no content)");
        out.line(5, &empty);
    }
}

fn block(out: &mut Out, indent: usize, b: &Block, limit: usize) {
    match b {
        Block::Text(text) => out.text(indent, text, limit),
        Block::Thinking { redacted: true, .. } => {
            let t = out.paint(Style::Dim, "redacted thinking (encrypted by the provider)");
            out.line(indent, &t);
        }
        Block::Thinking { text, .. } if text.is_empty() => {
            let t = out.paint(
                Style::Dim,
                "thinking (no text returned, only its signature)",
            );
            out.line(indent, &t);
        }
        Block::Thinking { text, .. } if out.options.full => {
            let t = out.paint(Style::Dim, "thinking");
            out.line(indent, &t);
            out.text(indent + 2, text, usize::MAX);
        }
        Block::Thinking { text, .. } => {
            let t = out.paint(
                Style::Dim,
                &format!(
                    "thinking ({}, hidden; --full shows it)",
                    plural(text.chars().count(), "char")
                ),
            );
            out.line(indent, &t);
        }
        Block::ToolUse { id, name, input } => {
            let label = out.paint(Style::Yellow, "tool_use");
            let mut line = format!("{label} {name} {}", out.json(input));
            if let Some(id) = id {
                line.push_str(&out.paint(Style::Dim, &format!("  {id}")));
            }
            out.line(indent, &line);
        }
        Block::ToolResult {
            tool_use_id,
            is_error,
            content,
        } => {
            let label = out.paint(Style::Yellow, "tool_result");
            let mut line = label;
            if *is_error {
                line.push(' ');
                line.push_str(&out.paint(Style::Red, "error"));
            }
            if let Some(id) = tool_use_id {
                line.push_str(&out.paint(Style::Dim, &format!("  {id}")));
            }
            out.line(indent, &line);
            for b in content {
                block(out, indent + 2, b, RESULT_LINES);
            }
        }
        Block::Media {
            kind,
            title,
            source,
        } => {
            let mut line = kind.clone();
            if let Some(t) = title {
                line.push_str(&format!(" {t:?}"));
            }
            line.push_str(": ");
            match source {
                Source::Text { media_type, text } => {
                    line.push_str(&format!("{media_type}, {}", plural(text.len(), "byte")));
                    out.line(indent, &line);
                    out.text(indent + 2, text, RESULT_LINES);
                    return;
                }
                Source::Blob(s) => line.push_str(&stored(out, s, "blob")),
                Source::Withheld(s) => line.push_str(&stored(out, s, "withheld")),
                Source::Inline { media_type, bytes } => line.push_str(&format!(
                    "{media_type}, {} inline (base64)",
                    size(*bytes as u64)
                )),
                Source::File(id) => line.push_str(&format!("file {id}")),
                Source::Url(url) => line.push_str(&format!("url {url}")),
                Source::Other(v) => line.push_str(&out.json(v)),
            }
            out.line(indent, &line);
        }
        Block::Other { kind, value } => {
            let label = if kind.is_empty() { "content" } else { kind };
            let line = format!("{} {}", out.paint(Style::Dim, label), out.json(value));
            out.line(indent, &line);
        }
    }
}

/// A blob or withheld part: media type, size and where it is (never its content).
fn stored(out: &Out, s: &Stored, how: &str) -> String {
    let mut text = format!("{}, {}, {how}", s.media_type, size(s.bytes));
    match &s.file {
        Some((file, true)) => text.push_str(&format!(" {file}")),
        Some((file, false)) => {
            text.push_str(&format!(" {file} "));
            text.push_str(&out.paint(Style::Red, "(missing)"));
        }
        None => text.push_str(&format!(" ({})", s.sha256)),
    }
    text
}

fn api_error(out: &mut Out, indent: usize, e: &ApiError) {
    let line = out.paint(Style::Red, &format!("error {}: {}", e.kind, e.message));
    out.line(indent, &line);
}

fn payload(out: &mut Out, indent: usize, label: &str, p: &Payload) {
    match p {
        Payload::Empty => {}
        Payload::Request(r) => request(out, r),
        Payload::Message(m) => message(out, m),
        Payload::Stream(s) => stream(out, s),
        Payload::Error(e) => api_error(out, indent, e),
        Payload::Json(v) => {
            let v = out.json(v);
            out.field(indent, label, &v);
        }
        Payload::Text(t) => {
            out.field(indent, label, "(text)");
            out.text(indent + 2, t, TEXT_LINES);
        }
        Payload::Withheld(s) => {
            let s = stored(out, s, "withheld");
            out.field(indent, label, &s);
        }
        Payload::Blob(s) => {
            let s = stored(out, s, "blob");
            out.field(indent, label, &s);
        }
        Payload::Base64 { bytes } => out.field(
            indent,
            label,
            &format!("{} inline (base64)", size(*bytes as u64)),
        ),
        Payload::Multipart(parts) => {
            out.field(
                indent,
                label,
                &format!("multipart/form-data, {}", plural(parts.len(), "part")),
            );
            for part in parts {
                let field = part.name.clone().unwrap_or_default();
                let name = match &part.filename {
                    Some(f) => format!("{f} (field {field})"),
                    None => field,
                };
                match &part.content {
                    Payload::Text(t) if !t.contains('\n') => {
                        out.line(indent + 2, &format!("{name}: {}", cut(t, JSON_CHARS)));
                    }
                    Payload::Blob(s) => {
                        let s = stored(out, s, "blob");
                        out.line(indent + 2, &format!("{name}: {s}"));
                    }
                    Payload::Withheld(s) => {
                        let s = stored(out, s, "withheld");
                        out.line(indent + 2, &format!("{name}: {s}"));
                    }
                    other => payload(out, indent + 2, &name, other),
                }
            }
        }
    }
}

fn stream(out: &mut Out, s: &StreamView) {
    if let Some(m) = &s.message {
        message(out, m);
    }
    // ADR 0003 item 4: an `error` event in a stream is classified by its type; say how,
    // since recording now refuses or drops the transient and account ones.
    for e in &s.errors {
        let class = match crate::errors::error_type_class(&e.kind) {
            crate::errors::ErrorClass::Account => "an account error",
            crate::errors::ErrorClass::Transient => "a transient error",
            _ => "a request error, kept",
        };
        let line = out.paint(
            Style::Red,
            &format!("error {}: {} (in the stream: {class})", e.kind, e.message),
        );
        out.line(5, &line);
    }
    let after = s
        .ended_ms
        .map(|ms| format!(" after {}.{:03}s", ms / 1000, ms % 1000))
        .unwrap_or_default();
    let (style, end) = match s.end {
        StreamEnd::Complete => (Style::Green, format!("complete{after}")),
        StreamEnd::UpstreamError => (
            Style::Red,
            format!("upstream_error{after}: the provider connection failed mid-stream"),
        ),
        StreamEnd::ClientClosed => (
            Style::Yellow,
            format!("client_closed{after}: the client stopped reading"),
        ),
        StreamEnd::Unfinished => (
            Style::Yellow,
            "unfinished: still in flight when the recording stopped; not replayed".to_owned(),
        ),
    };
    let end = out.paint(style, &end);
    out.field(
        3,
        "stream",
        &format!("{}, {end}", plural(s.events, "event")),
    );
}
