//! The OpenAI-compatible proxy: /v1/chat/completions, /v1/completions,
//! /v1/embeddings and /v1/models.
//!
//! A request is authorized by its virtual key, routed by the "upstream/model"
//! name, admitted through the upstream's session slots (queued if all are busy),
//! forwarded unchanged apart from the model name (and `stream_options.include_usage`
//! for streams), and logged with its token usage. While a streaming request waits
//! for a slot, the client gets SSE comments with its place in the queue.

use std::convert::Infallible;
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::Json;
use axum::body::{Body, Bytes};
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use futures_util::StreamExt as _;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::sync::mpsc;
use tokio_stream::wrappers::ReceiverStream;
use tracing::warn;

use crate::api::AppState;
use crate::db::{self, NewLog, VirtualKey};
use crate::slots::{Entry, Lease, QueueError};

/// OpenAI-style error response.
pub fn oai_error(status: StatusCode, kind: &str, message: &str) -> Response {
    (
        status,
        Json(json!({ "error": { "message": message, "type": kind, "code": status.as_u16() } })),
    )
        .into_response()
}

pub fn hash_key(key: &str) -> String {
    Sha256::digest(key.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// The virtual key from `Authorization: Bearer …` (or `x-api-key`).
#[allow(clippy::result_large_err)] // the error is a ready-made response
pub async fn authenticate(st: &AppState, headers: &HeaderMap) -> Result<VirtualKey, Response> {
    let raw = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| {
            v.strip_prefix("Bearer ")
                .or_else(|| v.strip_prefix("bearer "))
        })
        .or_else(|| headers.get("x-api-key").and_then(|v| v.to_str().ok()))
        .map(str::trim)
        .filter(|k| !k.is_empty())
        .ok_or_else(|| {
            oai_error(
                StatusCode::UNAUTHORIZED,
                "invalid_request_error",
                "missing API key",
            )
        })?;
    let key = db::key_by_hash(&st.pool, &hash_key(raw))
        .await
        .map_err(|_| {
            oai_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "server_error",
                "database error",
            )
        })?
        .ok_or_else(|| {
            oai_error(
                StatusCode::UNAUTHORIZED,
                "invalid_request_error",
                "invalid API key",
            )
        })?;
    if !key.enabled {
        return Err(oai_error(
            StatusCode::FORBIDDEN,
            "permission_error",
            "this API key is disabled",
        ));
    }
    if key.expired(crate::now()) {
        return Err(oai_error(
            StatusCode::FORBIDDEN,
            "permission_error",
            "this API key has expired",
        ));
    }
    Ok(key)
}

/// Refuses a request when one of the key's limits is reached.
#[allow(clippy::result_large_err)]
async fn check_limits(st: &AppState, key: &VirtualKey) -> Result<(), Response> {
    let l = &key.limits;
    let limited = [
        l.hour_tokens,
        l.day_tokens,
        l.week_tokens,
        l.month_tokens,
        l.hour_requests,
        l.day_requests,
        l.week_requests,
        l.month_requests,
    ]
    .iter()
    .any(Option::is_some);
    if !limited {
        return Ok(());
    }
    let u = db::key_usage(&st.pool, key.id, crate::now_ms())
        .await
        .map_err(|_| {
            oai_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "server_error",
                "database error",
            )
        })?;
    let checks = [
        ("hour", "tokens", l.hour_tokens, u.hour.tokens),
        ("hour", "requests", l.hour_requests, u.hour.requests),
        ("day", "tokens", l.day_tokens, u.day.tokens),
        ("day", "requests", l.day_requests, u.day.requests),
        ("week", "tokens", l.week_tokens, u.week.tokens),
        ("week", "requests", l.week_requests, u.week.requests),
        ("30 days", "tokens", l.month_tokens, u.month.tokens),
        ("30 days", "requests", l.month_requests, u.month.requests),
    ];
    for (window, kind, limit, used) in checks {
        if let Some(limit) = limit
            && used >= limit
        {
            return Err(oai_error(
                StatusCode::TOO_MANY_REQUESTS,
                "rate_limit_error",
                &format!("usage limit reached for this key: {limit} {kind} per {window}"),
            ));
        }
    }
    Ok(())
}

/// GET /v1/models: the models this key may use, with context lengths.
pub async fn list_models(State(st): State<AppState>, headers: HeaderMap) -> Response {
    let key = match authenticate(&st, &headers).await {
        Ok(k) => k,
        Err(r) => return r,
    };
    let data: Vec<Value> = crate::models::all(&st.upstreams, &st.catalog)
        .into_iter()
        .filter(|m| key.allows(&m.id))
        .map(|m| {
            json!({
                "id": m.id,
                "object": "model",
                "owned_by": m.upstream,
                "context_length": m.context_length,
                "max_model_len": m.context_length,
            })
        })
        .collect();
    Json(json!({ "object": "list", "data": data })).into_response()
}

pub async fn chat_completions(state: State<AppState>, headers: HeaderMap, body: Bytes) -> Response {
    proxy(state, headers, body, "chat/completions").await
}

pub async fn completions(state: State<AppState>, headers: HeaderMap, body: Bytes) -> Response {
    proxy(state, headers, body, "completions").await
}

pub async fn embeddings(state: State<AppState>, headers: HeaderMap, body: Bytes) -> Response {
    proxy(state, headers, body, "embeddings").await
}

/// Everything known about one request, for its log row.
struct Ctx {
    log: NewLog,
    started: Instant,
    /// Full content, for keys that store prompts and responses.
    body: Option<db::Body>,
    max_bytes: usize,
}

impl Ctx {
    /// Adds the answer to the stored body (if this key stores bodies).
    fn answer(&mut self, c: &Collected) {
        if let Some(b) = &mut self.body {
            let (resp, cut1) = cap(&c.text, self.max_bytes);
            let (reason, cut2) = cap(&c.reasoning, self.max_bytes);
            b.response = Some(resp).filter(|s| !s.is_empty());
            b.reasoning = Some(reason).filter(|s| !s.is_empty());
            b.tool_calls = (!c.tool_calls.is_empty())
                .then(|| serde_json::to_string(&c.tool_calls).unwrap_or_default());
            b.truncated |= cut1 || cut2;
        }
    }

    fn finish(
        mut self,
        st: &AppState,
        status: u16,
        error: Option<String>,
        usage: (Option<i64>, Option<i64>),
    ) {
        self.log.status = i64::from(status);
        self.log.error = error.map(|e| e.chars().take(500).collect());
        self.log.latency_ms = Some(self.started.elapsed().as_millis() as i64);
        (self.log.prompt_tokens, self.log.completion_tokens) = usage;
        let pool = st.pool.clone();
        let key_id = self.log.key_id;
        tokio::spawn(async move {
            match db::insert_log(&pool, &self.log).await {
                Ok(id) => {
                    if let Some(body) = &self.body
                        && let Err(e) = db::insert_body(&pool, id, body).await
                    {
                        warn!("could not store the request body: {e}");
                    }
                }
                Err(e) => warn!("could not write the request log: {e}"),
            }
            if let Some(id) = key_id {
                let _ = db::touch_key(&pool, id, crate::now()).await;
            }
        });
    }
}

async fn proxy(
    State(st): State<AppState>,
    headers: HeaderMap,
    body: Bytes,
    endpoint: &'static str,
) -> Response {
    let started = Instant::now();
    let key = match authenticate(&st, &headers).await {
        Ok(k) => k,
        Err(r) => return r,
    };
    let mut req: Value = match serde_json::from_slice(&body) {
        Ok(v @ Value::Object(_)) => v,
        _ => {
            return oai_error(
                StatusCode::BAD_REQUEST,
                "invalid_request_error",
                "body must be a JSON object",
            );
        }
    };
    let full = req["model"].as_str().unwrap_or("").to_string();
    let (entry_up, model) = match resolve(&st, &full) {
        Some(x) => x,
        None => {
            return oai_error(
                StatusCode::NOT_FOUND,
                "invalid_request_error",
                &format!("unknown model {full:?}; use \"upstream/model\" as listed by /v1/models"),
            );
        }
    };
    let upstream = &entry_up.up;
    let qualified = format!("{}/{model}", upstream.name);
    if !key.allows(&qualified) {
        return oai_error(
            StatusCode::FORBIDDEN,
            "permission_error",
            &format!("this key may not use {qualified}"),
        );
    }
    if let Err(r) = check_limits(&st, &key).await {
        return r;
    }
    req["model"] = Value::String(model.clone());
    let stream = req["stream"].as_bool().unwrap_or(false) && endpoint != "embeddings";
    if stream {
        // usage in the final chunk, for the log and the key's limits
        req["stream_options"]["include_usage"] = json!(true);
    }
    let session_label = headers
        .get("x-session-id")
        .and_then(|v| v.to_str().ok())
        .map(|s| {
            s.chars()
                .filter(|c| c.is_ascii_graphic())
                .take(128)
                .collect::<String>()
        })
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "default".into());
    let session = format!("{}:{}", key.name, session_label);
    let ctx = Ctx {
        log: NewLog {
            key_id: Some(key.id),
            upstream: upstream.name.clone(),
            model: model.clone(),
            endpoint: endpoint.into(),
            stream,
            session: Some(session.clone()),
            end_user: req["user"].as_str().map(|u| u.chars().take(128).collect()),
            started_at: crate::now_ms(),
            ..Default::default()
        },
        started,
        body: None,
        max_bytes: st.cfg.body_max_bytes,
    };
    let mut ctx = ctx;
    if key.log_bodies {
        let pretty = serde_json::to_string_pretty(&req).unwrap_or_default();
        let (request, truncated) = cap(&pretty, st.cfg.body_max_bytes);
        ctx.body = Some(db::Body {
            request,
            truncated,
            ..Default::default()
        });
    }

    let slots = entry_up.slots.clone();
    let entry = match slots.enter(&session, Some(key.id)) {
        Ok(e) => e,
        Err(QueueError::Full | QueueError::Timeout) => {
            ctx.finish(&st, 429, Some("queue full".into()), (None, None));
            return oai_error(
                StatusCode::TOO_MANY_REQUESTS,
                "rate_limit_error",
                "the model is busy and the queue is full; try again later",
            );
        }
    };
    let upstream = upstream.clone();
    let body = serde_json::to_vec(&req).unwrap_or_default();
    let queue_timeout = Duration::from_secs(upstream.queue_timeout_secs);

    if stream {
        // answer at once with an event stream: queue notes first, then the upstream's stream
        let (tx, rx) = mpsc::channel::<Result<Bytes, Infallible>>(64);
        let st2 = st.clone();
        tokio::spawn(async move {
            let mut ctx = ctx;
            let lease = match entry {
                Entry::Ready(l) => l,
                Entry::Queued(ticket) => {
                    let waited = Instant::now();
                    let mut notes = tokio::time::interval(Duration::from_secs(5));
                    let pos = ticket.position();
                    let _ = tx
                        .send(Ok(Bytes::from(format!(": queued position={pos}\n\n"))))
                        .await;
                    let wait = ticket_wait(ticket, queue_timeout);
                    tokio::pin!(wait);
                    let lease = loop {
                        tokio::select! {
                            r = &mut wait => break r,
                            _ = notes.tick() => {
                                // keep the connection alive; clients ignore SSE comments
                                if tx.send(Ok(Bytes::from_static(b": waiting for a free slot\n\n"))).await.is_err() {
                                    break Err(QueueError::Timeout); // client gone
                                }
                            }
                        }
                    };
                    ctx.log.queued_ms = waited.elapsed().as_millis() as i64;
                    match lease {
                        Ok(l) => l,
                        Err(_) => {
                            let msg = "timed out waiting for a free slot";
                            let _ = tx.send(Ok(sse_error(msg))).await;
                            ctx.finish(&st2, 429, Some(msg.into()), (None, None));
                            return;
                        }
                    }
                }
            };
            stream_upstream(st2, upstream, endpoint, body, lease, ctx, tx).await;
        });
        return Response::builder()
            .status(StatusCode::OK)
            .header(header::CONTENT_TYPE, "text/event-stream")
            .header(header::CACHE_CONTROL, "no-cache")
            .header("x-accel-buffering", "no")
            .body(Body::from_stream(ReceiverStream::new(rx)))
            .unwrap_or_else(|_| {
                oai_error(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "server_error",
                    "response error",
                )
            });
    }

    // not streaming: wait, call, return the upstream's answer as is
    let lease = match entry {
        Entry::Ready(l) => l,
        Entry::Queued(ticket) => {
            let waited = Instant::now();
            let r = ticket_wait(ticket, queue_timeout).await;
            ctx.log.queued_ms = waited.elapsed().as_millis() as i64;
            match r {
                Ok(l) => l,
                Err(_) => {
                    ctx.finish(&st, 429, Some("queue timeout".into()), (None, None));
                    return oai_error(
                        StatusCode::TOO_MANY_REQUESTS,
                        "rate_limit_error",
                        "timed out waiting for a free slot",
                    );
                }
            }
        }
    };
    let resp = match send(&st, &upstream, endpoint, body).await {
        Ok(r) => r,
        Err(e) => {
            drop(lease);
            ctx.finish(&st, 502, Some(e.clone()), (None, None));
            return oai_error(StatusCode::BAD_GATEWAY, "upstream_error", &e);
        }
    };
    let status = resp.status();
    let ctype = resp.headers().get(header::CONTENT_TYPE).cloned();
    let bytes = match resp.bytes().await {
        Ok(b) => b,
        Err(_) => {
            drop(lease);
            ctx.finish(
                &st,
                502,
                Some("upstream response interrupted".into()),
                (None, None),
            );
            return oai_error(
                StatusCode::BAD_GATEWAY,
                "upstream_error",
                "upstream response interrupted",
            );
        }
    };
    drop(lease);
    let parsed: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    let usage = (
        parsed["usage"]["prompt_tokens"].as_i64(),
        parsed["usage"]["completion_tokens"].as_i64(),
    );
    let error = (!status.is_success()).then(|| error_text(&parsed, &bytes));
    if status.is_success() {
        ctx.answer(&Collected::from_response(&parsed));
    }
    ctx.finish(&st, status.as_u16(), error, usage);
    let mut out = Response::builder().status(status.as_u16());
    if let Some(ct) = ctype {
        out = out.header(header::CONTENT_TYPE, ct);
    }
    out.body(Body::from(bytes)).unwrap_or_else(|_| {
        oai_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "server_error",
            "response error",
        )
    })
}

async fn ticket_wait(ticket: crate::slots::Ticket, timeout: Duration) -> Result<Lease, QueueError> {
    ticket.wait(timeout).await
}

/// "local/model-a" -> (upstream, "model-a"); a bare name works when one upstream serves it.
fn resolve(st: &AppState, full: &str) -> Option<(Arc<crate::upstreams::Entry>, String)> {
    if let Some((up, model)) = full.split_once('/')
        && let Some(u) = st.upstreams.get(up)
        && !model.is_empty()
    {
        return Some((u, model.to_string()));
    }
    // a bare model name: the upstream that lists it
    let all = crate::models::all(&st.upstreams, &st.catalog);
    let mut hits = all.iter().filter(|m| m.model == full);
    match (hits.next(), hits.next()) {
        (Some(m), None) => st.upstreams.get(&m.upstream).map(|u| (u, full.to_string())),
        _ => None,
    }
}

async fn send(
    st: &AppState,
    upstream: &crate::config::Upstream,
    endpoint: &str,
    body: Vec<u8>,
) -> Result<reqwest::Response, String> {
    let mut req = st
        .http
        .post(format!(
            "{}/{endpoint}",
            upstream.base_url.trim_end_matches('/')
        ))
        .header(header::CONTENT_TYPE, "application/json")
        .timeout(Duration::from_secs(upstream.read_timeout_secs.max(30) * 4))
        .body(body);
    if let Some(k) = crate::models::api_key(upstream) {
        req = req.bearer_auth(k);
    }
    req.send().await.map_err(|e| {
        if e.is_timeout() {
            "upstream timeout".to_string()
        } else if e.is_connect() {
            "upstream unreachable".to_string()
        } else {
            "upstream request failed".to_string()
        }
    })
}

/// Streams the upstream's response to the client, reading usage on the way.
async fn stream_upstream(
    st: AppState,
    upstream: crate::config::Upstream,
    endpoint: &'static str,
    body: Vec<u8>,
    lease: Lease,
    ctx: Ctx,
    tx: mpsc::Sender<Result<Bytes, Infallible>>,
) {
    let resp = match send(&st, &upstream, endpoint, body).await {
        Ok(r) => r,
        Err(e) => {
            drop(lease);
            let _ = tx.send(Ok(sse_error(&e))).await;
            ctx.finish(&st, 502, Some(e), (None, None));
            return;
        }
    };
    let status = resp.status();
    if !status.is_success() {
        let bytes = resp.bytes().await.unwrap_or_default();
        drop(lease);
        let parsed: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
        let msg = error_text(&parsed, &bytes);
        let _ = tx.send(Ok(sse_error(&msg))).await;
        ctx.finish(&st, status.as_u16(), Some(msg), (None, None));
        return;
    }
    let read_timeout = Duration::from_secs(upstream.read_timeout_secs);
    let sent = Instant::now();
    let mut first: Option<Instant> = None;
    let mut last = sent;
    let mut body = resp.bytes_stream();
    let mut usage = UsageScanner::default();
    let mut collected = ctx.body.as_ref().map(|_| Collected::default());
    let mut error = None;
    loop {
        let next = match tokio::time::timeout(read_timeout, body.next()).await {
            Ok(n) => n,
            Err(_) => {
                error = Some("upstream stalled".to_string());
                break;
            }
        };
        match next {
            Some(Ok(chunk)) => {
                let now = Instant::now();
                if first.is_none() && usage.has_content(&chunk) {
                    first = Some(now);
                }
                last = now;
                usage.push(&chunk, collected.as_mut());
                if tx.send(Ok(chunk)).await.is_err() {
                    error = Some("client disconnected".into());
                    break; // dropping the upstream response cancels the generation
                }
            }
            Some(Err(_)) => {
                error = Some("upstream stream interrupted".into());
                let _ = tx.send(Ok(sse_error("upstream stream interrupted"))).await;
                break;
            }
            None => break,
        }
    }
    drop(body);
    drop(lease);
    let status = if error.as_deref().is_some_and(|e| e != "client disconnected") {
        502
    } else {
        200
    };
    let mut ctx = ctx;
    if let Some(c) = &collected {
        ctx.answer(c);
    }
    if let Some(f) = first {
        ctx.log.ttft_ms = Some(f.duration_since(sent).as_millis() as i64);
        ctx.log.gen_ms = Some(last.duration_since(f).as_millis() as i64);
    }
    ctx.finish(&st, status, error, usage.result());
}

fn sse_error(message: &str) -> Bytes {
    let body = json!({ "error": { "message": message, "type": "upstream_error" } });
    Bytes::from(format!("data: {body}\n\ndata: [DONE]\n\n"))
}

fn error_text(parsed: &Value, raw: &[u8]) -> String {
    parsed["error"]["message"]
        .as_str()
        .or_else(|| parsed["error"].as_str())
        .or_else(|| parsed["message"].as_str())
        .or_else(|| parsed["detail"].as_str())
        .map(String::from)
        .unwrap_or_else(|| String::from_utf8_lossy(raw).chars().take(300).collect())
}

/// Finds the `usage` object in an SSE stream (any chunk; the last one wins).
#[derive(Default)]
pub struct UsageScanner {
    buf: Vec<u8>,
    prompt: Option<i64>,
    completion: Option<i64>,
}

impl UsageScanner {
    /// Reads usage from complete lines; with `collect`, also gathers the answer.
    pub fn push(&mut self, chunk: &[u8], mut collect: Option<&mut Collected>) {
        self.buf.extend_from_slice(chunk);
        while let Some(pos) = self.buf.iter().position(|b| *b == b'\n') {
            let line: Vec<u8> = self.buf.drain(..=pos).collect();
            let Some(data) = line.strip_prefix(b"data:") else {
                continue;
            };
            if let Some(c) = collect.as_deref_mut()
                && let Ok(v) = serde_json::from_slice::<Value>(data.trim_ascii())
            {
                c.push_chunk(&v);
            }
            // cheap pre-check before parsing JSON
            if !data.windows(7).any(|w| w == b"\"usage\"") {
                continue;
            }
            if let Ok(v) = serde_json::from_slice::<Value>(data.trim_ascii())
                && let (Some(p), Some(c)) = (
                    v["usage"]["prompt_tokens"].as_i64(),
                    v["usage"]["completion_tokens"].as_i64(),
                )
            {
                self.prompt = Some(p);
                self.completion = Some(c);
            }
        }
    }

    pub fn result(&self) -> (Option<i64>, Option<i64>) {
        (self.prompt, self.completion)
    }
    /// Whether a chunk carries generated output (text, reasoning or a tool call), so the
    /// speed clock starts at the first token and not at an empty role-only chunk.
    pub fn has_content(&self, chunk: &[u8]) -> bool {
        if chunk.windows(12).any(|w| w == b"\"tool_calls\"") {
            return true;
        }
        let compact: Vec<u8> = chunk.iter().copied().filter(|b| *b != b' ').collect();
        [
            &b"\"content\":\""[..],
            b"\"reasoning_content\":\"",
            b"\"reasoning\":\"",
            b"\"text\":\"",
        ]
        .iter()
        .any(|pat| {
            compact
                .windows(pat.len())
                .enumerate()
                .any(|(i, w)| w == *pat && compact.get(i + pat.len()).is_some_and(|b| *b != b'"'))
        })
    }
}

/// The answer of a response: text, reasoning and tool calls (streamed or not).
#[derive(Debug, Default, Clone)]
pub struct Collected {
    pub text: String,
    pub reasoning: String,
    pub tool_calls: Vec<Value>,
}

impl Collected {
    /// One streamed chunk (chat `delta` or completions `text`).
    fn push_chunk(&mut self, v: &Value) {
        let Some(choice) = v["choices"].get(0) else {
            return;
        };
        let delta = &choice["delta"];
        if let Some(t) = delta["content"]
            .as_str()
            .or_else(|| choice["text"].as_str())
        {
            self.text.push_str(t);
        }
        if let Some(r) = delta["reasoning_content"]
            .as_str()
            .or_else(|| delta["reasoning"].as_str())
        {
            self.reasoning.push_str(r);
        }
        for (pos, tc) in delta["tool_calls"]
            .as_array()
            .into_iter()
            .flatten()
            .enumerate()
        {
            let i = tc["index"].as_u64().map_or(pos, |i| i as usize);
            while self.tool_calls.len() <= i {
                self.tool_calls.push(json!({ "name": "", "arguments": "" }));
            }
            let slot = &mut self.tool_calls[i];
            if let Some(n) = tc["function"]["name"].as_str().filter(|n| !n.is_empty()) {
                slot["name"] = json!(n);
            }
            if let Some(a) = tc["function"]["arguments"].as_str() {
                let joined = format!("{}{a}", slot["arguments"].as_str().unwrap_or(""));
                slot["arguments"] = json!(joined);
            }
        }
    }

    /// A non-streamed response body.
    fn from_response(v: &Value) -> Self {
        let choice = &v["choices"][0];
        let msg = &choice["message"];
        Collected {
            text: msg["content"].as_str().or_else(|| choice["text"].as_str()).unwrap_or("").to_string(),
            reasoning: msg["reasoning_content"].as_str().or_else(|| msg["reasoning"].as_str()).unwrap_or("").to_string(),
            tool_calls: msg["tool_calls"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|tc| json!({ "name": tc["function"]["name"], "arguments": tc["function"]["arguments"] }))
                .collect(),
        }
    }
}

/// Cuts text to at most `max` bytes (on a character boundary).
fn cap(text: &str, max: usize) -> (String, bool) {
    if text.len() <= max {
        return (text.to_string(), false);
    }
    let mut end = max;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    (text[..end].to_string(), true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scans_usage_from_split_stream() {
        let s = b"data: {\"choices\":[{\"delta\":{\"content\":\"hi\"}}],\"usage\":null}\n\ndata: {\"choices\":[],\"usage\":{\"prompt_tokens\":12,\"completion_tokens\":3}}\n\ndata: [DONE]\n\n";
        let mut u = UsageScanner::default();
        for piece in s.chunks(9) {
            u.push(piece, None);
        }
        assert_eq!(u.result(), (Some(12), Some(3)));
    }

    #[test]
    fn collects_streamed_answers() {
        let s = concat!(
            "data: {\"choices\":[{\"delta\":{\"reasoning_content\":\"think \"}}]}\n\n",
            "data: {\"choices\":[{\"delta\":{\"content\":\"Hel\"}}]}\n\n",
            "data: {\"choices\":[{\"delta\":{\"content\":\"lo\"}}]}\n\n",
            "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"function\":{\"name\":\"web_search\",\"arguments\":\"{\\\"q\\\":\"}}]}}]}\n\n",
            "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"function\":{\"arguments\":\"\\\"x\\\"}\"}}]}}]}\n\n",
            "data: [DONE]\n\n"
        );
        let mut u = UsageScanner::default();
        let mut c = Collected::default();
        for piece in s.as_bytes().chunks(11) {
            u.push(piece, Some(&mut c));
        }
        assert_eq!((c.text.as_str(), c.reasoning.as_str()), ("Hello", "think "));
        assert_eq!(c.tool_calls[0]["name"], "web_search");
        assert_eq!(c.tool_calls[0]["arguments"], "{\"q\":\"x\"}");
        assert_eq!(cap("çok uzun", 3), ("ço".to_string(), true)); // "ç" is 2 bytes
        assert_eq!(
            cap("çok", 1),
            (String::new(), true),
            "never splits a character"
        );
    }

    #[test]
    fn detects_first_content() {
        let u = UsageScanner::default();
        assert!(
            !u.has_content(br#"data: {"choices":[{"delta":{"role":"assistant","content":""}}]}"#)
        );
        assert!(u.has_content(br#"data: {"choices":[{"delta":{"content":"Hi"}}]}"#));
        assert!(u.has_content(br#"data: {"choices":[{"delta":{"reasoning_content": "hm"}}]}"#));
        assert!(u.has_content(br#"data: {"choices":[{"delta":{"tool_calls":[{"index":0}]}}]}"#));
        assert!(!u.has_content(b": queued position=1\n\n"));
    }

    #[test]
    fn key_hash_is_stable() {
        assert_eq!(hash_key("abc").len(), 64);
        assert_eq!(hash_key("abc"), hash_key("abc"));
    }
}
