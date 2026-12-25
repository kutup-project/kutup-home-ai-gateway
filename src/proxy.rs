//! The OpenAI- and Anthropic-compatible proxy: /v1/chat/completions, /v1/completions,
//! /v1/embeddings, /v1/messages, /v1/messages/count_tokens and /v1/models.
//!
//! A request is authorized by its virtual key (before its body is read), routed by the
//! "upstream/model" name, checked against the key's limits (which reserves its share, see
//! `limits`), admitted through the upstream's session slots (queued if all are busy),
//! forwarded unchanged apart from the model name (and `stream_options.include_usage`
//! for streams), and logged with its token usage. While a streaming request waits
//! for a slot, the client gets SSE comments with its place in the queue.
//!
//! Every admitted request ends in exactly one log row, also when its client goes away:
//! the row is written when the request's context is dropped. A request that ends without
//! a usage report from the upstream is charged an estimate (`limits::estimate_tokens`).

use std::convert::Infallible;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use axum::Json;
use axum::body::{Body, Bytes};
use axum::extract::rejection::BytesRejection;
use axum::extract::{FromRequestParts, Path as AxumPath, State};
use axum::http::request::Parts;
use axum::http::{HeaderMap, Method, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use futures_util::StreamExt as _;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::sync::mpsc;
use tokio_stream::wrappers::ReceiverStream;
use tracing::warn;

use crate::api::AppState;
use crate::db::{self, NewLog, VirtualKey};
use crate::limits::{Refused, Reservation, estimate_tokens};
use crate::slots::{Entry, Lease, Ticket};

/// Status logged for a request whose client went away before it got an answer.
const CLIENT_CLOSED: u16 = 499;
const CLIENT_GONE: &str = "client disconnected";
const CLIENT_STALLED: &str = "client stopped reading";
/// Longest line of an upstream event stream that is looked into (for usage and stored
/// answers); a longer line is passed on to the client but not read.
const MAX_SSE_LINE: usize = 1024 * 1024;
/// Tool calls of one answer that are kept for the stored body.
const MAX_TOOL_CALLS: usize = 128;
/// Bytes of an upstream error body that are read to find its message.
const MAX_ERROR_BODY: usize = 64 * 1024;
/// Largest `max_tokens` taken into a reservation.
const MAX_RESERVED_OUTPUT: i64 = 10_000_000;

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

/// Extractor: the virtual key of the request. It runs before the body is read, so a request
/// without a valid key is answered without buffering what it sends.
pub struct ApiKey(pub VirtualKey);

impl FromRequestParts<AppState> for ApiKey {
    type Rejection = Response;

    async fn from_request_parts(parts: &mut Parts, st: &AppState) -> Result<Self, Self::Rejection> {
        authenticate(st, &parts.headers).await.map(ApiKey)
    }
}

/// GET /v1/models: the models this key may use, with context lengths.
pub async fn list_models(State(st): State<AppState>, ApiKey(key): ApiKey) -> Response {
    let mut data: Vec<Value> = Vec::new();
    let upstreams = st.upstreams.list();
    let cat = st.catalog.read().unwrap().clone();
    for e in &upstreams {
        if e.up.kind.is_tool() {
            continue;
        }
        let Some(state) = cat.get(&e.up.name) else {
            continue;
        };
        if e.up.default_alias
            && let Some(primary) = state.models.first()
        {
            let alias_id = format!("{}/default", e.up.name);
            if key.allows(&alias_id) || key.allows(&primary.id) {
                data.push(json!({
                    "id": alias_id,
                    "object": "model",
                    "owned_by": e.up.name,
                    "context_length": primary.context_length,
                    "max_model_len": primary.context_length,
                    "target": primary.id,
                }));
            }
        }
        for m in &state.models {
            if key.allows(&m.id) {
                data.push(json!({
                    "id": m.id,
                    "object": "model",
                    "owned_by": m.upstream,
                    "context_length": m.context_length,
                    "max_model_len": m.context_length,
                }));
            }
        }
    }
    Json(json!({ "object": "list", "data": data })).into_response()
}

// The key is extracted before the body: an unauthenticated request never has its body read.

pub async fn chat_completions(
    st: State<AppState>,
    key: ApiKey,
    headers: HeaderMap,
    body: Result<Bytes, BytesRejection>,
) -> Response {
    proxy(st, key, headers, body, "chat/completions").await
}

pub async fn completions(
    st: State<AppState>,
    key: ApiKey,
    headers: HeaderMap,
    body: Result<Bytes, BytesRejection>,
) -> Response {
    proxy(st, key, headers, body, "completions").await
}

pub async fn embeddings(
    st: State<AppState>,
    key: ApiKey,
    headers: HeaderMap,
    body: Result<Bytes, BytesRejection>,
) -> Response {
    proxy(st, key, headers, body, "embeddings").await
}

pub async fn messages(
    st: State<AppState>,
    key: ApiKey,
    headers: HeaderMap,
    body: Result<Bytes, BytesRejection>,
) -> Response {
    proxy(st, key, headers, body, "messages").await
}

pub async fn messages_count_tokens(
    st: State<AppState>,
    key: ApiKey,
    headers: HeaderMap,
    body: Result<Bytes, BytesRejection>,
) -> Response {
    proxy(st, key, headers, body, "messages/count_tokens").await
}

pub async fn rerank(
    st: State<AppState>,
    key: ApiKey,
    headers: HeaderMap,
    body: Result<Bytes, BytesRejection>,
) -> Response {
    proxy(st, key, headers, body, "rerank").await
}

pub async fn audio_speech(
    st: State<AppState>,
    key: ApiKey,
    headers: HeaderMap,
    body: Result<Bytes, BytesRejection>,
) -> Response {
    proxy(st, key, headers, body, "audio/speech").await
}

pub async fn images_generations(
    st: State<AppState>,
    key: ApiKey,
    headers: HeaderMap,
    body: Result<Bytes, BytesRejection>,
) -> Response {
    proxy(st, key, headers, body, "images/generations").await
}

/// Multipart/form-data passthrough for OpenAI `/v1/audio/transcriptions` (STT).
pub async fn audio_transcriptions(
    State(st): State<AppState>,
    ApiKey(key): ApiKey,
    headers: HeaderMap,
    body: Result<Bytes, BytesRejection>,
) -> Response {
    let started = Instant::now();
    let body = match body {
        Ok(b) => b,
        Err(e) => return oai_error(e.status(), "invalid_request_error", &e.body_text()),
    };
    let ctype = match headers.get(header::CONTENT_TYPE).and_then(|v| v.to_str().ok()) {
        Some(v) if v.to_ascii_lowercase().starts_with("multipart/form-data") => v.to_string(),
        _ => {
            return oai_error(
                StatusCode::BAD_REQUEST,
                "invalid_request_error",
                "expected multipart/form-data",
            );
        }
    };
    let Some((raw_model, model_span)) = extract_multipart_model(&body) else {
        return oai_error(
            StatusCode::BAD_REQUEST,
            "invalid_request_error",
            "missing 'model' field in multipart form",
        );
    };
    let (entry_up, model, is_alias) = match resolve_async(&st, &raw_model).await {
        Some(x) => x,
        None => {
            return oai_error(
                StatusCode::NOT_FOUND,
                "invalid_request_error",
                &format!(
                    "unknown model {raw_model:?}; use \"upstream/model\" as listed by /v1/models"
                ),
            );
        }
    };
    let upstream = entry_up.up.clone();
    let qualified = format!("{}/{model}", upstream.name);
    if !key.allows(&qualified) && !(is_alias && key.allows(&raw_model)) {
        return oai_error(
            StatusCode::FORBIDDEN,
            "permission_error",
            &format!("this key may not use {qualified}"),
        );
    }
    // Rewrite only the `model` field value inside the multipart body (strip `upstream/`).
    let mut fwd = Vec::with_capacity(body.len());
    fwd.extend_from_slice(&body[..model_span.0]);
    fwd.extend_from_slice(model.as_bytes());
    fwd.extend_from_slice(&body[model_span.1..]);
    let fwd = Bytes::from(fwd);

    let session = headers
        .get("x-session-id")
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.chars().take(128).collect::<String>())
        .unwrap_or_else(|| format!("k{}-stt", key.id));

    let entry = match entry_up.slots.enter(&session, Some(key.id)) {
        Ok(e) => e,
        Err(_) => {
            return oai_error(
                StatusCode::TOO_MANY_REQUESTS,
                "rate_limit_error",
                "the model is busy and the queue is full; try again later",
            );
        }
    };
    let queue_timeout = Duration::from_secs(upstream.queue_timeout_secs);
    let lease = match entry {
        Entry::Ready(l) => l,
        Entry::Queued(ticket) => match ticket.wait(queue_timeout).await {
            Ok(l) => l,
            Err(_) => {
                return oai_error(
                    StatusCode::TOO_MANY_REQUESTS,
                    "rate_limit_error",
                    "timed out waiting for a free slot",
                );
            }
        },
    };
    let _awake = match entry_up.sleep.ensure_awake(&st.upstreams, &st.http, &upstream).await {
        Ok(g) => g,
        Err(e) => {
            drop(lease);
            return oai_error(StatusCode::BAD_GATEWAY, "upstream_error", &e);
        }
    };
    let url = format!("{}/audio/transcriptions", upstream.base_url.trim_end_matches('/'));
    let mut req = st
        .http
        .post(&url)
        .timeout(Duration::from_secs(upstream.read_timeout_secs))
        .header(header::CONTENT_TYPE, ctype)
        .body(fwd);
    if let Some(k) = crate::models::api_key(&upstream) {
        req = req.bearer_auth(k);
    }
    let resp = match req.send().await {
        Ok(r) => r,
        Err(e) => {
            drop(lease);
            return oai_error(StatusCode::BAD_GATEWAY, "upstream_error", &e.to_string());
        }
    };
    let status = resp.status();
    let resp_ct = resp.headers().get(header::CONTENT_TYPE).cloned();
    let bytes = match read_limited(resp, st.cfg.response_max_bytes).await {
        Ok(b) => b,
        Err(_) => {
            drop(lease);
            return oai_error(StatusCode::BAD_GATEWAY, "upstream_error", "upstream response error");
        }
    };
    drop(lease);
    let log = NewLog {
        key_id: Some(key.id),
        upstream: upstream.name.clone(),
        model,
        endpoint: "audio/transcriptions".into(),
        status: i64::from(status.as_u16()),
        latency_ms: Some(started.elapsed().as_millis() as i64),
        started_at: crate::now_ms(),
        counted: status.is_success(),
        ..Default::default()
    };
    let pool = st.pool.clone();
    tokio::spawn(async move {
        let _ = db::insert_log(&pool, &log).await;
    });
    let mut out = Response::builder().status(status.as_u16());
    if let Some(ct) = resp_ct {
        out = out.header(header::CONTENT_TYPE, ct);
    }
    out.body(Body::from(bytes)).unwrap_or_else(|_| {
        oai_error(StatusCode::INTERNAL_SERVER_ERROR, "server_error", "response error")
    })
}

/// Finds `name="model"` inside a raw multipart/form-data body and returns `(value, (start, end))`.
fn extract_multipart_model(body: &[u8]) -> Option<(String, (usize, usize))> {
    let needle = b"name=\"model\"";
    let pos = body.windows(needle.len()).position(|w| w == needle)?;
    let after = &body[pos + needle.len()..];
    let sep = after.windows(4).position(|w| w == b"\r\n\r\n")?;
    let val_start = pos + needle.len() + sep + 4;
    let rest = &body[val_start..];
    let val_end_rel = rest.windows(2).position(|w| w == b"\r\n")?;
    let val_end = val_start + val_end_rel;
    let s = std::str::from_utf8(&body[val_start..val_end]).ok()?.trim().to_string();
    if s.is_empty() { None } else { Some((s, (val_start, val_end))) }
}

fn is_anthropic(endpoint: &str) -> bool {
    endpoint == "messages" || endpoint == "messages/count_tokens"
}

fn no_completion(endpoint: &str) -> bool {
    matches!(
        endpoint,
        "embeddings"
            | "messages/count_tokens"
            | "rerank"
            | "audio/speech"
            | "audio/transcriptions"
            | "images/generations"
    )
}

/// How a request ended.
struct Outcome {
    status: u16,
    error: Option<String>,
    /// (prompt, completion) tokens as reported by the upstream.
    usage: (Option<i64>, Option<i64>),
    /// Bytes of answer text that reached the gateway (to estimate when there is no usage).
    out_bytes: usize,
}

impl Outcome {
    fn failed(status: u16, error: impl Into<String>) -> Self {
        Outcome {
            status,
            error: Some(error.into()),
            usage: (None, None),
            out_bytes: 0,
        }
    }
}

/// Everything known about one admitted request, for its log row. The row is written exactly
/// once: by [`Ctx::finish`], or when the context is dropped without it (the handler was
/// cancelled because the client went away).
struct Ctx {
    st: AppState,
    log: NewLog,
    started: Instant,
    /// Full content, for keys that store prompts and responses.
    body: Option<db::Body>,
    /// The request's share of its key's limits, given back when the row is written.
    reservation: Option<Reservation>,
    /// Estimated prompt tokens (from the size of the forwarded request).
    est_prompt: i64,
    /// The request was sent to the upstream (so it cost something there).
    forwarded: bool,
    done: bool,
}

impl Ctx {
    /// Adds the answer to the stored body (if this key stores bodies).
    fn answer(&mut self, c: &Collected) {
        let max = self.st.cfg.body_max_bytes;
        if let Some(b) = &mut self.body {
            let (resp, cut1) = cap(&c.text, max);
            let (reason, cut2) = cap(&c.reasoning, max);
            b.response = Some(resp).filter(|s| !s.is_empty());
            b.reasoning = Some(reason).filter(|s| !s.is_empty());
            b.tool_calls = (!c.tool_calls.is_empty())
                .then(|| serde_json::to_string(&c.tool_calls).unwrap_or_default());
            b.truncated |= cut1 || cut2 || c.truncated;
        }
    }

    fn finish(mut self, outcome: Outcome) {
        self.record(outcome);
    }

    fn record(&mut self, o: Outcome) {
        if std::mem::replace(&mut self.done, true) {
            return;
        }
        let mut log = std::mem::take(&mut self.log);
        log.status = i64::from(o.status);
        log.error = o.error.map(|e| e.chars().take(500).collect());
        log.latency_ms = Some(self.started.elapsed().as_millis() as i64);
        // What counts towards the key's limits: a request that was forwarded and did not fail
        // upstream. One the client abandoned after that counts too (the upstream worked on it).
        log.counted = self.forwarded && (o.status < 400 || o.status == CLIENT_CLOSED);
        let (mut prompt, mut completion) = o.usage;
        if log.counted {
            // no usage from the upstream (client gone before the last chunk, or an upstream
            // that does not send it): charge the estimate rather than nothing
            if prompt.is_none() {
                prompt = Some(self.est_prompt);
                log.usage_estimated = true;
            }
            if completion.is_none() && !no_completion(&log.endpoint) {
                completion = Some(estimate_tokens(o.out_bytes));
                log.usage_estimated = true;
            }
        }
        (log.prompt_tokens, log.completion_tokens) = (prompt, completion);
        let body = self.body.take();
        let reservation = self.reservation.take();
        let st = self.st.clone();
        // dropped outside a runtime only when the process is going down
        let Ok(rt) = tokio::runtime::Handle::try_current() else {
            return;
        };
        rt.spawn(async move {
            let write = async {
                match db::insert_log(&st.pool, &log).await {
                    Ok(id) => {
                        if let Some(body) = &body
                            && let Err(e) = db::insert_body(&st.pool, id, body).await
                        {
                            warn!("could not store the request body: {e}");
                        }
                    }
                    Err(e) => warn!("could not write the request log: {e}"),
                }
            };
            match reservation {
                Some(r) => st.ledger.settle(r, write).await,
                None => write.await,
            }
            if let Some(id) = log.key_id {
                let _ = db::touch_key(&st.pool, id, crate::now()).await;
            }
        });
    }
}

impl Drop for Ctx {
    fn drop(&mut self) {
        self.record(Outcome::failed(CLIENT_CLOSED, CLIENT_GONE));
    }
}

fn bad_request(message: &str) -> Response {
    oai_error(StatusCode::BAD_REQUEST, "invalid_request_error", message)
}

/// Asks the upstream for usage in the last chunk of a stream (for the log and the key's
/// limits), whatever the client put in `stream_options`.
fn include_usage(req: &mut Value) -> Result<(), &'static str> {
    let Some(obj) = req.as_object_mut() else {
        return Err("body must be a JSON object");
    };
    match obj.get_mut("stream_options") {
        Some(Value::Object(o)) => {
            o.insert("include_usage".into(), json!(true));
        }
        None | Some(Value::Null) => {
            obj.insert("stream_options".into(), json!({ "include_usage": true }));
        }
        Some(_) => return Err("stream_options must be an object"),
    }
    Ok(())
}

/// Sends a piece of the answer to the client; false when the client is gone or did not
/// take it within `timeout` (it stopped reading).
async fn send_client(
    tx: &mpsc::Sender<Result<Bytes, Infallible>>,
    bytes: Bytes,
    timeout: Duration,
) -> bool {
    matches!(
        tokio::time::timeout(timeout, tx.send(Ok(bytes))).await,
        Ok(Ok(()))
    )
}

enum WaitError {
    Timeout,
    ClientGone,
}

/// Waits in the queue for a streaming request, telling the client its place and keeping the
/// connection alive. When the client goes away the wait ends and the ticket is dropped, which
/// frees its place in the queue.
async fn wait_streaming(
    ticket: Ticket,
    queue_timeout: Duration,
    tx: &mpsc::Sender<Result<Bytes, Infallible>>,
    send_timeout: Duration,
) -> Result<Lease, WaitError> {
    let pos = ticket.position();
    if !send_client(tx, Bytes::from(format!(": queued position={pos}\n\n")), send_timeout).await {
        return Err(WaitError::ClientGone);
    }
    let every = Duration::from_secs(5);
    let mut notes = tokio::time::interval_at(tokio::time::Instant::now() + every, every);
    let wait = ticket.wait(queue_timeout);
    tokio::pin!(wait);
    loop {
        tokio::select! {
            r = &mut wait => return r.map_err(|_| WaitError::Timeout),
            _ = tx.closed() => return Err(WaitError::ClientGone),
            _ = notes.tick() => {
                // keep the connection alive; clients ignore SSE comments
                let note = Bytes::from_static(b": waiting for a free slot\n\n");
                if !send_client(tx, note, send_timeout).await {
                    return Err(WaitError::ClientGone);
                }
            }
        }
    }
}

async fn proxy(
    State(st): State<AppState>,
    ApiKey(key): ApiKey,
    headers: HeaderMap,
    body: Result<Bytes, BytesRejection>,
    endpoint: &'static str,
) -> Response {
    let started = Instant::now();
    let body = match body {
        Ok(b) => b,
        Err(e) => return oai_error(e.status(), "invalid_request_error", &e.body_text()),
    };
    let mut req: Value = match serde_json::from_slice(&body) {
        Ok(v @ Value::Object(_)) => v,
        _ => return bad_request("body must be a JSON object"),
    };
    drop(body);
    let full = req["model"].as_str().unwrap_or("").to_string();
    let (entry_up, model, is_alias) = match resolve_async(&st, &full).await {
        Some(x) => x,
        None => {
            return oai_error(
                StatusCode::NOT_FOUND,
                "invalid_request_error",
                &format!("unknown model {full:?}; use \"upstream/model\" as listed by /v1/models"),
            );
        }
    };
    let upstream = entry_up.up.clone();
    let qualified = format!("{}/{model}", upstream.name);
    if !key.allows(&qualified) && !(is_alias && key.allows(&full)) {
        return oai_error(
            StatusCode::FORBIDDEN,
            "permission_error",
            &format!("this key may not use {qualified}"),
        );
    }
    req["model"] = Value::String(model.clone());
    if endpoint == "chat/completions" {
        normalize_reasoning(&mut req, &upstream, &model);
    }
    let stream = req["stream"].as_bool().unwrap_or(false) && !no_completion(endpoint);
    if stream && !is_anthropic(endpoint)
        && let Err(e) = include_usage(&mut req)
    {
        return bad_request(e);
    }
    let extra_headers: Vec<(String, String)> = if is_anthropic(endpoint) {
        ["anthropic-version", "anthropic-beta"]
            .into_iter()
            .filter_map(|name| {
                headers
                    .get(name)
                    .and_then(|v| v.to_str().ok())
                    .map(|v| (name.to_string(), v.to_string()))
            })
            .collect()
    } else {
        Vec::new()
    };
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
    let body = serde_json::to_vec(&req).unwrap_or_default();

    // limits: admitted and reserved in one step, so parallel requests cannot all pass
    let est_prompt = estimate_tokens(body.len());
    let max_output = req
        .get("max_completion_tokens")
        .or_else(|| req.get("max_tokens"))
        .and_then(Value::as_i64)
        .unwrap_or(0)
        .clamp(0, MAX_RESERVED_OUTPUT);
    let reservation = match st
        .ledger
        .admit(&st.pool, &key, est_prompt + max_output, crate::now_ms())
        .await
    {
        Ok(r) => r,
        Err(Refused::Limit {
            limit,
            kind,
            window,
        }) => {
            return oai_error(
                StatusCode::TOO_MANY_REQUESTS,
                "rate_limit_error",
                &format!("usage limit reached for this key: {limit} {kind} per {window}"),
            );
        }
        Err(Refused::Database(e)) => {
            warn!("could not read the key's usage: {e}");
            return oai_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "server_error",
                "database error",
            );
        }
    };
    // from here on the request is logged, however it ends
    let mut ctx = Ctx {
        st: st.clone(),
        log: NewLog {
            key_id: Some(key.id),
            upstream: upstream.name.clone(),
            model: model.clone(),
            endpoint: endpoint.into(),
            stream,
            session: Some(session.clone()),
            end_user: req["user"]
                .as_str()
                .or_else(|| req["metadata"]["user_id"].as_str())
                .map(|u| u.chars().take(128).collect()),
            started_at: crate::now_ms(),
            ..Default::default()
        },
        started,
        body: None,
        reservation: Some(reservation),
        est_prompt,
        forwarded: false,
        done: false,
    };
    if key.log_bodies {
        let pretty = serde_json::to_string_pretty(&req).unwrap_or_default();
        let (request, truncated) = cap(&pretty, st.cfg.body_max_bytes);
        ctx.body = Some(db::Body {
            request,
            truncated,
            ..Default::default()
        });
    }
    drop(req);

    let entry = match entry_up.slots.enter(&session, Some(key.id)) {
        Ok(e) => e,
        Err(_) => {
            ctx.finish(Outcome::failed(429, "queue full"));
            return oai_error(
                StatusCode::TOO_MANY_REQUESTS,
                "rate_limit_error",
                "the model is busy and the queue is full; try again later",
            );
        }
    };
    let queue_timeout = Duration::from_secs(upstream.queue_timeout_secs);
    let send_timeout = Duration::from_secs(st.cfg.client_write_timeout_secs);

    if stream {
        // answer at once with an event stream: queue notes first, then the upstream's stream
        let (tx, rx) = mpsc::channel::<Result<Bytes, Infallible>>(64);
        tokio::spawn(async move {
            let mut ctx = ctx;
            let lease = match entry {
                Entry::Ready(l) => l,
                Entry::Queued(ticket) => {
                    let waited = Instant::now();
                    let r = wait_streaming(ticket, queue_timeout, &tx, send_timeout).await;
                    ctx.log.queued_ms = waited.elapsed().as_millis() as i64;
                    match r {
                        Ok(l) => l,
                        Err(WaitError::Timeout) => {
                            let msg = "timed out waiting for a free slot";
                            let _ = send_client(&tx, sse_error(endpoint, msg), send_timeout).await;
                            ctx.finish(Outcome::failed(429, msg));
                            return;
                        }
                        Err(WaitError::ClientGone) => {
                            ctx.finish(Outcome::failed(CLIENT_CLOSED, "client disconnected while queued"));
                            return;
                        }
                    }
                }
            };
            let _awake = match entry_up.sleep.ensure_awake(&ctx.st.upstreams, &ctx.st.http, &upstream).await {
                Ok(g) => g,
                Err(e) => {
                    drop(lease);
                    let _ = send_client(&tx, sse_error(endpoint, &e), send_timeout).await;
                    ctx.finish(Outcome::failed(502, e));
                    return;
                }
            };
            stream_upstream(upstream, endpoint, extra_headers, body, lease, ctx, tx, send_timeout).await;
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

    // Not streaming: wait, call, return the upstream's answer as is. When the client goes
    // away this future is dropped: the ticket leaves the queue, the lease ends, the upstream
    // request is cancelled and `ctx` writes the log row.
    let lease = match entry {
        Entry::Ready(l) => l,
        Entry::Queued(ticket) => {
            let waited = Instant::now();
            let r = ticket.wait(queue_timeout).await;
            ctx.log.queued_ms = waited.elapsed().as_millis() as i64;
            match r {
                Ok(l) => l,
                Err(_) => {
                    ctx.finish(Outcome::failed(429, "queue timeout"));
                    return oai_error(
                        StatusCode::TOO_MANY_REQUESTS,
                        "rate_limit_error",
                        "timed out waiting for a free slot",
                    );
                }
            }
        }
    };
    let _awake = match entry_up.sleep.ensure_awake(&st.upstreams, &st.http, &upstream).await {
        Ok(g) => g,
        Err(e) => {
            drop(lease);
            ctx.finish(Outcome::failed(502, e.clone()));
            return oai_error(StatusCode::BAD_GATEWAY, "upstream_error", &e);
        }
    };
    ctx.forwarded = true;
    let resp = match send(&st, &upstream, endpoint, &extra_headers, body).await {
        Ok(r) => r,
        Err(e) => {
            drop(lease);
            ctx.finish(Outcome::failed(502, e.clone()));
            return oai_error(StatusCode::BAD_GATEWAY, "upstream_error", &e);
        }
    };
    let status = resp.status();
    let ctype = resp.headers().get(header::CONTENT_TYPE).cloned();
    let bytes = match read_limited(resp, st.cfg.response_max_bytes).await {
        Ok(b) => b,
        Err(e) => {
            drop(lease);
            let msg = match e {
                BodyError::TooLarge => "upstream response too large",
                BodyError::Interrupted => "upstream response interrupted",
            };
            ctx.finish(Outcome::failed(502, msg));
            return oai_error(StatusCode::BAD_GATEWAY, "upstream_error", msg);
        }
    };
    drop(lease);
    let parsed: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    let usage = (
        parsed["usage"]["prompt_tokens"]
            .as_i64()
            .or_else(|| parsed["usage"]["input_tokens"].as_i64())
            .or_else(|| parsed["input_tokens"].as_i64()),
        parsed["usage"]["completion_tokens"]
            .as_i64()
            .or_else(|| parsed["usage"]["output_tokens"].as_i64()),
    );
    let error = (!status.is_success()).then(|| error_text(&parsed, &bytes));
    let mut out_bytes = 0;
    if status.is_success() {
        let answer = Collected::from_response(&parsed);
        out_bytes = answer.bytes();
        ctx.answer(&answer);
    }
    ctx.finish(Outcome {
        status: status.as_u16(),
        error,
        usage,
        out_bytes,
    });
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

enum BodyError {
    TooLarge,
    Interrupted,
}

/// Reads an upstream response body of at most `max` bytes.
async fn read_limited(resp: reqwest::Response, max: usize) -> Result<Bytes, BodyError> {
    if resp.content_length().is_some_and(|n| n > max as u64) {
        return Err(BodyError::TooLarge);
    }
    let mut stream = resp.bytes_stream();
    let mut buf: Vec<u8> = Vec::new();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|_| BodyError::Interrupted)?;
        if buf.len() + chunk.len() > max {
            return Err(BodyError::TooLarge);
        }
        buf.extend_from_slice(&chunk);
    }
    Ok(buf.into())
}

/// "local/model-a" -> (upstream, "model-a", is_alias); "<upstream>/default" resolves to the
/// upstream's currently discovered primary model; a bare name works when one upstream serves it.
fn resolve(st: &AppState, full: &str) -> Option<(Arc<crate::upstreams::Entry>, String, bool)> {
    if let Some((up, model)) = full.split_once('/')
        && let Some(u) = st.upstreams.get(up)
        && !u.up.kind.is_tool()
        && !model.is_empty()
    {
        if model == "default" {
            let primary = crate::models::primary_model(&st.catalog, up)?;
            return Some((u, primary.model, true));
        }
        return Some((u, model.to_string(), false));
    }
    // a bare model name: the upstream that lists it (OpenAI upstreams only)
    let all = crate::models::all(&st.upstreams, &st.catalog);
    let mut hits = all.iter().filter(|m| {
        m.model == full
            && st
                .upstreams
                .get(&m.upstream)
                .is_some_and(|u| !u.up.kind.is_tool())
    });
    match (hits.next(), hits.next()) {
        (Some(m), None) => st
            .upstreams
            .get(&m.upstream)
            .map(|u| (u, full.to_string(), false)),
        _ => None,
    }
}

/// Like [`resolve`], but triggers an immediate upstream model refresh if `<upstream>/default`
/// has not been discovered yet.
async fn resolve_async(
    st: &AppState,
    full: &str,
) -> Option<(Arc<crate::upstreams::Entry>, String, bool)> {
    if let Some(hit) = resolve(st, full) {
        return Some(hit);
    }
    if let Some((up, "default")) = full.split_once('/')
        && let Some(u) = st.upstreams.get(up)
    {
        crate::models::refresh_upstream(&st.http, &st.catalog, &u.up).await;
        return resolve(st, full);
    }
    None
}

/// Translates OpenAI-style `reasoning_effort` and `chat_template_kwargs` into each model
/// family's native template arguments, and applies `upstream.default_reasoning_effort` when
/// omitted so models like Muse-Glimmer don't fall back to `xhigh` on every short chat.
fn normalize_reasoning(req: &mut Value, upstream: &crate::config::Upstream, model: &str) {
    let Some(obj) = req.as_object_mut() else {
        return;
    };
    let lower = model.to_ascii_lowercase();
    let is_muse = lower.contains("muse-glimmer") || lower.contains("muse_glimmer");
    let is_qwen = lower.contains("qwen") || lower.contains("daisyrose");

    if is_muse {
        let top_effort = obj
            .remove("reasoning_effort")
            .and_then(|v| v.as_str().map(str::to_ascii_lowercase));
        let existing_effort = obj
            .get("chat_template_kwargs")
            .and_then(|v| v.get("reasoning_effort"))
            .and_then(Value::as_str)
            .map(str::to_ascii_lowercase);
        let enable_thinking_false = obj
            .get("chat_template_kwargs")
            .and_then(|v| v.get("enable_thinking"))
            .and_then(Value::as_bool)
            == Some(false);

        let chosen = existing_effort
            .as_deref()
            .and_then(map_muse_effort)
            .or_else(|| top_effort.as_deref().and_then(map_muse_effort))
            .or_else(|| if enable_thinking_false { Some("low") } else { None })
            .or_else(|| {
                upstream
                    .default_reasoning_effort
                    .as_deref()
                    .and_then(map_muse_effort)
            });

        if let Some(effort) = chosen {
            let kwargs = obj
                .entry("chat_template_kwargs")
                .or_insert_with(|| json!({}));
            if let Some(kobj) = kwargs.as_object_mut() {
                kobj.insert("reasoning_effort".into(), json!(effort));
            }
        }
    } else if is_qwen {
        if let Some(top_effort) = obj
            .remove("reasoning_effort")
            .and_then(|v| v.as_str().map(str::to_ascii_lowercase))
        {
            let has_explicit = obj
                .get("chat_template_kwargs")
                .and_then(|v| v.get("enable_thinking"))
                .is_some();
            if !has_explicit {
                let enable = !matches!(top_effort.as_str(), "none" | "off" | "disabled");
                let kwargs = obj
                    .entry("chat_template_kwargs")
                    .or_insert_with(|| json!({}));
                if let Some(kobj) = kwargs.as_object_mut() {
                    kobj.insert("enable_thinking".into(), json!(enable));
                }
            }
        }
    }
}

fn map_muse_effort(raw: &str) -> Option<&'static str> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "none" | "off" | "minimal" | "low" => Some("low"),
        "medium" | "med" => Some("medium"),
        "high" => Some("high"),
        "xhigh" | "max" => Some("xhigh"),
        _ => None,
    }
}

async fn send(
    st: &AppState,
    upstream: &crate::config::Upstream,
    endpoint: &str,
    extra_headers: &[(String, String)],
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
    for (k, v) in extra_headers {
        req = req.header(k, v);
    }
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

/// Streams the upstream's response to the client, reading usage on the way. Ends as soon as
/// the client is gone or stops reading, which frees the slot's request and the upstream
/// connection (and with it the generation).
async fn stream_upstream(
    upstream: crate::config::Upstream,
    endpoint: &'static str,
    extra_headers: Vec<(String, String)>,
    body: Vec<u8>,
    lease: Lease,
    mut ctx: Ctx,
    tx: mpsc::Sender<Result<Bytes, Infallible>>,
    send_timeout: Duration,
) {
    let st = ctx.st.clone();
    ctx.forwarded = true;
    let resp = tokio::select! {
        r = send(&st, &upstream, endpoint, &extra_headers, body) => r,
        _ = tx.closed() => {
            drop(lease);
            ctx.finish(Outcome::failed(200, CLIENT_GONE));
            return;
        }
    };
    let resp = match resp {
        Ok(r) => r,
        Err(e) => {
            drop(lease);
            let _ = send_client(&tx, sse_error(endpoint, &e), send_timeout).await;
            ctx.finish(Outcome::failed(502, e));
            return;
        }
    };
    let status = resp.status();
    if !status.is_success() {
        let bytes = read_limited(resp, MAX_ERROR_BODY).await.unwrap_or_default();
        drop(lease);
        let parsed: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
        let msg = error_text(&parsed, &bytes);
        let _ = send_client(&tx, sse_error(endpoint, &msg), send_timeout).await;
        ctx.finish(Outcome::failed(status.as_u16(), msg));
        return;
    }
    let read_timeout = Duration::from_secs(upstream.read_timeout_secs);
    let sent = Instant::now();
    let mut first: Option<Instant> = None;
    let mut last = sent;
    let mut body = resp.bytes_stream();
    let mut usage = UsageScanner::default();
    let mut collected = ctx
        .body
        .as_ref()
        .map(|_| Collected::with_limit(st.cfg.body_max_bytes));
    // an error of the upstream (502) or of the client (the answer so far is charged)
    let mut upstream_error = None;
    let mut client_error = None;
    loop {
        let next = tokio::select! {
            biased;
            _ = tx.closed() => {
                client_error = Some(CLIENT_GONE);
                break;
            }
            n = tokio::time::timeout(read_timeout, body.next()) => n,
        };
        match next {
            Err(_) => {
                upstream_error = Some("upstream stalled");
                break;
            }
            Ok(Some(Ok(chunk))) => {
                let now = Instant::now();
                if first.is_none() && usage.has_content(&chunk) {
                    first = Some(now);
                }
                last = now;
                usage.push(&chunk, collected.as_mut());
                if !send_client(&tx, chunk, send_timeout).await {
                    // dropping the upstream response cancels the generation
                    client_error = Some(if tx.is_closed() { CLIENT_GONE } else { CLIENT_STALLED });
                    break;
                }
            }
            Ok(Some(Err(_))) => {
                upstream_error = Some("upstream stream interrupted");
                let _ = send_client(&tx, sse_error(endpoint, "upstream stream interrupted"), send_timeout).await;
                break;
            }
            Ok(None) => break,
        }
    }
    drop(body);
    drop(lease);
    drop(tx);
    if let Some(c) = &collected {
        ctx.answer(c);
    }
    if let Some(f) = first {
        ctx.log.ttft_ms = Some(f.duration_since(sent).as_millis() as i64);
        ctx.log.gen_ms = Some(last.duration_since(f).as_millis() as i64);
    }
    ctx.finish(Outcome {
        status: if upstream_error.is_some() { 502 } else { 200 },
        error: upstream_error.or(client_error).map(String::from),
        usage: usage.result(),
        out_bytes: usage.out_bytes(),
    });
}

fn sse_error(endpoint: &str, message: &str) -> Bytes {
    if is_anthropic(endpoint) {
        let body = json!({ "type": "error", "error": { "type": "api_error", "message": message } });
        return Bytes::from(format!("event: error\ndata: {body}\n\n"));
    }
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

/// Reads an upstream event stream as it passes: the `usage` object (any chunk; the last one
/// wins) and how much answer text went by.
#[derive(Default)]
pub struct UsageScanner {
    /// The line being received; at most [`MAX_SSE_LINE`] bytes.
    buf: Vec<u8>,
    /// Inside a line that was too long to look into.
    skipping: bool,
    prompt: Option<i64>,
    completion: Option<i64>,
    out_bytes: usize,
}

impl UsageScanner {
    /// Reads complete lines; with `collect`, also gathers the answer.
    pub fn push(&mut self, chunk: &[u8], mut collect: Option<&mut Collected>) {
        for piece in chunk.split_inclusive(|b| *b == b'\n') {
            let complete = piece.ends_with(b"\n");
            if self.skipping {
                self.skipping = !complete;
                continue;
            }
            if self.buf.len() + piece.len() > MAX_SSE_LINE {
                self.buf.clear();
                self.skipping = !complete;
                continue;
            }
            self.buf.extend_from_slice(piece);
            if complete {
                let line = std::mem::take(&mut self.buf);
                self.line(&line, collect.as_deref_mut());
                self.buf = line;
                self.buf.clear();
            }
        }
    }

    fn line(&mut self, line: &[u8], collect: Option<&mut Collected>) {
        let Some(data) = line.strip_prefix(b"data:") else {
            return;
        };
        let Ok(v) = serde_json::from_slice::<Value>(data.trim_ascii()) else {
            return; // "[DONE]" and anything that is not a chunk
        };
        self.out_bytes += chunk_output_bytes(&v);
        if let Some(c) = collect {
            c.push_chunk(&v);
        }
        if let (Some(p), Some(c)) = (
            v["usage"]["prompt_tokens"].as_i64(),
            v["usage"]["completion_tokens"].as_i64(),
        ) {
            self.prompt = Some(p);
            self.completion = Some(c);
        } else {
            // Anthropic SSE: message_start carries message.usage.input_tokens;
            // message_delta carries usage.output_tokens (and optionally input_tokens).
            if let Some(p) = v["message"]["usage"]["input_tokens"]
                .as_i64()
                .or_else(|| v["usage"]["input_tokens"].as_i64())
            {
                self.prompt = Some(p);
            }
            if let Some(c) = v["usage"]["output_tokens"]
                .as_i64()
                .or_else(|| v["message"]["usage"]["output_tokens"].as_i64())
            {
                self.completion = Some(c);
            }
        }
    }

    pub fn result(&self) -> (Option<i64>, Option<i64>) {
        (self.prompt, self.completion)
    }

    /// Bytes of answer text (content, reasoning, tool calls) in the chunks so far.
    pub fn out_bytes(&self) -> usize {
        self.out_bytes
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
            b"\"thinking\":\"",
            b"\"partial_json\":\"",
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

/// Bytes of generated text in one streamed chunk (all choices).
fn chunk_output_bytes(v: &Value) -> usize {
    let len = |v: &Value| v.as_str().map_or(0, str::len);
    if let Some(choices) = v["choices"].as_array() {
        return choices
            .iter()
            .map(|choice| {
                let delta = &choice["delta"];
                let tools: usize = delta["tool_calls"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(|tc| len(&tc["function"]["name"]) + len(&tc["function"]["arguments"]))
                    .sum();
                len(&delta["content"])
                    + len(&choice["text"])
                    + len(&delta["reasoning_content"])
                    + len(&delta["reasoning"])
                    + tools
            })
            .sum();
    }
    // Anthropic SSE delta (content_block_delta)
    let delta = &v["delta"];
    len(&delta["text"]) + len(&delta["thinking"]) + len(&delta["partial_json"])
}

#[derive(Debug, Default, Clone, PartialEq, Eq, serde::Serialize)]
pub struct ToolCall {
    pub name: String,
    pub arguments: String,
}

/// The answer of a response: text, reasoning and tool calls (streamed or not), for the
/// stored body. What an upstream streams is kept up to a limit only.
#[derive(Debug, Clone)]
pub struct Collected {
    pub text: String,
    pub reasoning: String,
    pub tool_calls: Vec<ToolCall>,
    /// Most bytes kept of the text, of the reasoning, and of all tool call arguments together.
    limit: usize,
    tool_bytes: usize,
    /// Something was left out because of the limit.
    pub truncated: bool,
}

impl Default for Collected {
    fn default() -> Self {
        Self::with_limit(usize::MAX)
    }
}

impl Collected {
    pub fn with_limit(limit: usize) -> Self {
        Collected {
            text: String::new(),
            reasoning: String::new(),
            tool_calls: Vec::new(),
            limit,
            tool_bytes: 0,
            truncated: false,
        }
    }

    /// Bytes of answer text in it.
    fn bytes(&self) -> usize {
        self.text.len()
            + self.reasoning.len()
            + self
                .tool_calls
                .iter()
                .map(|t| t.name.len() + t.arguments.len())
                .sum::<usize>()
    }

    /// One streamed chunk (OpenAI chat/completions or Anthropic SSE events).
    fn push_chunk(&mut self, v: &Value) {
        let Some(choice) = v["choices"].get(0) else {
            // Anthropic SSE events
            match v["type"].as_str() {
                Some("content_block_start") => {
                    let cb = &v["content_block"];
                    if cb["type"].as_str() == Some("tool_use")
                        && self.tool_calls.len() < MAX_TOOL_CALLS
                    {
                        let name = cb["name"].as_str().unwrap_or("");
                        self.tool_calls.push(ToolCall {
                            name: cap(name, 256).0,
                            arguments: String::new(),
                        });
                    }
                }
                Some("content_block_delta") => {
                    let delta = &v["delta"];
                    if let Some(t) = delta["text"].as_str() {
                        self.truncated |= append(&mut self.text, t, self.limit);
                    }
                    if let Some(r) = delta["thinking"].as_str() {
                        self.truncated |= append(&mut self.reasoning, r, self.limit);
                    }
                    if let Some(a) = delta["partial_json"].as_str()
                        && let Some(slot) = self.tool_calls.last_mut()
                    {
                        let room = self.limit.saturating_sub(self.tool_bytes);
                        let (part, cut) = cap(a, room);
                        self.tool_bytes += part.len();
                        slot.arguments.push_str(&part);
                        self.truncated |= cut;
                    }
                }
                _ => {}
            }
            return;
        };
        let delta = &choice["delta"];
        if let Some(t) = delta["content"]
            .as_str()
            .or_else(|| choice["text"].as_str())
        {
            self.truncated |= append(&mut self.text, t, self.limit);
        }
        if let Some(r) = delta["reasoning_content"]
            .as_str()
            .or_else(|| delta["reasoning"].as_str())
        {
            self.truncated |= append(&mut self.reasoning, r, self.limit);
        }
        for (pos, tc) in delta["tool_calls"]
            .as_array()
            .into_iter()
            .flatten()
            .enumerate()
        {
            // the index comes from the upstream: never grow further than a sane answer has
            let i = tc["index"]
                .as_u64()
                .map_or(pos, |i| usize::try_from(i).unwrap_or(usize::MAX));
            if i >= MAX_TOOL_CALLS {
                self.truncated = true;
                continue;
            }
            if self.tool_calls.len() <= i {
                self.tool_calls.resize_with(i + 1, ToolCall::default);
            }
            let slot = &mut self.tool_calls[i];
            if let Some(n) = tc["function"]["name"].as_str().filter(|n| !n.is_empty()) {
                slot.name = cap(n, 256).0;
            }
            if let Some(a) = tc["function"]["arguments"].as_str() {
                let room = self.limit.saturating_sub(self.tool_bytes);
                let (part, cut) = cap(a, room);
                self.tool_bytes += part.len();
                slot.arguments.push_str(&part);
                self.truncated |= cut;
            }
        }
    }

    /// A non-streamed response body (OpenAI or Anthropic Messages).
    fn from_response(v: &Value) -> Self {
        if v["choices"].is_null()
            && let Some(blocks) = v["content"].as_array()
        {
            let mut out = Collected::default();
            for b in blocks {
                match b["type"].as_str() {
                    Some("text") => {
                        if let Some(t) = b["text"].as_str() {
                            out.text.push_str(t);
                        }
                    }
                    Some("thinking") => {
                        if let Some(r) = b["thinking"].as_str() {
                            out.reasoning.push_str(r);
                        }
                    }
                    Some("tool_use") if out.tool_calls.len() < MAX_TOOL_CALLS => {
                        out.tool_calls.push(ToolCall {
                            name: b["name"].as_str().unwrap_or("").to_string(),
                            arguments: serde_json::to_string(&b["input"]).unwrap_or_default(),
                        });
                    }
                    _ => {}
                }
            }
            return out;
        }
        let choice = &v["choices"][0];
        let msg = &choice["message"];
        let text = |v: &Value| match v {
            Value::String(s) => s.clone(),
            Value::Null => String::new(),
            other => other.to_string(),
        };
        Collected {
            text: msg["content"].as_str().or_else(|| choice["text"].as_str()).unwrap_or("").to_string(),
            reasoning: msg["reasoning_content"].as_str().or_else(|| msg["reasoning"].as_str()).unwrap_or("").to_string(),
            tool_calls: msg["tool_calls"]
                .as_array()
                .into_iter()
                .flatten()
                .take(MAX_TOOL_CALLS)
                .map(|tc| ToolCall { name: text(&tc["function"]["name"]), arguments: text(&tc["function"]["arguments"]) })
                .collect(),
            ..Collected::default()
        }
    }
}

/// Appends as much of `s` as fits under `limit` bytes; true when something was left out.
fn append(dst: &mut String, s: &str, limit: usize) -> bool {
    let room = limit.saturating_sub(dst.len());
    if s.len() <= room {
        dst.push_str(s);
        return false;
    }
    dst.push_str(&cap(s, room).0);
    true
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

// --- tool upstreams: /crawl/* (kutup-home-crawl) and /sandbox/* (kutup-sandbox) ---

static TOOL_SEQ: AtomicU64 = AtomicU64::new(1);

fn crawl_capability(method: &Method, path: &str) -> Option<(&'static str, bool)> {
    let p = path.trim_start_matches('/');
    match (method, p) {
        (&Method::GET, "health" | "v0/health/readiness") => Some(("health", true)),
        (&Method::POST, "v2/scrape") => Some(("scrape", false)),
        (&Method::POST, "v2/search") => Some(("search", false)),
        (&Method::POST, "v2/map") => Some(("map", false)),
        (&Method::POST, "v2/crawl") => Some(("crawl", false)),
        (&Method::GET | &Method::DELETE, rest) if rest.starts_with("v2/crawl/") => {
            Some(("crawl", false))
        }
        (&Method::POST, "v2/pdf/pages") => Some(("pdf", false)),
        _ => None,
    }
}

fn sandbox_capability(method: &Method, path: &str) -> Option<(&'static str, bool)> {
    let p = path.trim_start_matches('/');
    match (method, p) {
        (&Method::GET, "healthz") => Some(("health", true)),
        (&Method::POST, "run") => Some(("run", false)),
        (&Method::POST, "convert") => Some(("convert", false)),
        _ => None,
    }
}

pub async fn crawl_proxy(
    State(st): State<AppState>,
    ApiKey(key): ApiKey,
    method: Method,
    AxumPath(path): AxumPath<String>,
    uri: Uri,
    headers: HeaderMap,
    body: Result<Bytes, BytesRejection>,
) -> Response {
    let Some((cap, is_health)) = crawl_capability(&method, &path) else {
        return oai_error(
            StatusCode::NOT_FOUND,
            "invalid_request_error",
            "unknown crawl endpoint",
        );
    };
    proxy_tool(
        st,
        key,
        crate::config::UpstreamKind::Crawl,
        cap,
        is_health,
        method,
        path,
        uri.query().map(str::to_string),
        headers,
        body,
    )
    .await
}

pub async fn sandbox_proxy(
    State(st): State<AppState>,
    ApiKey(key): ApiKey,
    method: Method,
    AxumPath(path): AxumPath<String>,
    uri: Uri,
    headers: HeaderMap,
    body: Result<Bytes, BytesRejection>,
) -> Response {
    let Some((cap, is_health)) = sandbox_capability(&method, &path) else {
        return oai_error(
            StatusCode::NOT_FOUND,
            "invalid_request_error",
            "unknown sandbox endpoint",
        );
    };
    proxy_tool(
        st,
        key,
        crate::config::UpstreamKind::Sandbox,
        cap,
        is_health,
        method,
        path,
        uri.query().map(str::to_string),
        headers,
        body,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn proxy_tool(
    st: AppState,
    key: VirtualKey,
    kind: crate::config::UpstreamKind,
    cap: &'static str,
    is_health: bool,
    method: Method,
    path: String,
    query: Option<String>,
    headers: HeaderMap,
    body: Result<Bytes, BytesRejection>,
) -> Response {
    let started = Instant::now();
    let Some(entry_up) = st.upstreams.list().into_iter().find(|e| e.up.kind == kind) else {
        return oai_error(
            StatusCode::SERVICE_UNAVAILABLE,
            "upstream_error",
            "tool upstream is not configured",
        );
    };
    let upstream = entry_up.up.clone();
    let qualified = format!("{}/{cap}", upstream.name);

    let allowed = if is_health {
        key.allows_any_tool(&upstream.name)
    } else {
        key.allows_tool(&qualified)
    };
    if !allowed {
        return oai_error(
            StatusCode::FORBIDDEN,
            "permission_error",
            &format!("this key may not use {qualified}"),
        );
    }

    let body = match body {
        Ok(b) => b,
        Err(e) => return oai_error(e.status(), "invalid_request_error", &e.body_text()),
    };

    let clean_path = path.trim_start_matches('/');
    let mut url = format!("{}/{}", upstream.base_url.trim_end_matches('/'), clean_path);
    if let Some(q) = query.as_deref().filter(|s| !s.is_empty()) {
        url.push('?');
        url.push_str(q);
    }

    // Health checks pass straight through without consuming a slot or quota.
    if is_health {
        let mut req = st
            .http
            .request(method, &url)
            .timeout(Duration::from_secs(10));
        if let Some(k) = crate::models::api_key(&upstream) {
            req = req.bearer_auth(k);
        }
        return match req.send().await {
            Ok(r) => {
                let status = r.status();
                let ct = r.headers().get(header::CONTENT_TYPE).cloned();
                let bytes = read_limited(r, 1024 * 1024).await.unwrap_or_default();
                let mut resp = (status, bytes).into_response();
                if let Some(ct) = ct {
                    resp.headers_mut().insert(header::CONTENT_TYPE, ct);
                }
                resp
            }
            Err(e) => oai_error(StatusCode::BAD_GATEWAY, "upstream_error", &e.to_string()),
        };
    }

    let est_prompt = estimate_tokens(body.len());
    let reservation = match st
        .ledger
        .admit(&st.pool, &key, est_prompt, crate::now_ms())
        .await
    {
        Ok(r) => r,
        Err(Refused::Limit {
            limit,
            kind,
            window,
        }) => {
            return oai_error(
                StatusCode::TOO_MANY_REQUESTS,
                "rate_limit_error",
                &format!("usage limit reached for this key: {limit} {kind} per {window}"),
            );
        }
        Err(Refused::Database(e)) => {
            warn!("could not read the key's usage: {e}");
            return oai_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "server_error",
                "database error",
            );
        }
    };

    // Unique per-request session when X-Session-Id is absent so each concurrent crawl/sandbox
    // job occupies its own slot in the dashboard and enforces max_sessions strictly.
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
        .unwrap_or_else(|| {
            let seq = TOOL_SEQ.fetch_add(1, Ordering::Relaxed);
            format!("{cap}-{seq}")
        });
    let session = format!("{}:{session_label}", key.name);

    let mut ctx = Ctx {
        st: st.clone(),
        log: NewLog {
            key_id: Some(key.id),
            upstream: upstream.name.clone(),
            model: cap.to_string(),
            endpoint: format!("{}/{clean_path}", upstream.name),
            stream: false,
            session: Some(session.clone()),
            started_at: crate::now_ms(),
            ..Default::default()
        },
        started,
        body: None,
        reservation: Some(reservation),
        est_prompt,
        forwarded: false,
        done: false,
    };

    let entry = match entry_up.slots.enter(&session, Some(key.id)) {
        Ok(e) => e,
        Err(_) => {
            ctx.finish(Outcome::failed(429, "queue full"));
            return oai_error(
                StatusCode::TOO_MANY_REQUESTS,
                "rate_limit_error",
                "tool upstream is busy and the queue is full; try again later",
            );
        }
    };
    let queue_timeout = Duration::from_secs(upstream.queue_timeout_secs);
    let lease = match entry {
        Entry::Ready(l) => l,
        Entry::Queued(ticket) => match ticket.wait(queue_timeout).await {
            Ok(l) => l,
            Err(_) => {
                ctx.finish(Outcome::failed(429, "queue timeout"));
                return oai_error(
                    StatusCode::TOO_MANY_REQUESTS,
                    "rate_limit_error",
                    "timed out waiting for a free tool slot",
                );
            }
        },
    };
    ctx.log.queued_ms = started.elapsed().as_millis() as i64;

    let mut req = st
        .http
        .request(method, &url)
        .timeout(Duration::from_secs(upstream.read_timeout_secs));
    if let Some(ct) = headers.get(header::CONTENT_TYPE) {
        req = req.header(header::CONTENT_TYPE, ct);
    }
    if let Some(k) = crate::models::api_key(&upstream) {
        req = req.bearer_auth(k);
    }
    if !body.is_empty() {
        req = req.body(body);
    }
    ctx.forwarded = true;
    let resp = match req.send().await {
        Ok(r) => r,
        Err(e) => {
            drop(lease);
            let msg = if e.is_timeout() {
                "upstream timed out".to_string()
            } else {
                e.to_string()
            };
            ctx.finish(Outcome::failed(502, &msg));
            return oai_error(StatusCode::BAD_GATEWAY, "upstream_error", &msg);
        }
    };
    let status = resp.status();
    let resp_ct = resp.headers().get(header::CONTENT_TYPE).cloned();
    let bytes = match read_limited(resp, st.cfg.response_max_bytes).await {
        Ok(b) => b,
        Err(_) => {
            drop(lease);
            ctx.finish(Outcome::failed(502, "upstream response error"));
            return oai_error(
                StatusCode::BAD_GATEWAY,
                "upstream_error",
                "upstream response error",
            );
        }
    };
    drop(lease);

    let err_msg = if status.is_success() {
        None
    } else {
        Some(
            String::from_utf8_lossy(&bytes[..bytes.len().min(512)])
                .trim()
                .to_string(),
        )
        .filter(|s| !s.is_empty())
    };
    ctx.finish(Outcome {
        status: status.as_u16(),
        error: err_msg,
        usage: (None, None),
        out_bytes: bytes.len(),
    });

    let mut out = (status, bytes).into_response();
    if let Some(ct) = resp_ct {
        out.headers_mut().insert(header::CONTENT_TYPE, ct);
    }
    out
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
        assert_eq!(c.tool_calls[0].name, "web_search");
        assert_eq!(c.tool_calls[0].arguments, "{\"q\":\"x\"}");
        assert_eq!(
            serde_json::to_string(&c.tool_calls).unwrap(),
            r#"[{"name":"web_search","arguments":"{\"q\":\"x\"}"}]"#
        );
        assert_eq!(u.out_bytes(), "think Hello".len() + "web_search".len() + "{\"q\":\"x\"}".len());
        assert_eq!(cap("çok uzun", 3), ("ço".to_string(), true)); // "ç" is 2 bytes
        assert_eq!(
            cap("çok", 1),
            (String::new(), true),
            "never splits a character"
        );
    }

    #[test]
    fn upstream_data_cannot_grow_the_buffers() {
        // a tool call index from the upstream does not decide how much is allocated
        let mut c = Collected::with_limit(100);
        let chunk = |i: u64, args: &str| {
            json!({ "choices": [{ "delta": { "tool_calls": [{ "index": i, "function": { "name": "f", "arguments": args } }] } }] })
        };
        c.push_chunk(&chunk(4_000_000_000, "{}"));
        c.push_chunk(&chunk(u64::MAX, "{}"));
        assert!(c.tool_calls.is_empty() && c.truncated);
        c.push_chunk(&chunk(MAX_TOOL_CALLS as u64 - 1, "{}"));
        assert_eq!(c.tool_calls.len(), MAX_TOOL_CALLS);
        // text, reasoning and tool arguments stop at the limit
        let mut c = Collected::with_limit(10);
        for _ in 0..100 {
            c.push_chunk(&json!({ "choices": [{ "delta": { "content": "abcdef", "reasoning": "çç" } }] }));
            c.push_chunk(&chunk(0, "0123456"));
        }
        assert_eq!((c.text.as_str(), c.reasoning.as_str()), ("abcdefabcd", "ççççç"));
        assert_eq!(c.tool_calls[0].arguments, "0123456012");
        assert!(c.truncated);

        // a line without an end is not kept; the stream is still read afterwards
        let mut u = UsageScanner::default();
        for _ in 0..40 {
            u.push(&[b'x'; 100_000], None);
            assert!(u.buf.len() <= MAX_SSE_LINE);
        }
        u.push(b"tail\ndata: {\"choices\":[{\"delta\":{\"content\":\"hi\"}}]}\n", None);
        u.push(b"data: {\"usage\":{\"prompt_tokens\":5,\"completion_tokens\":1}}\n", None);
        assert_eq!((u.result(), u.out_bytes()), ((Some(5), Some(1)), 2));
        assert!(u.buf.is_empty());
    }

    #[test]
    fn asks_for_usage_whatever_the_client_sent() {
        let mut absent = json!({ "stream": true });
        include_usage(&mut absent).unwrap();
        assert_eq!(absent["stream_options"], json!({ "include_usage": true }));
        let mut null = json!({ "stream_options": null });
        include_usage(&mut null).unwrap();
        assert_eq!(null["stream_options"]["include_usage"], true);
        let mut off = json!({ "stream_options": { "include_usage": false, "x": 1 } });
        include_usage(&mut off).unwrap();
        assert_eq!(off["stream_options"], json!({ "include_usage": true, "x": 1 }));
        for bad in [json!("x"), json!(3), json!([]), json!(false)] {
            assert!(include_usage(&mut json!({ "stream_options": bad })).is_err());
        }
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

    #[test]
    fn normalizes_reasoning_for_muse_and_qwen() {
        let cfg = crate::config::parse(
            "allowed_origins=['https://x.example']\n[[upstream]]\nname='radiance'\nbase_url='http://h/v1'\ndefault_alias=true\ndefault_reasoning_effort='medium'\n",
        )
        .unwrap();
        let up = &cfg.upstreams[0];

        // Muse-Glimmer: omitted effort gets upstream default ("medium")
        let mut r = json!({"model": "Muse-Glimmer-1.5-30B", "messages": []});
        normalize_reasoning(&mut r, up, "Muse-Glimmer-1.5-30B");
        assert_eq!(r["chat_template_kwargs"]["reasoning_effort"], "medium");

        // Muse-Glimmer: top-level reasoning_effort mapped & stripped
        let mut r = json!({"model": "Muse-Glimmer-1.5-30B", "reasoning_effort": "high", "messages": []});
        normalize_reasoning(&mut r, up, "Muse-Glimmer-1.5-30B");
        assert!(r.get("reasoning_effort").is_none());
        assert_eq!(r["chat_template_kwargs"]["reasoning_effort"], "high");

        // Muse-Glimmer: compaction's enable_thinking=false maps to low
        let mut r = json!({"model": "Muse-Glimmer-1.5-30B", "chat_template_kwargs": {"enable_thinking": false}});
        normalize_reasoning(&mut r, up, "Muse-Glimmer-1.5-30B");
        assert_eq!(r["chat_template_kwargs"]["reasoning_effort"], "low");

        // Qwen4: top-level reasoning_effort maps to enable_thinking
        let mut r = json!({"model": "Qwen4-35B-A3B", "reasoning_effort": "off"});
        normalize_reasoning(&mut r, up, "Qwen4-35B-A3B");
        assert!(r.get("reasoning_effort").is_none());
        assert_eq!(r["chat_template_kwargs"]["enable_thinking"], false);

        let mut r = json!({"model": "Qwen4-35B-A3B", "reasoning_effort": "high"});
        normalize_reasoning(&mut r, up, "Qwen4-35B-A3B");
        assert_eq!(r["chat_template_kwargs"]["enable_thinking"], true);
    }

    #[test]
    fn tool_capability_mapping_and_default_deny() {
        assert_eq!(crawl_capability(&Method::POST, "v2/scrape"), Some(("scrape", false)));
        assert_eq!(crawl_capability(&Method::POST, "v2/search"), Some(("search", false)));
        assert_eq!(crawl_capability(&Method::GET, "v2/crawl/abc-123"), Some(("crawl", false)));
        assert_eq!(crawl_capability(&Method::DELETE, "v2/crawl/abc-123"), Some(("crawl", false)));
        assert_eq!(crawl_capability(&Method::POST, "v2/pdf/pages"), Some(("pdf", false)));
        assert_eq!(crawl_capability(&Method::GET, "health"), Some(("health", true)));
        assert_eq!(crawl_capability(&Method::GET, "v2/unknown"), None);

        assert_eq!(sandbox_capability(&Method::POST, "run"), Some(("run", false)));
        assert_eq!(sandbox_capability(&Method::POST, "convert"), Some(("convert", false)));
        assert_eq!(sandbox_capability(&Method::GET, "healthz"), Some(("health", true)));
        assert_eq!(sandbox_capability(&Method::GET, "run"), None);

        // Default-deny for keys with allowed_models = None
        let mut k = VirtualKey {
            id: 1,
            name: "test".into(),
            key_prefix: "kag-12345678".into(),
            enabled: true,
            allowed_models: None,
            limits: Default::default(),
            note: None,
            created_at: 0,
            last_used_at: None,
            log_bodies: false,
            expires_at: None,
        };
        assert!(k.allows("radiance/Muse-Glimmer-1.5-30B"));
        assert!(!k.allows_tool("crawl/scrape"));
        assert!(!k.allows_tool("sandbox/run"));
        assert!(!k.allows_any_tool("crawl"));

        // Explicit grant works
        k.allowed_models = Some(r#"["radiance/*", "crawl/*", "sandbox/run"]"#.into());
        assert!(k.allows_tool("crawl/scrape"));
        assert!(k.allows_tool("crawl/pdf"));
        assert!(k.allows_any_tool("crawl"));
        assert!(k.allows_tool("sandbox/run"));
        assert!(!k.allows_tool("sandbox/convert"));
        assert!(k.allows_any_tool("sandbox"));
    }
}
