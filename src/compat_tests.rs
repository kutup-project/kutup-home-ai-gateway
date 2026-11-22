//! Upgrading keeps the data: a database written by the build before the move to sqlx 0.9
//! (sqlx 0.8.6, SQLite 3.46 through libsqlite3-sys 0.30.1) opens and reads back.
//!
//! `tests/fixtures/previous-build/gateway.sqlite3` was written by that revision through its
//! own functions; `fixture_gen.rs` beside it is the code that did it and says how. Throwaway
//! data.

use sqlx::SqlitePool;

use crate::{auth, db};

const DATABASE: &[u8] = include_bytes!("../tests/fixtures/previous-build/gateway.sqlite3");
/// The day the fixture was written (`_sqlx_migrations.installed_on`).
const INSTALLED_ON: &str = "2026-11-22";
const T: i64 = 1_795_000_000;

/// Copies the fixture to a temporary file, opens it the way the server does (which runs the
/// migrator: a changed checksum or a missing version is an error) and checks that nothing
/// was applied again.
async fn open_fixture(tag: &str) -> (std::path::PathBuf, SqlitePool) {
    let dir = std::env::temp_dir().join(format!("{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("old.sqlite3"), DATABASE).unwrap();
    let pool = db::open(&dir.join("old.sqlite3")).await.expect("the migrations validate");

    let applied: Vec<(i64, bool, Vec<u8>, String)> =
        sqlx::query_as("SELECT version, success, checksum, installed_on FROM _sqlx_migrations ORDER BY version")
            .fetch_all(&pool)
            .await
            .unwrap();
    let ours = sqlx::migrate!();
    assert_eq!(applied.len(), ours.iter().count());
    for (row, m) in applied.iter().zip(ours.iter()) {
        assert_eq!((row.0, row.1, row.2.as_slice()), (m.version, true, &*m.checksum));
        assert!(row.3.starts_with(INSTALLED_ON), "version {} was applied again", row.0);
    }
    let (check,): (String,) = sqlx::query_as("PRAGMA integrity_check").fetch_one(&pool).await.unwrap();
    assert_eq!(check, "ok");
    let (fk,): (i64,) = sqlx::query_as("SELECT COUNT(*) FROM pragma_foreign_key_check").fetch_one(&pool).await.unwrap();
    assert_eq!(fk, 0);
    (dir, pool)
}

#[tokio::test]
async fn opens_a_database_written_by_the_previous_build() {
    let (dir, pool) = open_fixture("kutup-ai-gateway-compat").await;

    // the admin, the password hash, sessions
    let admin = db::user_auth(&pool, "admin").await.unwrap().unwrap();
    assert!(auth::verify_password("correct horse battery staple", &admin.password_hash));
    let users = db::list_users(&pool).await.unwrap();
    assert_eq!(users.len(), 1);
    assert_eq!((users[0].username.as_str(), users[0].created_at, users[0].last_login_at, users[0].kutup_linked), ("admin", T, Some(T + 5), false));
    let s = db::session_user(&pool, &auth::hash_token("fixture-session-token"), T + 100).await.unwrap().unwrap();
    assert_eq!((s.id, s.username.as_str(), s.last_seen, s.absolute_expires_at), (admin.id, "admin", T + 5, None));
    let kutup = auth::hash_token("fixture-kutup-session-token");
    let s = db::session_user(&pool, &kutup, T + 100).await.unwrap().unwrap();
    assert_eq!(s.absolute_expires_at, Some(3_900_000_000));
    assert!(db::session_user(&pool, &kutup, 3_900_000_000).await.unwrap().is_none());

    // the upstream and the virtual keys
    let ups = db::list_upstreams(&pool).await.unwrap();
    assert_eq!(ups.len(), 1);
    let u = &ups[0];
    assert_eq!((u.name.as_str(), u.base_url.as_str(), u.api_key_enc.as_deref(), u.max_sessions, u.session_idle_secs), ("local", "http://127.0.0.1:8080/v1", None, 2, 300));
    assert_eq!((u.queue_max, u.queue_timeout_secs, u.read_timeout_secs), (8, 120, 600));
    assert_eq!(db::get_upstream(&pool, u.id).await.unwrap().unwrap().name, "local");

    let key = db::key_by_hash(&pool, &auth::hash_token("kag-fixture-virtual-key")).await.unwrap().unwrap();
    assert_eq!((key.name.as_str(), key.key_prefix.as_str(), key.enabled, key.created_at, key.last_used_at, key.expires_at), ("laptop", "kag-fixt", true, T + 8, Some(T + 30), Some(4_000_000_000)));
    assert_eq!((key.allowed_models.as_deref(), &key.limits, key.log_bodies), (None, &db::KeyLimits::default(), false));
    let names: Vec<_> = db::list_keys(&pool).await.unwrap().into_iter().map(|k| k.name).collect();
    assert_eq!(names, ["laptop", "phone"]);
    assert_eq!(db::get_key(&pool, key.id).await.unwrap().unwrap().name, "laptop");

    // the request log, a stored body, usage
    let logs = db::logs(&pool, None, false, None, 10).await.unwrap();
    assert_eq!(logs.len(), 2);
    let (failed, ok) = (&logs[0], &logs[1]);
    assert_eq!((ok.key_id, ok.key_name.as_deref(), ok.upstream.as_str(), ok.model.as_str(), ok.stream), (Some(key.id), Some("laptop"), "local", "model-a", true));
    assert_eq!((ok.started_at, ok.queued_ms, ok.latency_ms, ok.status, ok.prompt_tokens, ok.completion_tokens, ok.has_body), ((T + 20) * 1000, 12, Some(2300), 200, Some(321), Some(45), true));
    assert_eq!((ok.session.as_deref(), ok.end_user.as_deref(), ok.usage_estimated), (Some("laptop:default"), Some("alice"), false));
    assert_eq!((failed.status, failed.error.as_deref(), failed.has_body), (502, Some("upstream unreachable"), false));
    assert_eq!(db::logs(&pool, Some(key.id), true, None, 10).await.unwrap().len(), 1);
    let body = db::get_body(&pool, ok.id).await.unwrap().unwrap();
    assert!(body.request.contains("Merhaba, dünya") && body.response.as_deref() == Some("Merhaba!") && !body.truncated);

    let usage = db::key_usage(&pool, key.id, (T + 60) * 1000).await.unwrap();
    assert_eq!((usage.hour.tokens, usage.hour.requests, usage.month.requests), (366, 1, 1));
    let all = db::UsageFilter::default();
    let totals = db::usage_totals(&pool, "0000-00-00", &all).await.unwrap();
    assert_eq!((totals.requests, totals.errors, totals.prompt_tokens, totals.completion_tokens), (2, 1, 321, 45));
    let first_day = totals.first_day.clone().unwrap();
    let per_key = db::usage_per_key(&pool, "0000-00-00", &all).await.unwrap();
    assert_eq!(per_key.len(), 1);
    assert_eq!((per_key[0].key_id, per_key[0].label.as_deref(), per_key[0].requests, per_key[0].tokens_per_sec, per_key[0].avg_ttft_ms), (Some(key.id), Some("laptop"), 2, Some(22.0), Some(180.0)));
    let per_model = db::usage_per_model(&pool, "0000-00-00", &all).await.unwrap();
    assert_eq!((per_model.len(), per_model[0].label.as_deref()), (1, Some("local/model-a")));
    let days = db::usage_days(&pool, &first_day, &all).await.unwrap();
    assert_eq!((days[0].day.as_str(), days[0].requests, days[0].errors), (first_day.as_str(), 2, 1));
    assert_eq!(db::usage_models(&pool).await.unwrap(), ["local/model-a"]);

    // and it takes new rows
    let again = db::NewLog {
        key_id: Some(key.id),
        upstream: "local".into(),
        model: "model-a".into(),
        endpoint: "/v1/chat/completions".into(),
        started_at: (T + 40) * 1000,
        status: 200,
        prompt_tokens: Some(10),
        completion_tokens: Some(5),
        counted: true,
        ..Default::default()
    };
    let id = db::insert_log(&pool, &again).await.unwrap();
    assert_eq!(db::get_log(&pool, id).await.unwrap().unwrap().prompt_tokens, Some(10));
    assert_eq!(db::usage_totals(&pool, "0000-00-00", &all).await.unwrap().requests, 3);
    assert_eq!(db::key_usage(&pool, key.id, (T + 60) * 1000).await.unwrap().hour.tokens, 381);
    assert!(db::create_key(&pool, "tablet", "hash", "kag-tabl", T + 50, None).await.unwrap().is_some());

    pool.close().await;
    let _ = std::fs::remove_dir_all(&dir);
}
