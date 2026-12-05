//! A run's redaction policy: the active patterns, `--allow-unscanned`, and the header
//! allow-list extensions from `retake.toml`. It also carries the `[match]` rules, since
//! replay matching runs redaction as one of its rules (ADR 0007 item 16a).

use super::body::{self, BodyForm, MediaRange, Side, UnscannedPart};
use super::{Placeholders, patterns::PatternSet};
use crate::config::{Config, ExtraHeader};
use crate::exchange::{Headers, Provider, Request};
use crate::headers;
use crate::matcher::rules::MatchRules;

#[derive(Debug, Clone, Default)]
pub struct Policy {
    pub patterns: PatternSet,
    /// `--allow-unscanned` (recording only; replay reads it from the take header).
    pub allow_unscanned: Vec<MediaRange>,
    pub request_headers: Vec<ExtraHeader>,
    pub response_headers: Vec<String>,
    /// Normalization rules for replay matching (ADR 0008).
    pub match_rules: MatchRules,
}

/// A request in the form it is stored: everything that can carry a secret redacted.
#[derive(Debug, Clone, PartialEq)]
pub struct StoredRequest {
    pub path: String,
    pub query: Option<String>,
    pub headers: Headers,
    pub body: BodyForm,
}

impl Policy {
    /// `token` is the run's `RETAKE_TOKEN` (ADR 0006 item 3).
    pub fn new(config: &Config, token: Option<&str>, allow_unscanned: Vec<MediaRange>) -> Policy {
        Policy {
            patterns: config.pattern_set(token),
            allow_unscanned,
            request_headers: config.request_headers.clone(),
            response_headers: config.response_headers.clone(),
            match_rules: config.match_rules.clone(),
        }
    }

    /// Built-in defaults, without a token: what tests and tools use.
    pub fn builtin() -> Policy {
        Policy::new(&Config::default(), None, Vec::new())
    }

    /// The request headers recorded for `provider` (ADR 0005 item 2).
    pub fn request_allow_list(&self, provider: Provider) -> Vec<&str> {
        let mut list = headers::request_allow_list(provider).to_vec();
        list.extend(self.request_headers.iter().map(|h| h.name.as_str()));
        list
    }

    /// The response headers recorded for `provider` (ADR 0005 item 2).
    pub fn response_allow_list(&self, provider: Provider) -> Vec<&str> {
        let mut list = headers::response_allow_list(provider).to_vec();
        list.extend(self.response_headers.iter().map(String::as_str));
        list
    }

    /// User-added request headers that count for matching (ADR 0007 item 16).
    pub fn match_headers(&self) -> Vec<String> {
        self.request_headers
            .iter()
            .filter(|h| h.matches)
            .map(|h| h.name.clone())
            .collect()
    }

    /// Header values redacted.
    pub fn headers(&self, headers: &Headers, placeholders: &mut Placeholders) -> Headers {
        headers
            .iter()
            .map(|(n, v)| {
                let v = placeholders
                    .redact(&self.patterns, v)
                    .unwrap_or_else(|| v.clone());
                (n.clone(), v)
            })
            .collect()
    }

    /// `text` redacted.
    pub fn text(&self, text: &str, placeholders: &mut Placeholders) -> String {
        placeholders
            .redact(&self.patterns, text)
            .unwrap_or_else(|| text.to_owned())
    }

    /// `request` as stored. `allow` is the opt-in in force (the run's when recording, the
    /// take's when matching).
    pub fn request(
        &self,
        request: &Request,
        allow: &[MediaRange],
        placeholders: &mut Placeholders,
        unscanned: &mut Vec<UnscannedPart>,
    ) -> StoredRequest {
        // Redacted in this order, so placeholders are numbered path first.
        let path = self.text(&request.path, placeholders);
        let query = request.query.as_ref().map(|q| self.text(q, placeholders));
        let mut headers = self.headers(&request.headers, placeholders);
        let body = body::store(
            Side::Request,
            &request.body,
            &request.headers,
            &self.patterns,
            allow,
            placeholders,
            unscanned,
        );
        if matches!(body, BodyForm::Multipart(_)) {
            // The boundary is random on every run and not stored (ADR 0009 item 11).
            for (name, value) in &mut headers {
                if name == "content-type" {
                    *value = "multipart/form-data".to_owned();
                }
            }
        }
        StoredRequest {
            path,
            query,
            headers,
            body,
        }
    }

    /// A full response body as stored.
    pub fn response_body(
        &self,
        bytes: &[u8],
        headers: &Headers,
        placeholders: &mut Placeholders,
        unscanned: &mut Vec<UnscannedPart>,
    ) -> BodyForm {
        body::store(
            Side::Response,
            bytes,
            headers,
            &self.patterns,
            &self.allow_unscanned,
            placeholders,
            unscanned,
        )
    }
}
