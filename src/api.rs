use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::extract::{DefaultBodyLimit, Path, Query, State};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::SqlitePool;
use tower_http::services::{ServeDir, ServeFile};
use tower_http::set_header::SetResponseHeaderLayer;
use tower_http::trace::TraceLayer;

use crate::auth::{self, AdminUser, CurrentUser, LoginLimiter};
use crate::client_ip::ClientIp;
use crate::config::{Config, Upstream};
use crate::crypto::Secret;
use crate::db::{self, KeyLimits, KeyUpdate};
use crate::error::{ApiError, ApiResult};
use crate::models::Catalog;
use crate::proxy;
use crate::upstreams::Registry;
use crate::{now, now_ms};

#[derive(Clone)]
pub struct AppState {
    pub cfg: Arc<Config>,
    pub pool: SqlitePool,
    pub http: reqwest::Client,
    pub catalog: Catalog,
    pub upstreams: Registry,
    pub secret: Arc<Secret>,
    pub limiter: Arc<Mutex<LoginLimiter>>,
    /// What requests in flight have reserved of their keys' limits.
    pub ledger: Arc<crate::limits::Ledger>,
    pub oidc: Option<Arc<crate::oidc_client::Oidc>>,
}

impl AppState {
    pub fn session_secs(&self) -> i64 {
        i64::from(self.cfg.session_days) * 86_400
    }

    /// Longest life of a session that began with Kutup sign-in.
    pub fn oidc_session_secs(&self) -> i64 {
        i64::from(self.cfg.oidc_session_hours) * 3_600
    }
}

pub fn router(st: AppState) -> Router {
    // the OpenAI-compatible API (virtual keys)
    let v1 = Router::new()
        .route("/models", get(proxy::list_models))
        .route("/chat/completions", post(proxy::chat_completions))
        .route("/completions", post(proxy::completions))
        .route("/embeddings", post(proxy::embeddings))
        .fallback(|| async {
            proxy::oai_error(
                StatusCode::NOT_FOUND,
                "invalid_request_error",
                "unknown endpoint",
            )
        })
        .layer(DefaultBodyLimit::max(32 * 1024 * 1024));

    // the admin API (cookie sessions)
    let api = Router::new()
        .route("/login", post(login))
        .route("/auth-options", get(auth_options))
        .route("/logout", post(logout))
        .route("/me", get(me))
        .route("/me/password", post(change_password))
        .route("/admins", get(list_admins).post(create_admin))
        .route("/admins/{id}", axum::routing::delete(delete_admin))
        .route("/keys", get(list_keys).post(create_key))
        .route(
            "/keys/{id}",
            get(get_key).patch(update_key).delete(delete_key),
        )
        .route("/keys/{id}/rotate", post(rotate_key))
        .route("/logs", get(logs))
        .route("/logs/{id}", get(log_detail))
        .route("/dashboard", get(dashboard))
        .route("/usage", get(usage))
        .route("/upstreams", get(upstreams).post(create_upstream))
        .route("/upstreams/refresh", post(refresh_upstreams))
        .route(
            "/upstreams/{id}",
            axum::routing::patch(update_upstream).delete(delete_upstream),
        )
        .route("/slots/release", post(release_slot))
        .fallback(|| async { ApiError::NotFound })
        .layer(SetResponseHeaderLayer::if_not_present(
            header::CACHE_CONTROL,
            HeaderValue::from_static("no-store"),
        ))
        .layer(DefaultBodyLimit::max(1024 * 1024));

    let mut app = Router::new()
        .nest("/v1", v1)
        .nest("/api", api)
        .route("/auth/kutup/login", get(kutup_login))
        .route("/auth/kutup/callback", get(kutup_callback))
        .route("/healthz", get(|| async { "ok" }));
    if let Some(dir) = &st.cfg.static_dir {
        let files = ServeDir::new(dir).fallback(ServeFile::new(dir.join("index.html")));
        app = app.fallback_service(
            tower::ServiceBuilder::new()
                .layer(SetResponseHeaderLayer::if_not_present(
                    header::CACHE_CONTROL,
                    HeaderValue::from_static("no-cache"),
                ))
                .service(files),
        );
    }
    app.with_state(st)
        .layer(TraceLayer::new_for_http())
        .layer(header_layer(
            header::CONTENT_SECURITY_POLICY,
            "default-src 'self'; img-src 'self' data:; style-src 'self' 'unsafe-inline'; script-src 'self'; \
             connect-src 'self'; base-uri 'none'; form-action 'self'; frame-ancestors 'none'",
        ))
        .layer(header_layer(header::X_CONTENT_TYPE_OPTIONS, "nosniff"))
        .layer(header_layer(header::REFERRER_POLICY, "no-referrer"))
}

fn header_layer(
    name: header::HeaderName,
    value: &'static str,
) -> SetResponseHeaderLayer<HeaderValue> {
    SetResponseHeaderLayer::overriding(name, HeaderValue::from_static(value))
}

// --- admin sign-in ---

#[derive(Deserialize)]
struct LoginBody {
    username: String,
    password: String,
}

async fn auth_options(State(st): State<AppState>) -> Json<Value> {
    Json(json!({
        "password": st.oidc.as_ref().is_none_or(|o| o.cfg.password_login),
        "kutup": st.oidc.as_ref().map(|o| o.cfg.label.clone()),
    }))
}

#[derive(Deserialize)]
struct KutupLoginQuery {
    next: Option<String>,
    /// "1": link the account to the user who is signed in, instead of signing in.
    link: Option<String>,
}

fn redirect_with_cookie(to: &str, cookie: &str) -> Response {
    let mut r = axum::response::Redirect::to(to).into_response();
    if let Ok(v) = HeaderValue::from_str(cookie) {
        r.headers_mut().append(header::SET_COOKIE, v);
    }
    r
}

/// "Sign in with Kutup": off to the account app.
///
/// With `link=1` the user who is signed in here asks to link the account they sign in to at
/// the provider to their local user. This is the only way an existing local user gets linked
/// from the web; a sign-in never links by name. The session cookie is SameSite=Strict, so
/// another site cannot start this for a signed-in user.
async fn kutup_login(
    State(st): State<AppState>,
    ip: ClientIp,
    headers: HeaderMap,
    Query(q): Query<KutupLoginQuery>,
) -> ApiResult<Response> {
    let Some(o) = &st.oidc else {
        return Err(ApiError::NotFound);
    };
    let (next, link) = if q.link.as_deref() == Some("1") {
        let user = match auth::read_cookie(&headers) {
            Some(t) => db::session_user(&st.pool, &auth::hash_token(&t), now()).await?,
            None => None,
        };
        let Some(user) = user else {
            return Ok(axum::response::Redirect::to("/").into_response());
        };
        ("/settings", Some(user.id))
    } else {
        (
            crate::oidc_client::safe_next(q.next.as_deref().unwrap_or("/")),
            None,
        )
    };
    Ok(match o.start(next, &ip.key(), link).await {
        Ok((url, state)) => redirect_with_cookie(
            &url,
            &crate::oidc_client::state_cookie(&state, st.cfg.cookie_secure),
        ),
        Err(e) => {
            tracing::warn!("Kutup sign-in unavailable: {e:#}");
            axum::response::Redirect::to("/?login_error=unavailable").into_response()
        }
    })
}

#[derive(Deserialize)]
struct KutupCallback {
    code: Option<String>,
    state: Option<String>,
    error: Option<String>,
}

async fn kutup_callback(
    State(st): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<KutupCallback>,
) -> ApiResult<Response> {
    let Some(o) = &st.oidc else {
        return Err(ApiError::NotFound);
    };
    let clear = crate::oidc_client::clear_state_cookie(st.cfg.cookie_secure);
    let to = |path: &str| Ok(redirect_with_cookie(path, &clear));
    if q.error.is_some() {
        return to("/?login_error=denied");
    }
    let (Some(code), Some(state)) = (q.code, q.state) else {
        return to("/?login_error=failed");
    };
    let cookie_state = crate::oidc_client::read_state_cookie(&headers);
    let done = match o.finish(&code, &state, cookie_state.as_deref()).await {
        Ok(x) => x,
        Err(e) => {
            tracing::warn!("Kutup sign-in failed: {e:#}");
            return to("/?login_error=failed");
        }
    };
    let claims = &done.claims;
    let now = now();

    // a signed-in user asked to link this account to their local user
    if let Some(user_id) = done.link {
        if !claims.allowed(&o.cfg) {
            return to("/settings?link_error=denied");
        }
        return match db::link_oidc(&st.pool, user_id, &claims.sub).await? {
            Ok(()) => {
                tracing::info!(user_id, account = %claims.username, "local user linked to a Kutup account");
                to("/settings?linked=1")
            }
            Err(e) => {
                tracing::info!(user_id, account = %claims.username, "linking refused: {e:?}");
                to(&format!("/settings?link_error={}", e.code()))
            }
        };
    }

    let user_id = match db::oidc_user(&st.pool, claims, &o.cfg, now).await? {
        Ok(id) => id,
        Err(why) => {
            tracing::info!(account = %claims.username, sub = %claims.sub, "Kutup sign-in refused: {}", why.reason());
            return to(&format!("/?login_error={}", why.code()));
        }
    };
    // a session that began here ends at a fixed time, so that group changes take effect
    let absolute = now + st.oidc_session_secs();
    let max_age = st.session_secs().min(st.oidc_session_secs());
    let token = auth::new_token();
    db::touch_login(&st.pool, user_id, now).await?;
    db::create_session(
        &st.pool,
        &auth::hash_token(&token),
        user_id,
        now,
        now + max_age,
        Some(absolute),
    )
    .await?;
    let cookie = auth::session_cookie(&token, max_age, st.cfg.cookie_secure);
    let mut r = redirect_with_cookie(&done.next, &clear);
    r.headers_mut().append(
        header::SET_COOKIE,
        cookie
            .parse()
            .map_err(|e: header::InvalidHeaderValue| ApiError::Internal(e.into()))?,
    );
    Ok(r)
}

async fn login(
    State(st): State<AppState>,
    ip: ClientIp,
    headers: HeaderMap,
    Json(b): Json<LoginBody>,
) -> ApiResult<Response> {
    auth::check_origin(&Method::POST, &headers, &st.cfg.allowed_origins)?;
    if st.oidc.as_ref().is_some_and(|o| !o.cfg.password_login) {
        return Err(ApiError::Forbidden("sign in with Kutup"));
    }
    let now = now();
    let (client, username) = (ip.key(), b.username.trim());
    if st.limiter.lock().unwrap().blocked(&client, username, now) {
        return Err(ApiError::TooManyRequests);
    }
    let user = db::user_auth(&st.pool, username).await?;
    let hash = user.as_ref().map(|u| u.password_hash.clone());
    let ok = auth::verify_password_async(b.password, hash).await;
    let user = match user {
        Some(u) if ok && !u.disabled => u,
        _ => {
            st.limiter.lock().unwrap().fail(&client, username, now);
            tokio::time::sleep(Duration::from_secs(1)).await;
            return Err(ApiError::WrongPassword);
        }
    };
    let token = auth::new_token();
    db::touch_login(&st.pool, user.id, now).await?;
    db::create_session(
        &st.pool,
        &auth::hash_token(&token),
        user.id,
        now,
        now + st.session_secs(),
        None,
    )
    .await?;
    let cookie = auth::session_cookie(&token, st.session_secs(), st.cfg.cookie_secure);
    Ok((StatusCode::NO_CONTENT, [(header::SET_COOKIE, cookie)]).into_response())
}

async fn logout(u: CurrentUser, State(st): State<AppState>) -> ApiResult<Response> {
    db::delete_session(&st.pool, &u.token_hash).await?;
    let cookie = auth::session_cookie("", 0, st.cfg.cookie_secure);
    Ok((StatusCode::NO_CONTENT, [(header::SET_COOKIE, cookie)]).into_response())
}

async fn me(u: CurrentUser) -> Json<Value> {
    Json(json!({ "user": u.user, "version": env!("CARGO_PKG_VERSION") }))
}

#[derive(Deserialize)]
struct PasswordBody {
    current: String,
    new: String,
}

async fn change_password(
    u: CurrentUser,
    State(st): State<AppState>,
    Json(b): Json<PasswordBody>,
) -> ApiResult<StatusCode> {
    auth::check_new_password(&b.new)?;
    let hash = db::user_auth_by_id(&st.pool, u.user.id)
        .await?
        .map(|a| a.password_hash);
    if !auth::verify_password_async(b.current, hash).await {
        return Err(ApiError::WrongPassword);
    }
    let new_hash = auth::hash_password_async(b.new).await?;
    db::set_password(&st.pool, u.user.id, &new_hash, now()).await?;
    db::delete_user_sessions(&st.pool, u.user.id, Some(&u.token_hash)).await?;
    Ok(StatusCode::NO_CONTENT)
}

// --- admin accounts ---

async fn list_admins(_a: AdminUser, State(st): State<AppState>) -> ApiResult<Json<Vec<db::User>>> {
    Ok(Json(db::list_users(&st.pool).await?))
}

#[derive(Deserialize)]
struct NewAdmin {
    username: String,
    password: String,
}

async fn create_admin(
    _a: AdminUser,
    State(st): State<AppState>,
    Json(b): Json<NewAdmin>,
) -> ApiResult<StatusCode> {
    let username = b.username.trim();
    auth::check_username(username)?;
    auth::check_new_password(&b.password)?;
    let hash = auth::hash_password_async(b.password).await?;
    db::create_user(&st.pool, username, &hash, now())
        .await?
        .ok_or(ApiError::Conflict("username is taken"))?;
    Ok(StatusCode::CREATED)
}

async fn delete_admin(
    AdminUser(me): AdminUser,
    State(st): State<AppState>,
    Path(id): Path<i64>,
) -> ApiResult<StatusCode> {
    if id == me.user.id {
        return Err(ApiError::Conflict("you cannot delete yourself"));
    }
    if db::delete_user(&st.pool, id).await? {
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err(ApiError::NotFound)
    }
}

// --- virtual keys ---

/// A new key: "kag-" + 48 hex characters. Returned once; only its hash is stored.
fn new_key() -> (String, String, String) {
    let secret = format!("kag-{}", &auth::new_token()[..48]);
    let prefix = secret.chars().take(12).collect::<String>();
    let hash = proxy::hash_key(&secret);
    (secret, prefix, hash)
}

fn check_key_name(name: &str) -> ApiResult<()> {
    let ok = (1..=64).contains(&name.len())
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | ' '));
    if ok {
        Ok(())
    } else {
        Err(ApiError::BadRequest(
            "key name: 1-64 characters, letters, digits, space, '.', '_' or '-'".into(),
        ))
    }
}

fn check_limits(l: &KeyLimits) -> ApiResult<()> {
    let all = [
        l.hour_tokens,
        l.day_tokens,
        l.week_tokens,
        l.month_tokens,
        l.hour_requests,
        l.day_requests,
        l.week_requests,
        l.month_requests,
    ];
    if all.iter().flatten().any(|v| *v < 0) {
        return Err(ApiError::BadRequest("limits cannot be negative".into()));
    }
    Ok(())
}

/// Keys with their windowed usage and all-time totals.
async fn list_keys(_a: AdminUser, State(st): State<AppState>) -> ApiResult<Json<Value>> {
    let keys = db::list_keys(&st.pool).await?;
    let totals = db::usage_per_key(&st.pool, "0000-00-00", &db::UsageFilter::default()).await?;
    let now = now_ms();
    let mut out = Vec::with_capacity(keys.len());
    for k in keys {
        let usage = db::key_usage(&st.pool, k.id, now).await?;
        let total = totals.iter().find(|t| t.key_id == Some(k.id));
        let total = json!({
            "requests": total.map_or(0, |t| t.requests),
            "tokens": total.map_or(0, |t| t.prompt_tokens + t.completion_tokens),
        });
        out.push(json!({ "key": k, "usage": usage, "total": total }));
    }
    Ok(Json(Value::Array(out)))
}

async fn get_key(
    _a: AdminUser,
    State(st): State<AppState>,
    Path(id): Path<i64>,
) -> ApiResult<Json<Value>> {
    let k = db::get_key(&st.pool, id).await?.ok_or(ApiError::NotFound)?;
    let usage = db::key_usage(&st.pool, id, now_ms()).await?;
    Ok(Json(json!({ "key": k, "usage": usage })))
}

#[derive(Deserialize)]
struct CreateKey {
    name: String,
    /// Unix seconds; absent/null = never expires.
    expires_at: Option<i64>,
}

fn check_expiry(t: Option<i64>) -> ApiResult<()> {
    match t {
        Some(t) if t <= now() => Err(ApiError::BadRequest(
            "the expiry date must be in the future".into(),
        )),
        _ => Ok(()),
    }
}

async fn create_key(
    _a: AdminUser,
    State(st): State<AppState>,
    Json(b): Json<CreateKey>,
) -> ApiResult<(StatusCode, Json<Value>)> {
    let name = b.name.trim();
    check_key_name(name)?;
    check_expiry(b.expires_at)?;
    let (secret, prefix, hash) = new_key();
    let id = db::create_key(&st.pool, name, &hash, &prefix, now(), b.expires_at)
        .await?
        .ok_or(ApiError::Conflict("a key with this name exists"))?;
    let key = db::get_key(&st.pool, id).await?.ok_or(ApiError::NotFound)?;
    Ok((
        StatusCode::CREATED,
        Json(json!({ "key": key, "secret": secret })),
    ))
}

fn double_option<'de, D: serde::Deserializer<'de>, T: Deserialize<'de>>(
    d: D,
) -> Result<Option<Option<T>>, D::Error> {
    Option::<T>::deserialize(d).map(Some)
}

#[derive(Deserialize)]
struct UpdateKeyBody {
    name: Option<String>,
    enabled: Option<bool>,
    /// absent = unchanged, null = all models
    #[serde(default, deserialize_with = "double_option")]
    allowed_models: Option<Option<Vec<String>>>,
    limits: Option<KeyLimits>,
    #[serde(default, deserialize_with = "double_option")]
    note: Option<Option<String>>,
    /// Store full prompts and responses for this key.
    log_bodies: Option<bool>,
    /// absent = unchanged, null = never expires
    #[serde(default, deserialize_with = "double_option")]
    expires_at: Option<Option<i64>>,
}

async fn update_key(
    _a: AdminUser,
    State(st): State<AppState>,
    Path(id): Path<i64>,
    Json(b): Json<UpdateKeyBody>,
) -> ApiResult<Json<Value>> {
    let name = b.name.as_deref().map(str::trim);
    if let Some(n) = name {
        check_key_name(n)?;
    }
    if let Some(l) = &b.limits {
        check_limits(l)?;
    }
    if let Some(x) = b.expires_at {
        check_expiry(x)?;
    }
    if let Some(Some(list)) = &b.allowed_models
        && (list.len() > 1000 || list.iter().any(|m| m.len() > 300 || !m.contains('/')))
    {
        return Err(ApiError::BadRequest(
            "allowed models must look like \"upstream/model\" or \"upstream/*\"".into(),
        ));
    }
    let allowed = b
        .allowed_models
        .map(|m| m.map(|list| serde_json::to_string(&list).unwrap_or_else(|_| "[]".into())));
    let note = b.note.map(|n| {
        n.map(|s| s.trim().chars().take(500).collect::<String>())
            .filter(|s| !s.is_empty())
    });
    let ok = db::update_key(
        &st.pool,
        id,
        KeyUpdate {
            name,
            enabled: b.enabled,
            allowed_models: allowed,
            limits: b.limits.as_ref(),
            note: note.as_ref().map(|n| n.as_deref()),
            log_bodies: b.log_bodies,
            expires_at: b.expires_at,
        },
    )
    .await
    .map_err(|e| match &e {
        sqlx::Error::Database(d) if d.is_unique_violation() => {
            ApiError::Conflict("a key with this name exists")
        }
        _ => ApiError::from(e),
    })?;
    if !ok {
        return Err(ApiError::NotFound);
    }
    get_key(_a, State(st), Path(id)).await
}

async fn rotate_key(
    _a: AdminUser,
    State(st): State<AppState>,
    Path(id): Path<i64>,
) -> ApiResult<Json<Value>> {
    let (secret, prefix, hash) = new_key();
    if !db::rotate_key(&st.pool, id, &hash, &prefix).await? {
        return Err(ApiError::NotFound);
    }
    let key = db::get_key(&st.pool, id).await?.ok_or(ApiError::NotFound)?;
    Ok(Json(json!({ "key": key, "secret": secret })))
}

async fn delete_key(
    _a: AdminUser,
    State(st): State<AppState>,
    Path(id): Path<i64>,
) -> ApiResult<StatusCode> {
    if db::delete_key(&st.pool, id).await? {
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err(ApiError::NotFound)
    }
}

// --- log, dashboard, upstreams, slots ---

#[derive(Deserialize)]
struct LogQuery {
    key_id: Option<i64>,
    #[serde(default)]
    errors: bool,
    before: Option<i64>,
    limit: Option<i64>,
}

async fn logs(
    _a: AdminUser,
    State(st): State<AppState>,
    Query(q): Query<LogQuery>,
) -> ApiResult<Json<Vec<db::LogRow>>> {
    let limit = q.limit.unwrap_or(100).clamp(1, 500);
    Ok(Json(
        db::logs(&st.pool, q.key_id, q.errors, q.before, limit).await?,
    ))
}

/// One log row with its stored prompt and response (if the key stores bodies).
async fn log_detail(
    _a: AdminUser,
    State(st): State<AppState>,
    Path(id): Path<i64>,
) -> ApiResult<Json<Value>> {
    let row = db::get_log(&st.pool, id).await?.ok_or(ApiError::NotFound)?;
    let body = db::get_body(&st.pool, id).await?;
    Ok(Json(json!({ "log": row, "body": body })))
}

async fn dashboard(_a: AdminUser, State(st): State<AppState>) -> ApiResult<Json<Value>> {
    let now = now_ms();
    let day = now - 86_400_000;
    let week = now - 7 * 86_400_000;
    Ok(Json(json!({
        "slots": st.upstreams.list().iter().map(|e| e.slots.status()).collect::<Vec<_>>(),
        "by_key_24h": db::usage_by_key(&st.pool, day).await?,
        "by_model_24h": db::usage_by_model(&st.pool, day).await?,
        "by_key_7d": db::usage_by_key(&st.pool, week).await?,
        "recent_errors": db::logs(&st.pool, None, true, None, 5).await?,
    })))
}

#[derive(Deserialize)]
struct UsageQuery {
    /// Days back including today; 0 = since the first recorded day.
    days: Option<i64>,
    key_id: Option<i64>,
    model: Option<String>,
}

/// Usage report: a row per day, totals for the range and all time, and per-key / per-model totals.
async fn usage(
    _a: AdminUser,
    State(st): State<AppState>,
    Query(q): Query<UsageQuery>,
) -> ApiResult<Json<Value>> {
    let f = db::UsageFilter {
        key_id: q.key_id,
        model: q.model.filter(|m| !m.is_empty()),
    };
    let days = q.days.unwrap_or(30).clamp(0, 3_660);
    let all = db::usage_totals(&st.pool, "0000-00-00", &f).await?;
    let since = if days == 0 {
        all.first_day
            .clone()
            .unwrap_or(db::local_today(&st.pool).await?)
    } else {
        db::local_day_ago(&st.pool, days).await?
    };
    Ok(Json(json!({
        "since": since,
        "days": db::usage_days(&st.pool, &since, &f).await?,
        "range": db::usage_totals(&st.pool, &since, &f).await?,
        "all_time": all,
        "by_key": db::usage_per_key(&st.pool, &since, &f).await?,
        "by_model": db::usage_per_model(&st.pool, &since, &f).await?,
        "models": db::usage_models(&st.pool).await?,
    })))
}

/// Upstreams with their status, models (with average speed), and where they are defined.
async fn upstreams(_a: AdminUser, State(st): State<AppState>) -> ApiResult<Json<Value>> {
    let speeds = db::usage_per_model(&st.pool, "0000-00-00", &db::UsageFilter::default()).await?;
    let cat = st.catalog.read().unwrap();
    let list: Vec<Value> = st
        .upstreams
        .list()
        .iter()
        .map(|e| {
            let u = &e.up;
            let state = cat.get(&u.name).cloned().unwrap_or_default();
            let models: Vec<Value> = state
                .models
                .iter()
                .map(|m| {
                    let sp = speeds
                        .iter()
                        .find(|s| s.label.as_deref() == Some(m.id.as_str()));
                    json!({
                        "id": m.id,
                        "upstream": m.upstream,
                        "model": m.model,
                        "context_length": m.context_length,
                        "tokens_per_sec": sp.and_then(|s| s.tokens_per_sec),
                        "avg_ttft_ms": sp.and_then(|s| s.avg_ttft_ms),
                    })
                })
                .collect();
            json!({
                "id": u.id,
                "source": if u.id.is_some() { "ui" } else { "config" },
                "name": u.name,
                "base_url": u.base_url,
                "api_key_set": crate::models::api_key(u).is_some(),
                "api_key_hint": u.api_key.as_deref().map(crate::crypto::hint),
                "api_key_env": u.api_key_env,
                "max_sessions": u.max_sessions,
                "session_idle_secs": u.session_idle_secs,
                "queue_max": u.queue_max,
                "queue_timeout_secs": u.queue_timeout_secs,
                "read_timeout_secs": u.read_timeout_secs,
                "ok": state.ok,
                "error": state.error,
                "checked_at": state.checked_at,
                "models": models,
            })
        })
        .collect();
    Ok(Json(Value::Array(list)))
}

async fn refresh_upstreams(_a: AdminUser, State(st): State<AppState>) -> ApiResult<Json<Value>> {
    crate::models::refresh(&st.upstreams, &st.http, &st.catalog).await;
    upstreams(_a, State(st)).await
}

/// An upstream stored in the database, with its API key decrypted.
pub fn upstream_from_db(row: &db::DbUpstream, secret: &Secret) -> anyhow::Result<Upstream> {
    let api_key = row
        .api_key_enc
        .as_deref()
        .map(|enc| secret.decrypt(enc))
        .transpose()?;
    Ok(Upstream {
        name: row.name.clone(),
        base_url: row.base_url.clone(),
        api_key_env: None,
        max_sessions: row.max_sessions.max(1) as usize,
        session_idle_secs: row.session_idle_secs.max(0) as u64,
        queue_max: row.queue_max.max(0) as usize,
        queue_timeout_secs: row.queue_timeout_secs.max(0) as u64,
        read_timeout_secs: row.read_timeout_secs.max(1) as u64,
        context_lengths: Default::default(),
        id: Some(row.id),
        api_key,
    })
}

#[derive(Deserialize)]
struct UpstreamBody {
    /// Only when creating; the name is the model prefix and does not change later.
    name: Option<String>,
    base_url: String,
    /// absent = unchanged, null or "" = none, a string = the new key
    #[serde(default, deserialize_with = "double_option")]
    api_key: Option<Option<String>>,
    max_sessions: Option<usize>,
    session_idle_secs: Option<u64>,
    queue_max: Option<usize>,
    queue_timeout_secs: Option<u64>,
    read_timeout_secs: Option<u64>,
}

impl UpstreamBody {
    /// The upstream these values describe, checked.
    fn to_upstream(
        &self,
        name: &str,
        id: Option<i64>,
        api_key: Option<String>,
    ) -> ApiResult<Upstream> {
        let u = Upstream {
            name: name.to_string(),
            base_url: self.base_url.trim().trim_end_matches('/').to_string(),
            api_key_env: None,
            max_sessions: self
                .max_sessions
                .unwrap_or_else(crate::config::default_sessions),
            session_idle_secs: self
                .session_idle_secs
                .unwrap_or_else(crate::config::default_idle),
            queue_max: self.queue_max.unwrap_or_else(crate::config::default_queue),
            queue_timeout_secs: self
                .queue_timeout_secs
                .unwrap_or_else(crate::config::default_queue_timeout),
            read_timeout_secs: self
                .read_timeout_secs
                .unwrap_or_else(crate::config::default_read_timeout),
            context_lengths: Default::default(),
            id,
            api_key,
        };
        u.check().map_err(ApiError::BadRequest)?;
        Ok(u)
    }

    /// The API key to store: None = unchanged, Some(None) = remove, Some(Some(..)) = set.
    fn key_change(&self, secret: &Secret) -> ApiResult<Option<Option<(String, String)>>> {
        Ok(match &self.api_key {
            None => None,
            Some(k) => {
                let k = k.as_deref().map(str::trim).filter(|k| !k.is_empty());
                if k.is_some_and(|k| k.len() > 4096 || k.chars().any(char::is_control)) {
                    return Err(ApiError::BadRequest("the API key looks invalid".into()));
                }
                Some(k.map(|k| (secret.encrypt(k), crate::crypto::hint(k))))
            }
        })
    }
}

fn write_of<'a>(
    u: &'a Upstream,
    api_key: Option<Option<(String, String)>>,
) -> db::UpstreamWrite<'a> {
    db::UpstreamWrite {
        name: &u.name,
        base_url: &u.base_url,
        api_key,
        max_sessions: u.max_sessions as i64,
        session_idle_secs: u.session_idle_secs as i64,
        queue_max: u.queue_max as i64,
        queue_timeout_secs: u.queue_timeout_secs as i64,
        read_timeout_secs: u.read_timeout_secs as i64,
    }
}

async fn create_upstream(
    _a: AdminUser,
    State(st): State<AppState>,
    Json(b): Json<UpstreamBody>,
) -> ApiResult<(StatusCode, Json<Value>)> {
    let name = b.name.as_deref().map(str::trim).unwrap_or("").to_string();
    let key = b.key_change(&st.secret)?;
    let plain = b
        .api_key
        .clone()
        .flatten()
        .map(|k| k.trim().to_string())
        .filter(|k| !k.is_empty());
    let mut u = b.to_upstream(&name, None, plain)?;
    if st.upstreams.get(&name).is_some() {
        return Err(ApiError::Conflict("an upstream with this name exists"));
    }
    let id = db::create_upstream(&st.pool, &write_of(&u, key), now())
        .await?
        .ok_or(ApiError::Conflict("an upstream with this name exists"))?;
    u.id = Some(id);
    st.upstreams.upsert(u.clone());
    crate::models::refresh_upstream(&st.http, &st.catalog, &u).await;
    let list = upstreams(_a, State(st)).await?;
    Ok((StatusCode::CREATED, list))
}

async fn update_upstream(
    _a: AdminUser,
    State(st): State<AppState>,
    Path(id): Path<i64>,
    Json(b): Json<UpstreamBody>,
) -> ApiResult<Json<Value>> {
    let row = db::get_upstream(&st.pool, id)
        .await?
        .ok_or(ApiError::NotFound)?;
    let key = b.key_change(&st.secret)?;
    let current = st
        .upstreams
        .get(&row.name)
        .and_then(|e| e.up.api_key.clone());
    let plain = match &key {
        None => current,
        Some(_) => b
            .api_key
            .clone()
            .flatten()
            .map(|k| k.trim().to_string())
            .filter(|k| !k.is_empty()),
    };
    let u = b.to_upstream(&row.name, Some(id), plain)?;
    if !db::update_upstream(&st.pool, id, &write_of(&u, key), now()).await? {
        return Err(ApiError::NotFound);
    }
    st.upstreams.upsert(u.clone());
    crate::models::refresh_upstream(&st.http, &st.catalog, &u).await;
    upstreams(_a, State(st)).await
}

async fn delete_upstream(
    _a: AdminUser,
    State(st): State<AppState>,
    Path(id): Path<i64>,
) -> ApiResult<StatusCode> {
    let row = db::get_upstream(&st.pool, id)
        .await?
        .ok_or(ApiError::NotFound)?;
    db::delete_upstream(&st.pool, id).await?;
    st.upstreams.remove(&row.name);
    st.catalog.write().unwrap().remove(&row.name);
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
struct ReleaseBody {
    upstream: String,
    session: String,
}

async fn release_slot(
    _a: AdminUser,
    State(st): State<AppState>,
    Json(b): Json<ReleaseBody>,
) -> ApiResult<StatusCode> {
    let entry = st.upstreams.get(&b.upstream).ok_or(ApiError::NotFound)?;
    if entry.slots.release(&b.session) {
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err(ApiError::Conflict(
            "the session is not holding an idle slot",
        ))
    }
}
