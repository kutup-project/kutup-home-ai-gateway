//! Writes the database that `tests/fixtures/previous-build/gateway.sqlite3` is a copy of.
//! Not part of the build: it was added to a checkout of the revision before the sqlx 0.9
//! upgrade, 2e92ba9007aa2335219d3514ab98ba76f2a4159d (as `#[cfg(test)] mod fixture_gen;`
//! in main.rs), and run once in a container with
//! `FIXTURE_DB=/path/gateway.sqlite3 cargo test --locked fixture_gen`.
use crate::{auth, db};

#[tokio::test]
async fn write_fixture() {
    let path = std::path::PathBuf::from(std::env::var("FIXTURE_DB").expect("FIXTURE_DB"));
    let pool = db::open(&path).await.unwrap();
    let t = 1_795_000_000;

    let hash = auth::hash_password("correct horse battery staple").unwrap();
    let admin = db::create_user(&pool, "admin", &hash, t).await.unwrap().unwrap();
    db::touch_login(&pool, admin, t + 5).await.unwrap();
    db::create_session(&pool, &auth::hash_token("fixture-session-token"), admin, t + 5, 4_000_000_000, None).await.unwrap();
    db::create_session(
        &pool,
        &auth::hash_token("fixture-kutup-session-token"),
        admin,
        t + 6,
        4_000_000_000,
        Some(db::KutupSession { absolute_expires_at: 3_900_000_000, id_token: "fixture.id.token" }),
    )
    .await
    .unwrap();

    let up = db::UpstreamWrite {
        name: "local",
        base_url: "http://127.0.0.1:8080/v1",
        api_key: None,
        max_sessions: 2,
        session_idle_secs: 300,
        queue_max: 8,
        queue_timeout_secs: 120,
        read_timeout_secs: 600,
    };
    db::create_upstream(&pool, &up, t + 7).await.unwrap().unwrap();

    let key = db::create_key(&pool, "laptop", &auth::hash_token("kag-fixture-virtual-key"), "kag-fixt", t + 8, Some(4_000_000_000)).await.unwrap().unwrap();
    db::create_key(&pool, "phone", &auth::hash_token("kag-fixture-second-key"), "kag-fixs", t + 9, None).await.unwrap().unwrap();

    let ok = db::NewLog {
        key_id: Some(key),
        upstream: "local".into(),
        model: "model-a".into(),
        endpoint: "/v1/chat/completions".into(),
        stream: true,
        session: Some("laptop:default".into()),
        end_user: Some("alice".into()),
        started_at: (t + 20) * 1000,
        queued_ms: 12,
        latency_ms: Some(2300),
        status: 200,
        error: None,
        prompt_tokens: Some(321),
        completion_tokens: Some(45),
        ttft_ms: Some(180),
        gen_ms: Some(2000),
        usage_estimated: false,
        counted: true,
    };
    let id = db::insert_log(&pool, &ok).await.unwrap();
    let body = db::Body {
        request: r#"{"model":"local/model-a","messages":[{"role":"user","content":"Merhaba, dünya"}]}"#.into(),
        response: Some("Merhaba!".into()),
        reasoning: None,
        tool_calls: None,
        truncated: false,
    };
    db::insert_body(&pool, id, &body).await.unwrap();
    let failed = db::NewLog { started_at: (t + 30) * 1000, status: 502, error: Some("upstream unreachable".into()), latency_ms: Some(40), prompt_tokens: None, completion_tokens: None, ttft_ms: None, gen_ms: None, counted: false, ..ok.clone() };
    db::insert_log(&pool, &failed).await.unwrap();
    db::touch_key(&pool, key, t + 30).await.unwrap();
    // one file, no -wal beside it
    sqlx::query("PRAGMA wal_checkpoint(TRUNCATE)").execute(&pool).await.unwrap();
    pool.close().await;
}
