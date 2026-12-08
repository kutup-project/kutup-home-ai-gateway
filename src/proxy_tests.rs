//! The proxy from the outside: requests through the router against a small stand-in upstream.

use std::convert::Infallible;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
use std::time::Duration;

use axum::body::{Body, Bytes};
use axum::http::{Request, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use axum::{Json, Router};
use futures_util::StreamExt as _;
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tower::Service as _;

use crate::api::{self, AppState};
use crate::db::{self, KeyLimits, KeyUpdate, LogRow};
use crate::proxy::hash_key;

const KEY: &str = "kag-test";

fn sse(v: Value) -> Result<Bytes, Infallible> {
    Ok(Bytes::from(format!("data: {v}\n\n")))
}

fn delta(text: &str) -> Value {
    json!({ "choices": [{ "delta": { "content": text } }] })
}

/// The stand-in upstream; the model name picks what it does.
async fn upstream(Json(req): Json<Value>) -> Response {
    let model = req["model"].as_str().unwrap_or("").to_string();
    let streamed = |events: Vec<Result<Bytes, Infallible>>| {
        Response::builder()
            .header(header::CONTENT_TYPE, "text/event-stream")
            .body(Body::from_stream(futures_util::stream::iter(events)))
            .unwrap()
    };
    match model.as_str() {
        // a normal answer with usage
        "plain" => Json(json!({
            "choices": [{ "message": { "content": "hello" } }],
            "usage": { "prompt_tokens": 11, "completion_tokens": 2 },
            "echo": req,
        }))
        .into_response(),
        // an answer without usage
        "no-usage" => Json(json!({ "choices": [{ "message": { "content": "12345678" } }] })).into_response(),
        "stream" => streamed(vec![
            sse(delta("Hel")),
            sse(delta("lo")),
            sse(json!({ "choices": [], "usage": { "prompt_tokens": 9, "completion_tokens": 2 } })),
            Ok(Bytes::from_static(b"data: [DONE]\n\n")),
        ]),
        // a stream from an upstream that ignores include_usage
        "stream-no-usage" => streamed(vec![
            sse(delta("12345678")),
            sse(delta("1234")),
            Ok(Bytes::from_static(b"data: [DONE]\n\n")),
        ]),
        // a stream that goes on (slowly or fast) until the client is gone
        "slow" | "fast" => {
            let pause = Duration::from_millis(if model == "slow" { 20 } else { 0 });
            let s = futures_util::stream::unfold((), move |()| async move {
                tokio::time::sleep(pause).await;
                Some((sse(delta("abcd")), ()))
            });
            Response::builder()
                .header(header::CONTENT_TYPE, "text/event-stream")
                .body(Body::from_stream(s))
                .unwrap()
        }
        // never answers
        "hang" => std::future::pending().await,
        "big" => "x".repeat(5_000).into_response(),
        _ => (StatusCode::NOT_FOUND, Json(json!({ "error": { "message": "no such model" } }))).into_response(),
    }
}

struct Gateway {
    st: AppState,
    router: Router,
    key_id: i64,
}

async fn gateway(settings: &str, upstream_settings: &str) -> Gateway {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let app = Router::new()
            .route("/v1/chat/completions", post(upstream))
            .route("/v1/embeddings", post(upstream))
            .route("/v1/messages", post(anthropic_upstream))
            .route("/v1/messages/count_tokens", post(anthropic_count_tokens));
        axum::serve(listener, app).await.unwrap();
    });
    let cfg = crate::config::parse(&format!(
        "allowed_origins = ['https://llm.example.com']\n{settings}\n\
         [[upstream]]\nname = 'local'\nbase_url = 'http://{addr}/v1'\n{upstream_settings}\n"
    ))
    .unwrap();
    let pool = db::test_pool().await;
    let key_id = db::create_key(&pool, "test", &hash_key(KEY), "kag-test", 1, None)
        .await
        .unwrap()
        .unwrap();
    let upstreams = crate::upstreams::Registry::default();
    for u in &cfg.upstreams {
        upstreams.upsert(u.clone());
    }
    let st = AppState {
        cfg: Arc::new(cfg),
        pool,
        http: reqwest::Client::new(),
        catalog: Default::default(),
        upstreams,
        secret: Arc::new(crate::crypto::Secret::test()),
        limiter: Arc::default(),
        ledger: Arc::default(),
        oidc: None,
    };
    Gateway {
        router: api::router(st.clone()),
        st,
        key_id,
    }
}

impl Gateway {
    fn request(&self, session: &str, body: Value) -> Request<Body> {
        Request::post("/v1/chat/completions")
            .header(header::AUTHORIZATION, format!("Bearer {KEY}"))
            .header("x-session-id", session)
            .body(Body::from(body.to_string()))
            .unwrap()
    }

    async fn call(&self, req: Request<Body>) -> Response {
        self.router.clone().call(req).await.unwrap()
    }

    async fn chat(&self, session: &str, body: Value) -> (StatusCode, Value) {
        let r = self.call(self.request(session, body)).await;
        let status = r.status();
        let bytes = axum::body::to_bytes(r.into_body(), usize::MAX).await.unwrap();
        (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
    }

    /// The log rows, once there are `n` of them (they are written after the response).
    async fn logs(&self, n: usize) -> Vec<LogRow> {
        for _ in 0..500 {
            let rows = db::logs(&self.st.pool, None, false, None, 100).await.unwrap();
            if rows.len() >= n {
                assert_eq!(rows.len(), n, "exactly one row per request");
                return rows;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("the log row was not written");
    }

    async fn counted(&self) -> db::WindowUsage {
        db::key_usage(&self.st.pool, self.key_id, crate::now_ms())
            .await
            .unwrap()
            .hour
    }

    fn slots(&self) -> crate::slots::Status {
        self.st.upstreams.get("local").unwrap().slots.status()
    }

    /// Waits until no request is running or waiting on the upstream.
    async fn idle(&self) {
        for _ in 0..500 {
            let s = self.slots();
            if s.queue.is_empty() && s.held.iter().all(|h| h.in_flight == 0) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("a request still holds its place: {:?}", self.slots());
    }

    async fn limit(&self, limits: KeyLimits) {
        db::update_key(
            &self.st.pool,
            self.key_id,
            KeyUpdate {
                name: None,
                enabled: None,
                allowed_models: None,
                limits: Some(&limits),
                note: None,
                log_bodies: None,
                expires_at: None,
            },
        )
        .await
        .unwrap();
    }
}

#[tokio::test]
async fn the_key_is_checked_before_the_body_is_read() {
    let g = gateway("", "").await;
    let body_with_flag = |touched: Arc<AtomicBool>| {
        Body::from_stream(futures_util::stream::once(async move {
            touched.store(true, SeqCst);
            Ok::<_, Infallible>(Bytes::from(json!({ "model": "local/plain" }).to_string()))
        }))
    };
    for auth in [None, Some("Bearer kag-wrong")] {
        let touched = Arc::new(AtomicBool::new(false));
        let mut req = Request::post("/v1/chat/completions");
        if let Some(a) = auth {
            req = req.header(header::AUTHORIZATION, a);
        }
        let r = g.call(req.body(body_with_flag(touched.clone())).unwrap()).await;
        assert_eq!(r.status(), StatusCode::UNAUTHORIZED);
        assert!(!touched.load(SeqCst), "the body of an unauthenticated request is not read");
    }
    let touched = Arc::new(AtomicBool::new(false));
    let req = Request::post("/v1/chat/completions")
        .header(header::AUTHORIZATION, format!("Bearer {KEY}"))
        .body(body_with_flag(touched.clone()))
        .unwrap();
    assert_eq!(g.call(req).await.status(), StatusCode::OK);
    assert!(touched.load(SeqCst));
}

#[tokio::test]
async fn stream_options_of_any_shape() {
    let g = gateway("", "").await;
    for bad in [json!("yes"), json!(1), json!(true), json!([1])] {
        let (status, body) = g
            .chat("s", json!({ "model": "local/stream", "stream": true, "stream_options": bad }))
            .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        assert_eq!(body["error"]["message"], "stream_options must be an object");
    }
    for fine in [json!(null), json!({}), json!({ "include_usage": false, "other": 1 })] {
        let r = g
            .call(g.request("s", json!({ "model": "local/stream", "stream": true, "stream_options": fine })))
            .await;
        assert_eq!(r.status(), StatusCode::OK);
        let text = axum::body::to_bytes(r.into_body(), usize::MAX).await.unwrap();
        assert!(String::from_utf8_lossy(&text).contains("[DONE]"));
    }
    // not streaming: left alone, whatever it is
    let (status, body) = g
        .chat("s", json!({ "model": "local/plain", "stream_options": "yes" }))
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["echo"]["stream_options"], "yes");
    let rows = g.logs(4).await;
    assert!(rows.iter().all(|r| r.status == 200 && !r.usage_estimated));
    assert_eq!((rows[1].prompt_tokens, rows[1].completion_tokens), (Some(9), Some(2)));
}

#[tokio::test]
async fn usage_is_estimated_when_the_upstream_reports_none() {
    let g = gateway("", "").await;
    let (status, _) = g.chat("s", json!({ "model": "local/no-usage" })).await;
    assert_eq!(status, StatusCode::OK);
    let request_bytes = json!({ "model": "no-usage" }).to_string().len();
    let row = &g.logs(1).await[0];
    assert!(row.usage_estimated);
    // 4 bytes per token, rounded up: the forwarded request, and the 8 bytes of answer
    assert_eq!(row.prompt_tokens, Some(request_bytes.div_ceil(4) as i64));
    assert_eq!(row.completion_tokens, Some(2));

    let r = g
        .call(g.request("s", json!({ "model": "local/stream-no-usage", "stream": true })))
        .await;
    axum::body::to_bytes(r.into_body(), usize::MAX).await.unwrap();
    let row = &g.logs(2).await[0];
    assert!(row.usage_estimated && row.status == 200 && row.error.is_none());
    assert_eq!(row.completion_tokens, Some(3), "12 bytes of text");
    assert_eq!(g.counted().await.requests, 2);
    assert!(g.counted().await.tokens > 5);

    // an upstream error costs nothing
    let (status, _) = g.chat("s", json!({ "model": "local/missing" })).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let row = &g.logs(3).await[0];
    assert!(!row.usage_estimated && row.prompt_tokens.is_none());
    assert_eq!(g.counted().await.requests, 2);
}

#[tokio::test]
async fn a_client_that_leaves_a_stream_is_charged_and_frees_its_request() {
    let g = gateway("", "").await;
    let r = g
        .call(g.request("s", json!({ "model": "local/slow", "stream": true })))
        .await;
    let mut body = r.into_body().into_data_stream();
    let first = body.next().await.unwrap().unwrap();
    assert!(first.starts_with(b"data:"));
    drop(body); // the client closes the connection before any usage chunk

    let row = &g.logs(1).await[0];
    assert_eq!((row.status, row.error.as_deref()), (200, Some("client disconnected")));
    assert!(row.usage_estimated && row.prompt_tokens.unwrap() > 0 && row.completion_tokens.unwrap() > 0);
    assert_eq!(g.counted().await.requests, 1, "it counts towards the key's limits");
    g.idle().await;
    assert_eq!(g.st.ledger.reserved(g.key_id).await, (0, 0));
}

#[tokio::test]
async fn a_client_that_stops_reading_is_disconnected() {
    let g = gateway("client_write_timeout_secs = 1", "").await;
    let started = std::time::Instant::now();
    let r = g
        .call(g.request("s", json!({ "model": "local/fast", "stream": true })))
        .await;
    // the connection stays open, but nothing is read from it
    let row = &g.logs(1).await[0];
    assert_eq!(row.error.as_deref(), Some("client stopped reading"));
    assert!(row.usage_estimated && row.completion_tokens.unwrap() >= 64);
    assert!(started.elapsed() < Duration::from_secs(4));
    g.idle().await;
    drop(r);
}

#[tokio::test]
async fn an_abandoned_request_is_logged_and_gives_everything_back() {
    let g = gateway("", "max_sessions = 1").await;
    // running upstream when its client goes away
    let running = tokio::spawn({
        let (mut router, req) = (g.router.clone(), g.request("a", json!({ "model": "local/hang" })));
        async move { router.call(req).await }
    });
    for _ in 0..200 {
        if g.slots().held.iter().any(|h| h.in_flight == 1) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    // a second session waits in the queue, and its client goes away too
    let waiting = tokio::spawn({
        let (mut router, req) = (g.router.clone(), g.request("b", json!({ "model": "local/plain" })));
        async move { router.call(req).await }
    });
    for _ in 0..200 {
        if g.slots().queue.len() == 1 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert_eq!(g.slots().queue.len(), 1);
    assert_eq!(g.st.ledger.reserved(g.key_id).await.0, 2);

    waiting.abort();
    let _ = waiting.await;
    assert!(g.slots().queue.is_empty(), "the queue entry is gone with the request");
    let row = &g.logs(1).await[0];
    assert_eq!((row.status, row.error.as_deref()), (499, Some("client disconnected")));
    assert!(row.prompt_tokens.is_none() && !row.usage_estimated, "never forwarded: costs nothing");
    assert_eq!(g.counted().await.requests, 0);

    running.abort();
    let _ = running.await;
    g.idle().await;
    let row = &g.logs(2).await[0];
    assert_eq!((row.status, row.error.as_deref()), (499, Some("client disconnected")));
    assert!(row.usage_estimated && row.prompt_tokens.unwrap() > 0);
    assert_eq!(g.counted().await.requests, 1, "forwarded: it counts");
    assert_eq!(g.st.ledger.reserved(g.key_id).await, (0, 0));
    // session "a" keeps its slot (idle), as a session does between its requests
    assert_eq!(g.slots().held.len(), 1);
}

#[tokio::test]
async fn a_queued_stream_leaves_the_queue_when_its_client_goes() {
    let g = gateway("", "max_sessions = 1").await;
    let running = tokio::spawn({
        let (mut router, req) = (g.router.clone(), g.request("a", json!({ "model": "local/hang" })));
        async move { router.call(req).await }
    });
    for _ in 0..200 {
        if g.slots().held.iter().any(|h| h.in_flight == 1) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    let r = g
        .call(g.request("b", json!({ "model": "local/stream", "stream": true })))
        .await;
    let mut body = r.into_body().into_data_stream();
    let note = body.next().await.unwrap().unwrap();
    assert_eq!(&note[..], b": queued position=1\n\n");
    assert_eq!(g.slots().queue.len(), 1);
    drop(body);
    let row = &g.logs(1).await[0];
    assert_eq!((row.status, row.error.as_deref()), (499, Some("client disconnected while queued")));
    assert!(g.slots().queue.is_empty());
    running.abort();
}

#[tokio::test]
async fn parallel_requests_do_not_pass_a_limit() {
    let g = gateway("", "").await;
    g.limit(KeyLimits {
        hour_requests: Some(2),
        ..Default::default()
    })
    .await;
    // two requests are running (nothing is logged yet): a third is refused
    let mut running = Vec::new();
    for s in ["a", "b"] {
        running.push(tokio::spawn({
            let (mut router, req) = (g.router.clone(), g.request(s, json!({ "model": "local/hang" })));
            async move { router.call(req).await }
        }));
    }
    for _ in 0..200 {
        if g.st.ledger.reserved(g.key_id).await.0 == 2 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    let (status, body) = g.chat("c", json!({ "model": "local/plain" })).await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS, "{body}");
    assert_eq!(body["error"]["message"], "usage limit reached for this key: 2 requests per hour");
    for r in running {
        r.abort();
        let _ = r.await;
    }
    g.logs(2).await;
    let (status, _) = g.chat("c", json!({ "model": "local/plain" })).await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS, "the abandoned requests were forwarded: they count");
}

#[tokio::test]
async fn an_oversized_upstream_response_is_refused() {
    let g = gateway("response_max_bytes = 2048", "").await;
    let (status, body) = g.chat("s", json!({ "model": "local/big" })).await;
    assert_eq!(status, StatusCode::BAD_GATEWAY);
    assert_eq!(body["error"]["message"], "upstream response too large");
    let row = &g.logs(1).await[0];
    assert_eq!((row.status, row.error.as_deref()), (502, Some("upstream response too large")));
    g.idle().await;
}

async fn anthropic_upstream(headers: axum::http::HeaderMap, Json(body): Json<Value>) -> Response {
    let version = headers
        .get("anthropic-version")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    if version != "2023-06-01" {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": { "type": "invalid_request_error", "message": "missing anthropic-version" } })),
        )
            .into_response();
    }
    assert!(
        body.get("stream_options").is_none(),
        "Anthropic /v1/messages must not receive OpenAI stream_options"
    );
    if body["stream"].as_bool().unwrap_or(false) {
        let sse = concat!(
            "event: message_start\n",
            "data: {\"type\":\"message_start\",\"message\":{\"id\":\"msg_1\",\"type\":\"message\",\"role\":\"assistant\",\"usage\":{\"input_tokens\":14,\"output_tokens\":0}}}\n\n",
            "event: content_block_delta\n",
            "data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"hello\"}}\n\n",
            "event: message_delta\n",
            "data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"},\"usage\":{\"output_tokens\":5}}\n\n",
            "event: message_stop\n",
            "data: {\"type\":\"message_stop\"}\n\n"
        );
        return Response::builder()
            .status(StatusCode::OK)
            .header(header::CONTENT_TYPE, "text/event-stream")
            .body(Body::from(sse))
            .unwrap();
    }
    Json(json!({
        "id": "msg_1",
        "type": "message",
        "role": "assistant",
        "model": body["model"],
        "content": [{ "type": "text", "text": "pong" }],
        "stop_reason": "end_turn",
        "usage": { "input_tokens": 11, "output_tokens": 3 }
    }))
    .into_response()
}

async fn anthropic_count_tokens(Json(_body): Json<Value>) -> Response {
    Json(json!({ "input_tokens": 42 })).into_response()
}

#[tokio::test]
async fn anthropic_messages_non_streaming_streaming_and_count_tokens() {
    use axum::body::to_bytes;
    use tower::ServiceExt as _;
    let g = gateway("", "").await;

    // 1. Non-streaming with x-api-key + anthropic-version
    let req = Request::builder()
        .method("POST")
        .uri("/v1/messages")
        .header("x-api-key", KEY)
        .header("anthropic-version", "2023-06-01")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(
            json!({
                "model": "local/Qwen4-35B-A3B",
                "max_tokens": 32,
                "messages": [{ "role": "user", "content": "ping" }]
            })
            .to_string(),
        ))
        .unwrap();
    let resp = g.router.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let body: Value =
        serde_json::from_slice(&to_bytes(resp.into_body(), 65536).await.unwrap()).unwrap();
    assert_eq!(body["content"][0]["text"], "pong");
    assert_eq!(body["model"], "Qwen4-35B-A3B");

    // 2. Streaming SSE
    let req = Request::builder()
        .method("POST")
        .uri("/v1/messages")
        .header("x-api-key", KEY)
        .header("anthropic-version", "2023-06-01")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(
            json!({
                "model": "local/Qwen4-35B-A3B",
                "max_tokens": 32,
                "stream": true,
                "messages": [{ "role": "user", "content": "hi" }]
            })
            .to_string(),
        ))
        .unwrap();
    let resp = g.router.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let sse = String::from_utf8(to_bytes(resp.into_body(), 65536).await.unwrap().to_vec()).unwrap();
    assert!(sse.contains("message_delta") && sse.contains("hello"));

    // 3. /v1/messages/count_tokens
    let req = Request::builder()
        .method("POST")
        .uri("/v1/messages/count_tokens")
        .header("x-api-key", KEY)
        .header("anthropic-version", "2023-06-01")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(
            json!({
                "model": "local/Qwen4-35B-A3B",
                "messages": [{ "role": "user", "content": "count me" }]
            })
            .to_string(),
        ))
        .unwrap();
    let resp = g.router.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let ct: Value =
        serde_json::from_slice(&to_bytes(resp.into_body(), 65536).await.unwrap()).unwrap();
    assert_eq!(ct["input_tokens"], 42);

    let logs = g.logs(3).await;
    let by_ep = |ep: &str, stream: bool| {
        logs.iter()
            .find(|r| r.endpoint == ep && r.stream == stream)
            .expect("missing log row")
    };
    let r_non = by_ep("messages", false);
    assert_eq!((r_non.prompt_tokens, r_non.completion_tokens, r_non.usage_estimated), (Some(11), Some(3), false));
    let r_str = by_ep("messages", true);
    assert_eq!((r_str.prompt_tokens, r_str.completion_tokens, r_str.usage_estimated), (Some(14), Some(5), false));
    let r_cnt = by_ep("messages/count_tokens", false);
    assert_eq!((r_cnt.prompt_tokens, r_cnt.completion_tokens, r_cnt.usage_estimated), (Some(42), None, false));
    g.idle().await;
}
