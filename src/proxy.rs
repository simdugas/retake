//! The local HTTP proxy the wrapped command talks to.
//!
//! Provider traffic lives under Retake-owned prefixes (ADR 0006 item 1): a request to
//! `/anthropic/v1/messages` is the provider request `/v1/messages`. In record mode it is
//! forwarded upstream and the completed exchange goes to the [`TakeWriter`]; a streamed
//! response is passed to the client as it arrives and recorded event by event
//! ([`crate::stream`]). In replay mode it goes to the [`Matcher`] and nothing touches the
//! network.

use crate::connection::{BreakableListener, Breaker, interrupt};
use crate::control::{self, InFlight, Route, Sink, Takes};
use crate::decompress;
use crate::errors::{Observed, classify};
use crate::exchange::{Exchange, Provider, Request, Response, ResponseBody, StreamOutcome};
use crate::headers;
use crate::matcher::{Matched, Matcher, NoMatch, NoMatchKind};
use crate::redact::policy::Policy;
use crate::stream::{
    Pacing, RecordContext, StreamRecorder, replay_body, report_write_error, with_writer,
};
use crate::take::TakeWriter;
use axum::Router;
use axum::body::{Body, Bytes};
use axum::extract::{ConnectInfo, DefaultBodyLimit, State};
use axum::http::{
    HeaderName, HeaderValue, StatusCode, header::CONTENT_ENCODING, header::CONTENT_TYPE,
};
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::oneshot;
use tokio::task::JoinHandle;

const SHUTDOWN_GRACE: Duration = Duration::from_secs(10);

const CONTROL_BODY_LIMIT: usize = 1024 * 1024;

/// Where record mode sends each provider's requests: the destination without its trailing
/// `/` and the provider's [`base_path`](crate::provider::ProviderSpec::base_path), which
/// request paths carry, or why the configured destination cannot be used.
#[derive(Debug, Clone, Default)]
pub struct Upstreams(Vec<(Provider, Result<String, String>)>);

impl Upstreams {
    /// Sets `provider`'s destination, or why it has none.
    pub fn set(&mut self, provider: Provider, destination: Result<String, String>) {
        self.0.retain(|(p, _)| *p != provider);
        self.0.push((provider, destination));
    }

    /// `provider`'s destination, if it has a usable one.
    pub fn destination(&self, provider: Provider) -> Option<&str> {
        self.base(provider).ok()
    }

    fn base(&self, provider: Provider) -> Result<&str, &str> {
        match self.0.iter().find(|(p, _)| *p == provider) {
            Some((_, Ok(base))) => Ok(base),
            Some((_, Err(why))) => Err(why),
            None => Err("no destination is configured"),
        }
    }
}

pub type SharedWriter = Arc<Mutex<Option<Box<dyn TakeWriter>>>>;
pub type SharedMatcher = Arc<Mutex<Box<dyn Matcher>>>;

pub enum Mode {
    Record {
        client: reqwest::Client,
        upstreams: Upstreams,
    },
    /// Replay holds no HTTP client at all, so it cannot contact the network.
    Replay {
        /// How recorded streams are paced (ADR 0004 item 4).
        pacing: Pacing,
        /// Print the differences normalization rules hid in each match (ADR 0008
        /// item 17).
        verbose: bool,
    },
}

/// Run counters for the summary.
#[derive(Debug, Default)]
pub struct Counters {
    pub recorded: AtomicUsize,
    /// Recorded streams that did not end normally (also counted in `recorded`).
    pub interrupted_streams: AtomicUsize,
    /// Forwarded but not handed to the writer (compressed responses).
    pub not_recorded: AtomicUsize,
    pub write_errors: AtomicUsize,
    pub upstream_errors: AtomicUsize,
    pub replayed: AtomicUsize,
    pub unmatched: AtomicUsize,
    pub exhausted: AtomicUsize,
    /// Replayed exchanges whose response body was withheld (ADR 0005 item 9).
    pub withheld: AtomicUsize,
}

impl Counters {
    pub fn get(counter: &AtomicUsize) -> usize {
        counter.load(Ordering::SeqCst)
    }
}

pub(crate) fn bump(counter: &AtomicUsize) {
    counter.fetch_add(1, Ordering::SeqCst);
}

pub struct ProxyState {
    pub mode: Mode,
    pub counters: Counters,
    /// Set when [`Proxy::stop`] gives up on in-flight requests. Streams cut off by that
    /// are left unfinished in the take, so readers drop them (ADR 0003 item 6).
    pub abandoned: AtomicBool,
    /// Where each request's exchange goes or comes from, and the plugin protocol.
    pub takes: Arc<Takes>,
    /// Redaction and header allow-lists (ADR 0005).
    pub policy: Arc<Policy>,
    /// `resource` records written while recording, for the run summary (ADR 0003
    /// item 9), each naming its take.
    pub resources: std::sync::Mutex<Vec<crate::resource::ResourceRecord>>,
    /// How many [`crate::stream::StreamRecorder`]s exist. [`Proxy::stop`] waits for
    /// them, so that what they write when dropped reaches the take before it closes.
    pub recorders: tokio::sync::watch::Sender<usize>,
    /// The providers record mode sent requests to, for the run summary.
    seen: std::sync::Mutex<Vec<Provider>>,
}

impl ProxyState {
    pub fn new(mode: Mode, takes: Arc<Takes>, policy: Arc<Policy>) -> ProxyState {
        ProxyState {
            mode,
            counters: Counters::default(),
            abandoned: AtomicBool::new(false),
            takes,
            policy,
            resources: std::sync::Mutex::new(Vec::new()),
            recorders: tokio::sync::watch::Sender::new(0),
            seen: std::sync::Mutex::new(Vec::new()),
        }
    }

    fn saw(&self, provider: Provider) {
        let mut seen = self.seen.lock().unwrap_or_else(|e| e.into_inner());
        if !seen.contains(&provider) {
            seen.push(provider);
        }
    }

    /// The providers record mode has sent requests to, in [`Provider::ALL`] order.
    pub fn providers_seen(&self) -> Vec<Provider> {
        let seen = self.seen.lock().unwrap_or_else(|e| e.into_inner());
        Provider::ALL
            .iter()
            .copied()
            .filter(|p| seen.contains(p))
            .collect()
    }
}

/// A running proxy.
pub struct Proxy {
    state: Arc<ProxyState>,
    addr: SocketAddr,
    shutdown: oneshot::Sender<()>,
    task: JoinHandle<std::io::Result<()>>,
}

impl Proxy {
    /// Binds `127.0.0.1:0` and starts serving.
    pub async fn start(state: Arc<ProxyState>) -> std::io::Result<Proxy> {
        let listener = tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
        let addr = listener.local_addr()?;
        let app = Router::new()
            .fallback(handle)
            .layer(DefaultBodyLimit::disable())
            .with_state(Arc::clone(&state));
        let (shutdown, rx) = oneshot::channel::<()>();
        let task = tokio::spawn(async move {
            let app = app.into_make_service_with_connect_info::<Breaker>();
            axum::serve(BreakableListener(listener), app)
                .with_graceful_shutdown(async {
                    let _ = rx.await;
                })
                .await
        });
        Ok(Proxy {
            state,
            addr,
            shutdown,
            task,
        })
    }

    pub fn addr(&self) -> SocketAddr {
        self.addr
    }

    /// The base URL an SDK for `provider` should use, e.g. `http://127.0.0.1:PORT/anthropic`
    /// or `http://127.0.0.1:PORT/openai/v1`.
    pub fn base_url(&self, provider: Provider) -> String {
        let spec = provider.spec();
        format!("http://{}/{}{}", self.addr, spec.prefix, spec.base_path)
    }

    /// Stops accepting connections and waits (bounded) for in-flight requests.
    pub async fn stop(self) {
        let _ = self.shutdown.send(());
        let deadline = tokio::time::Instant::now() + SHUTDOWN_GRACE;
        let mut task = self.task;
        match tokio::time::timeout_at(deadline, &mut task).await {
            Ok(Ok(Ok(()))) => {}
            Ok(Ok(Err(e))) => eprintln!("retake: proxy error: {e}"),
            Ok(Err(e)) => eprintln!("retake: proxy task failed: {e}"),
            Err(_) => {
                abandon(&self.state);
                task.abort();
                return;
            }
        }
        // `serve` can end before its connections have dropped their last response body,
        // and with it a stream recorder that still has the stream's end to write.
        let mut recorders = self.state.recorders.subscribe();
        let idle = recorders.wait_for(|n| *n == 0);
        if tokio::time::timeout_at(deadline, idle).await.is_err() {
            abandon(&self.state);
        }
    }
}

fn abandon(state: &ProxyState) {
    eprintln!(
        "retake: requests still in flight {}s after the command exited; dropping them",
        SHUTDOWN_GRACE.as_secs()
    );
    state.abandoned.store(true, Ordering::SeqCst);
}

async fn handle(
    State(state): State<Arc<ProxyState>>,
    ConnectInfo(breaker): ConnectInfo<Breaker>,
    req: axum::extract::Request,
) -> axum::response::Response {
    let (parts, body) = req.into_parts();

    if parts.uri.path().starts_with("/_retake/") {
        return control_call(&state, &parts, body).await;
    }
    let body = match axum::body::to_bytes(body, usize::MAX).await {
        Ok(b) => b,
        Err(e) => return unreadable_body(&e),
    };

    let Some((provider, path)) = route(parts.uri.path()) else {
        return retake_error(
            StatusCode::NOT_FOUND,
            "retake_unknown_route",
            &format!(
                "Retake has no route for {}; provider requests go under {}",
                parts.uri.path(),
                Provider::ALL
                    .iter()
                    .map(|p| format!("/{}/", p.prefix()))
                    .collect::<Vec<_>>()
                    .join(" or ")
            ),
        );
    };
    let query = parts.uri.query().map(str::to_owned);

    let test = match parts.headers.get(control::TEST_HEADER) {
        None => None,
        Some(v) => match control::decode_test_header(v.as_bytes()) {
            Some(id) => Some(id),
            None => {
                return error_response(
                    provider,
                    StatusCode::BAD_REQUEST,
                    "retake_bad_request",
                    &format!("invalid {} header", control::TEST_HEADER),
                );
            }
        },
    };
    let what = format!("{} {path}", parts.method);
    let (sink, inflight) = match state.takes.route(test.as_deref(), &what) {
        Route::Take { sink, inflight } => (sink, inflight),
        Route::Refuse(status, error_type, message) => {
            eprintln!("retake: refused {what}: {message}");
            let status = StatusCode::from_u16(status).unwrap_or(StatusCode::BAD_REQUEST);
            return error_response(provider, status, error_type, &message);
        }
    };

    let request = Request {
        provider,
        method: parts.method.as_str().to_owned(),
        path,
        query,
        headers: headers::allow_listed(&parts.headers, &state.policy.request_allow_list(provider)),
        body,
    };

    let response = match (&state.mode, sink) {
        (Mode::Record { client, upstreams }, Sink::Record { writer, errors }) => {
            let ctx = RecordContext {
                writer,
                state: Arc::clone(&state),
                errors,
            };
            record(ctx, client, upstreams, &parts, request, breaker).await
        }
        (Mode::Replay { pacing, verbose }, Sink::Replay { matcher, missing }) => {
            let replayed = match &matcher {
                Some(m) => replay(&state.counters, m, *pacing, *verbose, request, breaker),
                None => {
                    bump(&state.counters.unmatched);
                    eprintln!("retake: no recorded response for {what}: {missing}");
                    Replayed::Failed(error_response(
                        provider,
                        StatusCode::BAD_REQUEST,
                        "retake_no_match",
                        &missing,
                    ))
                }
            };
            match replayed {
                Replayed::Matched(response) => response,
                Replayed::Failed(response) => {
                    Takes::no_match(&inflight);
                    response
                }
            }
        }
        _ => internal_error(provider, "take does not fit the run's mode"),
    };
    keep_inflight_until_body_ends(response, inflight)
}

fn keep_inflight_until_body_ends(
    response: axum::response::Response,
    inflight: Option<InFlight>,
) -> axum::response::Response {
    use futures_util::StreamExt;
    let Some(guard) = inflight else {
        return response;
    };
    let (parts, body) = response.into_parts();
    // The stream is dropped before the closure holding the guard, so a recorder that
    // writes on drop (client closed) finishes before the test counts as idle.
    let body = body.into_data_stream().map(move |chunk| {
        let _held = &guard;
        chunk
    });
    axum::response::Response::from_parts(parts, Body::from_stream(body))
}

fn route(path: &str) -> Option<(Provider, String)> {
    let rest = path.strip_prefix('/')?;
    let (prefix, tail) = rest.split_once('/').unwrap_or((rest, ""));
    let provider = Provider::from_prefix(prefix)?;
    Some((provider, format!("/{tail}")))
}

async fn record(
    ctx: RecordContext,
    client: &reqwest::Client,
    upstreams: &Upstreams,
    parts: &axum::http::request::Parts,
    request: Request,
    breaker: Breaker,
) -> axum::response::Response {
    let state = Arc::clone(&ctx.state);
    state.saw(request.provider);
    let base = match upstreams.base(request.provider) {
        Ok(base) => base,
        Err(why) => return unconfigured(&ctx, &request, why),
    };
    let mut url = format!("{base}{}", request.path);
    if let Some(q) = &request.query {
        url.push('?');
        url.push_str(q);
    }

    let mut upstream_req = client.request(parts.method.clone(), &url);
    for (name, value) in &parts.headers {
        if !headers::is_dropped_from_request(name.as_str()) {
            upstream_req = upstream_req.header(name, value);
        }
    }
    // Ask for an uncompressed body so it can be scanned and stored (ADR 0005 item 9).
    upstream_req = upstream_req
        .header("accept-encoding", "identity")
        .body(request.body.clone());

    let upstream_resp = match upstream_req.send().await {
        Ok(r) => r,
        Err(e) => return upstream_error(&ctx, &request, &url, &e),
    };
    let started = Instant::now();
    let status = upstream_resp.status();
    let mut resp_headers = upstream_resp.headers().clone();
    join_content_encoding(&mut resp_headers);
    if is_event_stream(&resp_headers) {
        return relay_stream(ctx, request, upstream_resp, started, breaker).await;
    }
    let mut resp_body = match upstream_resp.bytes().await {
        Ok(b) => b,
        Err(e) => return upstream_error(&ctx, &request, &url, &e),
    };
    // ADR 0009 item 10: a compressed body is decoded, then recorded and forwarded like
    // any other. One Retake cannot decode is recorded as it is, and the writer withholds
    // it (ADR 0005 item 9).
    if let Some(encoding) = decodable(&resp_headers) {
        match decompress::decode(encoding, &resp_body) {
            Ok(decoded) => {
                resp_body = Bytes::from(decoded);
                resp_headers.remove(CONTENT_ENCODING);
            }
            Err(e) => eprintln!(
                "retake: cannot decode the {encoding:?} response to {} {}: {e}; it is \
                 withheld from the take",
                request.method, request.path
            ),
        }
    }

    let response = Response {
        status: status.as_u16(),
        headers: headers::allow_listed(
            &resp_headers,
            &state.policy.response_allow_list(request.provider),
        ),
        body: ResponseBody::Full(resp_body.clone()),
    };
    let provider = request.provider;
    append(&ctx, Exchange { request, response }).await;

    forwarded_response(provider, status, &resp_headers, Body::from(resp_body))
}

fn forwarded_response(
    provider: Provider,
    status: StatusCode,
    resp_headers: &axum::http::HeaderMap,
    body: Body,
) -> axum::response::Response {
    let mut builder = axum::http::Response::builder().status(status);
    for (name, value) in resp_headers {
        if !headers::is_dropped_from_response(name.as_str()) {
            builder = builder.header(name, value);
        }
    }
    builder
        .body(body)
        .unwrap_or_else(|e| internal_error(provider, &e.to_string()))
}

fn is_event_stream(headers: &axum::http::HeaderMap) -> bool {
    headers
        .get(CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|ct| {
            ct.split(';')
                .next()
                .is_some_and(|t| t.trim().eq_ignore_ascii_case("text/event-stream"))
        })
}

async fn relay_stream(
    ctx: RecordContext,
    request: Request,
    upstream: reqwest::Response,
    started: Instant,
    breaker: Breaker,
) -> axum::response::Response {
    let status = upstream.status();
    let mut resp_headers = upstream.headers().clone();
    join_content_encoding(&mut resp_headers);
    let what = format!("{} {}", request.method, request.path);
    let provider = request.provider;
    let state = Arc::clone(&ctx.state);
    // ADR 0009 item 10: a compressed stream is decoded before SSE parsing, and the
    // client gets it decoded, as replay serves it.
    let decoder = decodable(&resp_headers).and_then(|e| decompress::Decoder::new(e).ok());
    if decoder.is_some() {
        resp_headers.remove(CONTENT_ENCODING);
    }
    let recorder = match unrecordable_reason(&resp_headers) {
        Some(reason) => {
            bump(&state.counters.not_recorded);
            eprintln!("retake: not recording {what}: {reason} (not supported yet)");
            None
        }
        None => {
            let allow = state.policy.response_allow_list(request.provider);
            let stored_headers = headers::allow_listed(&resp_headers, &allow);
            StreamRecorder::begin(ctx, request, status.as_u16(), stored_headers, started).await
        }
    };

    let relay = Relay {
        upstream,
        recorder,
        decoder,
        state,
        what,
        breaker,
        finished: false,
    };
    let body = futures_util::stream::unfold(relay, |mut relay| async move {
        let chunk = relay.next_chunk().await?;
        Some((chunk, relay))
    });
    forwarded_response(provider, status, &resp_headers, Body::from_stream(body))
}

struct Relay {
    upstream: reqwest::Response,
    recorder: Option<StreamRecorder>,
    decoder: Option<decompress::Decoder>,
    state: Arc<ProxyState>,
    what: String,
    breaker: Breaker,
    finished: bool,
}

impl Relay {
    async fn next_chunk(&mut self) -> Option<Result<Bytes, std::io::Error>> {
        if self.finished {
            return None;
        }
        match self.upstream.chunk().await {
            Ok(Some(chunk)) => {
                let chunk = match self.decoder.as_mut().map(|d| d.feed(&chunk)) {
                    None => chunk,
                    Some(Ok(decoded)) => Bytes::from(decoded),
                    Some(Err(e)) => {
                        return Some(Err(self.fail(format!("cannot decode it: {e}")).await));
                    }
                };
                if let Some(r) = &mut self.recorder
                    && let Err(e) = r.chunk(&chunk).await
                {
                    return Some(Err(self.fail(format!("cannot parse it: {e}")).await));
                }
                Some(Ok(chunk))
            }
            Ok(None) => {
                let rest = match self.decoder.take().map(decompress::Decoder::finish) {
                    None => Vec::new(),
                    Some(Ok(rest)) => rest,
                    Some(Err(e)) => {
                        return Some(Err(self.fail(format!("cannot decode it: {e}")).await));
                    }
                };
                if let Some(r) = &mut self.recorder {
                    if let Err(e) = r.chunk(&rest).await {
                        return Some(Err(self.fail(format!("cannot parse it: {e}")).await));
                    }
                    r.end(StreamOutcome::Complete).await;
                }
                self.finished = true;
                (!rest.is_empty()).then(|| Ok(Bytes::from(rest)))
            }
            Err(e) => Some(Err(self.fail(e).await)),
        }
    }

    async fn fail(&mut self, e: impl std::fmt::Display + Send) -> std::io::Error {
        bump(&self.state.counters.upstream_errors);
        eprintln!(
            "retake: upstream stream for {} failed: {e}; ending the client's stream too",
            self.what
        );
        if let Some(r) = &mut self.recorder {
            r.end(StreamOutcome::UpstreamError).await;
        }
        self.finished = true;
        interrupt(&self.breaker).await
    }
}

/// ADR 0009 item 10: several `content-encoding` lines are one list of layered encodings,
/// so they become one comma-separated line, which the decoder refuses and the take writer
/// reads as compressed (ADR 0005 item 9).
fn join_content_encoding(headers: &mut axum::http::HeaderMap) {
    let mut values = headers.get_all(CONTENT_ENCODING).iter();
    let Some(first) = values.next() else {
        return;
    };
    let mut joined = first.as_bytes().to_vec();
    let mut several = false;
    for value in values {
        several = true;
        joined.extend_from_slice(b", ");
        joined.extend_from_slice(value.as_bytes());
    }
    if several && let Ok(value) = HeaderValue::from_bytes(&joined) {
        headers.insert(CONTENT_ENCODING, value);
    }
}

fn decodable(headers: &axum::http::HeaderMap) -> Option<decompress::Encoding> {
    let value = headers.get(CONTENT_ENCODING)?.to_str().ok()?;
    decompress::Encoding::parse(Some(value)).ok().flatten()
}

fn unrecordable_reason(headers: &axum::http::HeaderMap) -> Option<&'static str> {
    let compressed = headers.get_all(CONTENT_ENCODING).iter().any(|v| {
        v.to_str()
            .map_or(true, |e| !e.trim().eq_ignore_ascii_case("identity"))
    });
    compressed.then_some("compressed response body")
}

async fn append(ctx: &RecordContext, exchange: Exchange) {
    let counters = &ctx.state.counters;
    let what = format!("{} {}", exchange.request.method, exchange.request.path);
    let provider = exchange.request.provider;
    let status = exchange.response.status;
    // ADR 0003 item 4: a non-streamed error body's `error.type` counts with the status.
    let error_type = exchange
        .response
        .body
        .full()
        .and_then(|body| crate::errors::body_error(provider, status, body));
    let key = ctx.retry_key(&exchange.request);
    let found = crate::resource::detect(&exchange);
    let appended = with_writer(&ctx.writer, move |w| {
        let id = w.append(&exchange)?;
        Ok((
            id,
            found
                .map(|f| w.resource(id, &f))
                .transpose()
                .map(Option::flatten),
        ))
    })
    .await;
    let appended = appended.map(|(id, resource)| {
        match resource {
            Ok(Some(record)) => ctx
                .state
                .resources
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push(record),
            Ok(None) => {}
            Err(e) => report_write_error(&ctx.state, &format!("{what} (resource record)"), &e),
        }
        id
    });
    match appended {
        Ok(id) => {
            bump(&counters.recorded);
            if let Some(key) = key {
                let class = classify(provider, status, None, error_type.as_deref());
                let detail = match &error_type {
                    Some(kind) if error_type_raises_class(provider, status, kind) => {
                        format!("{status}, {kind}")
                    }
                    _ => status.to_string(),
                };
                ctx.track(Observed {
                    id,
                    key,
                    class,
                    status,
                    error_type,
                    streamed: false,
                    what: format!("#{} {what} ({detail})", id.0),
                })
                .await;
            }
        }
        Err(e) => report_write_error(&ctx.state, &what, &e),
    }
}

fn error_type_raises_class(provider: Provider, status: u16, kind: &str) -> bool {
    classify(provider, status, None, Some(kind)) != classify(provider, status, None, None)
}

enum Replayed {
    Matched(axum::response::Response),
    Failed(axum::response::Response),
}

fn replay(
    counters: &Counters,
    matcher: &SharedMatcher,
    pacing: Pacing,
    verbose: bool,
    request: Request,
    breaker: Breaker,
) -> Replayed {
    let result = match matcher.lock() {
        Ok(mut m) => m.find(&request),
        Err(_) => {
            return Replayed::Failed(internal_error(
                request.provider,
                "matcher is unusable after an earlier panic",
            ));
        }
    };
    match result {
        Ok(Matched {
            response,
            warnings,
            hidden,
        }) => {
            for w in warnings {
                eprintln!("retake: warning: {w}");
            }
            if verbose && !hidden.is_empty() {
                eprintln!(
                    "retake: {} {}: {}",
                    request.method,
                    request.path,
                    hidden.join("\n")
                );
            }
            if let ResponseBody::Withheld(w) = &response.body {
                bump(&counters.withheld);
                eprintln!(
                    "retake: no recorded response body for {} {} (retake_withheld): the \
                     recording withheld it ({}, {} bytes)",
                    request.method, request.path, w.media_type, w.bytes
                );
                return Replayed::Failed(recorded_response(
                    request.provider,
                    response,
                    pacing,
                    breaker,
                ));
            }
            bump(&counters.replayed);
            Replayed::Matched(recorded_response(
                request.provider,
                response,
                pacing,
                breaker,
            ))
        }
        Err(NoMatch { kind, message }) => {
            let error_type = match kind {
                NoMatchKind::Unmatched => {
                    bump(&counters.unmatched);
                    "retake_no_match"
                }
                NoMatchKind::Exhausted => {
                    bump(&counters.exhausted);
                    "retake_exhausted"
                }
            };
            eprintln!(
                "retake: no recorded response for {} {} ({error_type}):\n{message}",
                request.method, request.path
            );
            Replayed::Failed(error_response(
                request.provider,
                StatusCode::BAD_REQUEST,
                error_type,
                &message,
            ))
        }
    }
}

fn recorded_response(
    provider: Provider,
    response: Response,
    pacing: Pacing,
    breaker: Breaker,
) -> axum::response::Response {
    let mut builder = axum::http::Response::builder().status(response.status);
    for (name, value) in &response.headers {
        let (Ok(name), Ok(value)) = (
            HeaderName::from_bytes(name.as_bytes()),
            HeaderValue::from_str(value),
        ) else {
            return internal_error(provider, &format!("recorded header {name:?} is invalid"));
        };
        builder = builder.header(name, value);
    }
    let body = match response.body {
        ResponseBody::Full(bytes) => Body::from(bytes),
        ResponseBody::Stream(stream) => replay_body(stream, pacing, breaker),
        // ADR 0005 item 9: the recorded body was not stored, so there is nothing to serve.
        ResponseBody::Withheld(w) => {
            return error_response(
                provider,
                StatusCode::BAD_GATEWAY,
                "retake_withheld",
                &format!(
                    "the recorded response body ({}, {} bytes) could not be scanned for \
                     secrets and was withheld from the take; record with \
                     `--allow-unscanned {}` to store it",
                    w.media_type, w.bytes, w.media_type
                ),
            );
        }
    };
    builder
        .body(body)
        .unwrap_or_else(|e| internal_error(provider, &e.to_string()))
}

/// A request whose provider has no usable destination: not sent, and counted like one
/// that could not reach the provider (ADR 0003 item 4).
fn unconfigured(ctx: &RecordContext, request: &Request, why: &str) -> axum::response::Response {
    bump(&ctx.state.counters.upstream_errors);
    let name = request.provider.spec().name;
    let message = ctx
        .state
        .policy
        .printable(&format!("Retake has no {name} destination: {why}"));
    eprintln!("retake: {message}");
    ctx.track_unreached(request);
    error_response(
        request.provider,
        StatusCode::BAD_GATEWAY,
        "retake_upstream_error",
        &message,
    )
}

fn upstream_error(
    ctx: &RecordContext,
    request: &Request,
    url: &str,
    e: &reqwest::Error,
) -> axum::response::Response {
    bump(&ctx.state.counters.upstream_errors);
    let policy = &ctx.state.policy;
    eprintln!(
        "retake: {}",
        policy.printable(&format!("upstream request to {url} failed: {e}"))
    );
    ctx.track_unreached(request);
    error_response(
        request.provider,
        StatusCode::BAD_GATEWAY,
        "retake_upstream_error",
        &policy.printable(&format!("Retake could not reach the provider: {e}")),
    )
}

async fn control_call(
    state: &ProxyState,
    parts: &axum::http::request::Parts,
    body: Body,
) -> axum::response::Response {
    use futures_util::StreamExt;
    if let Some(refused) = control::unauthorized(&state.takes, parts) {
        return refused;
    }
    let too_large = || {
        retake_error(
            StatusCode::PAYLOAD_TOO_LARGE,
            "retake_bad_request",
            &format!("control call bodies are limited to {CONTROL_BODY_LIMIT} bytes"),
        )
    };
    let announced = parts
        .headers
        .get(axum::http::header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse::<u64>().ok());
    if announced.is_some_and(|n| n > CONTROL_BODY_LIMIT as u64) {
        return too_large();
    }
    let mut read = Vec::new();
    let mut frames = body.into_data_stream();
    while let Some(frame) = frames.next().await {
        let frame = match frame {
            Ok(f) => f,
            Err(e) => return unreadable_body(&e),
        };
        if read.len() + frame.len() > CONTROL_BODY_LIMIT {
            return too_large();
        }
        read.extend_from_slice(&frame);
    }
    control::handle(&state.takes, parts, &read).await
}

fn unreadable_body(e: &axum::Error) -> axum::response::Response {
    retake_error(
        StatusCode::BAD_REQUEST,
        "retake_bad_request",
        &format!("could not read request body: {e}"),
    )
}

fn internal_error(provider: Provider, message: &str) -> axum::response::Response {
    eprintln!("retake: internal error: {message}");
    error_response(
        provider,
        StatusCode::INTERNAL_SERVER_ERROR,
        "retake_internal_error",
        message,
    )
}

/// The JSON error body of Retake's own routes (control calls) and of requests that are
/// under no provider's route. Provider routes answer in the provider's shape
/// ([`ProviderSpec::error_body`](crate::provider::ProviderSpec::error_body)).
pub fn error_body(error_type: &str, message: &str) -> Bytes {
    let body = serde_json::json!({
        "type": "error",
        "error": { "type": error_type, "message": message },
    });
    Bytes::from(body.to_string())
}

/// An error Retake returns on a `provider` route, in that provider's shape.
fn error_response(
    provider: Provider,
    status: StatusCode,
    error_type: &str,
    message: &str,
) -> axum::response::Response {
    let body = (provider.spec().error_body)(error_type, message);
    json_error(status, Bytes::from(body.to_string()))
}

/// An error Retake returns outside any provider route ([`error_body`]).
fn retake_error(status: StatusCode, error_type: &str, message: &str) -> axum::response::Response {
    json_error(status, error_body(error_type, message))
}

fn json_error(status: StatusCode, body: Bytes) -> axum::response::Response {
    axum::http::Response::builder()
        .status(status)
        .header(CONTENT_TYPE, "application/json")
        .body(Body::from(body))
        .expect("static error response is valid")
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn control_proxy(token: &str) -> (Proxy, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        let policy = Arc::new(Policy::builtin());
        let backends = crate::app::Backends::production(Arc::clone(&policy), dir.path());
        let takes = Takes::new(
            control::Kind::Replay {
                store: backends.store,
                matcher: backends.matcher,
                allow_failed: false,
            },
            dir.path().to_owned(),
            Sink::Replay {
                matcher: None,
                missing: "no take".into(),
            },
            Duration::from_secs(1),
            token.to_owned(),
        );
        let mode = Mode::Replay {
            pacing: crate::stream::Pacing::Instant,
            verbose: false,
        };
        let state = Arc::new(ProxyState::new(mode, Arc::new(takes), policy));
        (Proxy::start(state).await.unwrap(), dir)
    }

    async fn status_line(proxy: &Proxy, head: &str, body: &[u8]) -> String {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let mut conn = tokio::net::TcpStream::connect(proxy.addr()).await.unwrap();
        conn.write_all(head.as_bytes()).await.unwrap();
        conn.write_all(body).await.unwrap();
        let mut got = Vec::new();
        let read = async {
            let mut buf = [0u8; 1024];
            while !got.windows(2).any(|w| w == b"\r\n") {
                let n = conn.read(&mut buf).await.unwrap();
                assert!(n > 0, "closed without a response");
                got.extend_from_slice(&buf[..n]);
            }
        };
        tokio::time::timeout(Duration::from_secs(30), read)
            .await
            .expect("no response while the request body is unfinished");
        let text = String::from_utf8_lossy(&got);
        text.lines().next().unwrap().to_owned()
    }

    #[tokio::test]
    async fn control_calls_are_authorized_before_their_body_is_read() {
        let (proxy, _dir) = control_proxy("right").await;
        let head = "POST /_retake/test/begin HTTP/1.1\r\nhost: x\r\n\
                    authorization: Bearer wrong\r\ncontent-type: application/json\r\n\
                    content-length: 1000000000\r\n\r\n";
        assert_eq!(
            status_line(&proxy, head, b"{").await,
            "HTTP/1.1 401 Unauthorized"
        );
    }

    #[tokio::test]
    async fn control_bodies_are_capped() {
        let (proxy, _dir) = control_proxy("right").await;
        let head = "POST /_retake/test/begin HTTP/1.1\r\nhost: x\r\n\
                    authorization: Bearer right\r\ncontent-type: application/json\r\n\
                    content-length: 1048577\r\n\r\n";
        assert_eq!(
            status_line(&proxy, head, b"{").await,
            "HTTP/1.1 413 Payload Too Large"
        );
        let head = "POST /_retake/test/begin HTTP/1.1\r\nhost: x\r\n\
                    authorization: Bearer right\r\ncontent-type: application/json\r\n\
                    transfer-encoding: chunked\r\n\r\n";
        let mut body = format!("{:x}\r\n", CONTROL_BODY_LIMIT + 1).into_bytes();
        body.extend(std::iter::repeat_n(b' ', CONTROL_BODY_LIMIT + 1));
        body.extend_from_slice(b"\r\n");
        assert_eq!(
            status_line(&proxy, head, &body).await,
            "HTTP/1.1 413 Payload Too Large"
        );
    }

    #[test]
    fn routes_provider_prefixes() {
        assert_eq!(
            route("/anthropic/v1/messages"),
            Some((Provider::Anthropic, "/v1/messages".to_owned()))
        );
        assert_eq!(
            route("/anthropic"),
            Some((Provider::Anthropic, "/".to_owned()))
        );
        assert_eq!(route("/v1/messages"), None);
        assert_eq!(
            route("/openai/v1/chat/completions"),
            Some((Provider::OpenAi, "/v1/chat/completions".to_owned()))
        );
        assert_eq!(route("/other/v1/messages"), None);
        assert_eq!(route("/_retake/hello"), None);
    }

    #[test]
    fn retake_error_body_is_anthropic_shaped() {
        let v: serde_json::Value =
            serde_json::from_slice(&error_body("retake_no_match", "nope")).unwrap();
        assert_eq!(v["type"], "error");
        assert_eq!(v["error"]["type"], "retake_no_match");
        assert_eq!(v["error"]["message"], "nope");
    }

    #[test]
    fn compressed_responses_are_decoded_or_not_recorded() {
        let mut h = axum::http::HeaderMap::new();
        assert_eq!(unrecordable_reason(&h), None);
        h.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
        h.insert("content-encoding", HeaderValue::from_static("deflate"));
        assert!(unrecordable_reason(&h).is_some());
        assert_eq!(decodable(&h), None);
        h.insert("content-encoding", HeaderValue::from_static("br"));
        assert_eq!(decodable(&h), Some(decompress::Encoding::Brotli));
    }

    #[test]
    fn several_encoding_lines_are_one_layered_list() {
        for (lines, joined) in [
            (&["gzip", "gzip"][..], "gzip, gzip"),
            (&["identity", "gzip"], "identity, gzip"),
            (&["br"], "br"),
        ] {
            let mut h = axum::http::HeaderMap::new();
            for line in lines {
                h.append(CONTENT_ENCODING, HeaderValue::from_static(line));
            }
            join_content_encoding(&mut h);
            assert_eq!(h.get_all(CONTENT_ENCODING).iter().count(), 1, "{lines:?}");
            assert_eq!(h[CONTENT_ENCODING], joined);
            if lines.len() > 1 {
                assert_eq!(decodable(&h), None, "{lines:?}");
                assert!(unrecordable_reason(&h).is_some(), "{lines:?}");
            }
        }
        let mut h = axum::http::HeaderMap::new();
        h.insert(
            CONTENT_ENCODING,
            HeaderValue::from_bytes(b"gz\xffip").unwrap(),
        );
        assert!(
            unrecordable_reason(&h).is_some(),
            "an unreadable value is not identity"
        );
    }

    #[test]
    fn recognises_event_streams() {
        let mut h = axum::http::HeaderMap::new();
        assert!(!is_event_stream(&h));
        for ct in ["text/event-stream", "Text/Event-Stream; charset=utf-8"] {
            h.insert(CONTENT_TYPE, HeaderValue::from_static(ct));
            assert!(is_event_stream(&h), "{ct}");
        }
        h.insert(CONTENT_TYPE, HeaderValue::from_static("text/event-streams"));
        assert!(!is_event_stream(&h));
    }
}
