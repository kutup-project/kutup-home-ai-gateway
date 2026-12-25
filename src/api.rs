use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::extract::{DefaultBodyLimit, Path, Query, State};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{any, get, post};
use axum::{Json, Router};
use kutup_home_oidc_client::{self as oidc_client, Link, LinkRefusal, Oidc};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::SqlitePool;
use tower_http::services::{ServeDir, ServeFile};
use tower_http::set_header::SetResponseHeaderLayer;
use tower_http::trace::TraceLayer;

use crate::auth::{self, AdminUser, CurrentUser, LoginLimiter};
use crate::client_ip::ClientIp;
use crate::config::{Config, Upstream, UpstreamInvalid, UpstreamKind};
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
    pub oidc: Option<Arc<Oidc>>,
}

impl AppState {
    pub fn session_secs(&self) -> i64 {
        i64::from(self.cfg.session_days) * 86_400
    }
}

pub fn router(st: AppState) -> Router {
    // the OpenAI- and Anthropic-compatible APIs (virtual keys)
    let v1 = Router::new()
        .route("/models", get(proxy::list_models))
        .route("/chat/completions", post(proxy::chat_completions))
        .route("/completions", post(proxy::completions))
        .route("/embeddings", post(proxy::embeddings))
        .route("/rerank", post(proxy::rerank))
        .route("/audio/speech", post(proxy::audio_speech))
        .route("/audio/transcriptions", post(proxy::audio_transcriptions))
        .route("/images/generations", post(proxy::images_generations))
        .route("/messages", post(proxy::messages))
        .route("/messages/count_tokens", post(proxy::messages_count_tokens))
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
        .route("/apps", get(my_apps))
        .route("/me/password", post(change_password))
        .route("/me/kutup-link", post(kutup_link_start))
        .route("/admins", get(list_admins).post(create_admin))
        .route("/admins/{id}", axum::routing::delete(delete_admin))
        .route(
            "/admins/{id}/kutup-link",
            axum::routing::put(admin_link_user).delete(admin_unlink_user),
        )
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
        .route("/upstreams/{name}/sleep", post(sleep_upstream))
        .route("/upstreams/{name}/wake", post(wake_upstream))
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

    // Tool upstreams (crawl + sandbox), authenticated with virtual keys (explicit opt-in)
    let crawl = Router::new()
        .route("/{*path}", any(proxy::crawl_proxy))
        .layer(DefaultBodyLimit::max(64 * 1024 * 1024));
    let sandbox = Router::new()
        .route("/{*path}", any(proxy::sandbox_proxy))
        .layer(DefaultBodyLimit::max(64 * 1024 * 1024));

    let mut app = Router::new()
        .nest("/v1", v1)
        .nest("/crawl", crawl)
        .nest("/sandbox", sandbox)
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
        "password": st.oidc.as_ref().is_none_or(|o| o.config().password_login),
        "kutup": st.oidc.as_ref().map(|o| o.config().label.clone()),
    }))
}

#[derive(Deserialize)]
struct NextQuery {
    next: Option<String>,
}

/// Redirects, setting or clearing cookies on the way.
fn redirect_with_cookies(to: &str, cookies: &[&str]) -> Response {
    let mut r = axum::response::Redirect::to(to).into_response();
    for c in cookies {
        if let Ok(v) = HeaderValue::from_str(c) {
            r.headers_mut().append(header::SET_COOKIE, v);
        }
    }
    r
}

/// "Sign in with Kutup": off to the account app. The sign-in is bound to this browser with the
/// state cookie; sign-ins in progress are bounded per client.
async fn kutup_login(
    State(st): State<AppState>,
    ip: ClientIp,
    Query(q): Query<NextQuery>,
) -> ApiResult<Response> {
    let Some(o) = &st.oidc else {
        return Err(ApiError::NotFound);
    };
    let next = oidc_client::safe_next(q.next.as_deref());
    Ok(match o.start(next, Some(&ip.key()), None).await {
        Ok(s) => redirect_with_cookies(
            &s.url,
            &[&oidc_client::state_cookie(&s.state, st.cfg.cookie_secure)],
        ),
        Err(e) => {
            tracing::warn!("Kutup sign-in unavailable: {e}");
            axum::response::Redirect::to("/?login_error=unavailable").into_response()
        }
    })
}

/// A signed-in user asks to link their local user to their account at the provider: answers
/// with the provider URL to go to. This is the only way a user links an existing local user
/// (an admin can do it by the account's subject); a sign-in never links by name. It is a POST
/// with the session cookie and an allowed Origin (see `CurrentUser`), so another site cannot
/// start it; the link itself happens in the callback.
async fn kutup_link_start(
    u: CurrentUser,
    State(st): State<AppState>,
    ip: ClientIp,
) -> ApiResult<Response> {
    let Some(o) = &st.oidc else {
        return Err(ApiError::NotFound);
    };
    if u.user.kutup_linked {
        return Err(link_refused(LinkRefusal::AlreadyLinked));
    }
    let link = Link {
        user_id: u.user.id,
        session: u.token_hash,
    };
    let s = o
        .start("/settings", Some(&ip.key()), Some(link))
        .await
        .map_err(|e| {
            tracing::warn!("Kutup sign-in unavailable: {e}");
            ApiError::unavailable(
                "kutup_unavailable",
                "the Kutup sign-in service is not reachable",
            )
        })?;
    let cookie = oidc_client::state_cookie(&s.state, st.cfg.cookie_secure);
    Ok(([(header::SET_COOKIE, cookie)], Json(json!({ "url": s.url }))).into_response())
}

#[derive(Deserialize)]
struct KutupCallback {
    code: Option<String>,
    state: Option<String>,
    error: Option<String>,
}

/// The provider's redirect back. The state cookie is cleared whatever the outcome.
async fn kutup_callback(
    State(st): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<KutupCallback>,
) -> ApiResult<Response> {
    let Some(o) = &st.oidc else {
        return Err(ApiError::NotFound);
    };
    let clear = oidc_client::clear_state_cookie(st.cfg.cookie_secure);
    let fail = |why: &str| Ok(redirect_with_cookies(&format!("/?login_error={why}"), &[&clear]));
    if q.error.is_some() {
        return fail("denied");
    }
    let (Some(code), Some(state)) = (q.code, q.state) else {
        tracing::warn!("Kutup sign-in failed: the callback has no code or no state");
        return fail("failed");
    };
    let cookie_state = oidc_client::state_from_cookies(
        headers
            .get_all(header::COOKIE)
            .iter()
            .filter_map(|v| v.to_str().ok()),
    );
    let done = match o.finish(&code, &state, cookie_state.as_deref()).await {
        Ok(x) => x,
        Err(e) => {
            tracing::warn!("Kutup sign-in failed: {e}");
            return fail("failed");
        }
    };
    let who = &done.identity;
    let now = now();

    // a signed-in user asked to link this account to their local user
    if let Some(link) = &done.link {
        // the session that asked must still be there, and still be that user's
        let asked_by = db::session_user(&st.pool, &link.session, now).await?;
        let outcome = if asked_by.is_none_or(|u| u.id != link.user_id) {
            Err(LinkRefusal::SessionEnded)
        } else if !who.allowed(o.config()) {
            Err(LinkRefusal::NotAllowed)
        } else {
            db::link_oidc(&st.pool, link.user_id, &who.subject).await?
        };
        let code = match outcome {
            Ok(()) => {
                tracing::info!(user_id = link.user_id, account = %who.username, sub = %who.subject, "local user linked to a Kutup account by its owner");
                LinkRefusal::LINKED
            }
            Err(why) => {
                tracing::info!(user_id = link.user_id, account = %who.username, sub = %who.subject, "linking refused: {}", why.message());
                why.code()
            }
        };
        return Ok(redirect_with_cookies(
            &format!("/settings?kutup_link={code}"),
            &[&clear],
        ));
    }

    let user_id = match db::oidc_user(&st.pool, who, o.config(), now).await? {
        Ok(id) => id,
        Err(why) => {
            // the subject is logged so that an admin can link the account
            tracing::info!(account = %who.username, sub = %who.subject, "Kutup sign-in refused: {}", why.reason());
            return fail(why.code());
        }
    };
    // a session that began here ends at a fixed time, so that group changes take effect; it
    // keeps the ID token for signing out at the provider
    let lifetime = o.config().session_secs();
    let max_age = st.session_secs().min(lifetime);
    let token = auth::new_token();
    db::touch_login(&st.pool, user_id, now).await?;
    db::create_session(
        &st.pool,
        &auth::hash_token(&token),
        user_id,
        now,
        now + max_age,
        Some(db::KutupSession {
            absolute_expires_at: now + lifetime,
            id_token: &done.id_token,
        }),
    )
    .await?;
    let cookie = auth::session_cookie(&token, max_age, st.cfg.cookie_secure);
    Ok(redirect_with_cookies(&done.next, &[&clear, &cookie]))
}

async fn login(
    State(st): State<AppState>,
    ip: ClientIp,
    headers: HeaderMap,
    Json(b): Json<LoginBody>,
) -> ApiResult<Response> {
    auth::check_origin(&Method::POST, &headers, &st.cfg.allowed_origins)?;
    if st.oidc.as_ref().is_some_and(|o| !o.config().password_login) {
        return Err(ApiError::forbidden("password_login_off", "sign in with Kutup"));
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

/// Ends the session. For a session that began with Kutup sign-in, `redirect` is where the
/// browser goes next to end the provider's session too; the ID token of the sign-in tells the
/// provider that the request comes from this app, so it does not ask the user again.
async fn logout(u: CurrentUser, State(st): State<AppState>) -> ApiResult<Response> {
    let id_token = db::delete_session(&st.pool, &u.token_hash).await?;
    let redirect = match (&st.oidc, id_token) {
        (Some(o), Some(t)) => o.end_session_url(&t).await,
        _ => None,
    };
    let cookie = auth::session_cookie("", 0, st.cfg.cookie_secure);
    Ok((
        [(header::SET_COOKIE, cookie)],
        Json(json!({ "redirect": redirect })),
    )
        .into_response())
}

/// The app switcher's list: what the linked account may open, as the sign-in provider says. It
/// does not matter how this session began. No link, no provider or no answer: no menu.
async fn my_apps(u: CurrentUser, State(st): State<AppState>) -> ApiResult<Json<kutup_home_oidc_client::Apps>> {
    let Some(oidc) = &st.oidc else { return Ok(Json(Default::default())) };
    let Some(subject) = db::user_oidc_subject(&st.pool, u.user.id).await? else { return Ok(Json(Default::default())) };
    Ok(Json(oidc.apps(&subject).await.unwrap_or_else(|e| {
        tracing::warn!("app switcher: {e}");
        Default::default()
    })))
}

async fn me(u: CurrentUser, State(st): State<AppState>) -> Json<Value> {
    // "Sign in with Kutup", when configured: its name and whether this user is linked to it
    let kutup = st
        .oidc
        .as_ref()
        .map(|o| json!({ "label": o.config().label, "linked": u.user.kutup_linked }));
    Json(json!({ "user": u.user, "kutup": kutup, "version": env!("CARGO_PKG_VERSION") }))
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
        .ok_or(ApiError::conflict("username_taken", "username is taken"))?;
    Ok(StatusCode::CREATED)
}

async fn delete_admin(
    AdminUser(me): AdminUser,
    State(st): State<AppState>,
    Path(id): Path<i64>,
) -> ApiResult<StatusCode> {
    if id == me.user.id {
        return Err(ApiError::conflict(
            "cannot_delete_self",
            "you cannot delete yourself",
        ));
    }
    if db::delete_user(&st.pool, id).await? {
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err(ApiError::NotFound)
    }
}

#[derive(Deserialize)]
struct LinkUserBody {
    /// The account's stable ID (`sub`) at the provider.
    subject: String,
}

/// Admins: link a local user to a Kutup account by its subject.
async fn admin_link_user(
    AdminUser(me): AdminUser,
    State(st): State<AppState>,
    Path(id): Path<i64>,
    Json(b): Json<LinkUserBody>,
) -> ApiResult<StatusCode> {
    if st.oidc.is_none() {
        return Err(ApiError::NotFound);
    }
    let subject = b.subject.trim();
    if subject.is_empty() || subject.chars().count() > 255 || subject.chars().any(char::is_control) {
        return Err(
            ApiError::bad("subject_invalid", "subject: 1-255 characters").param("max", 255),
        );
    }
    match db::link_oidc(&st.pool, id, subject).await? {
        Ok(()) => {
            tracing::info!(user_id = id, sub = %subject, admin = %me.user.username, "local user linked to a Kutup account by an admin");
            Ok(StatusCode::NO_CONTENT)
        }
        Err(why) => Err(link_refused(why)),
    }
}

/// A link refused by the sign-in client, as an API error with a code of this app.
fn link_refused(why: LinkRefusal) -> ApiError {
    let text = why.message();
    match why {
        LinkRefusal::NoSuchUser => ApiError::NotFound,
        LinkRefusal::AlreadyLinked => ApiError::conflict("kutup_already_linked", text),
        LinkRefusal::InUse => ApiError::conflict("kutup_in_use", text),
        LinkRefusal::NotAllowed => ApiError::conflict("kutup_not_allowed", text),
        LinkRefusal::SessionEnded => ApiError::conflict("kutup_session_ended", text),
    }
}

/// Admins: remove a user's link. Their sessions that began with Kutup sign-in end, and their
/// next Kutup sign-in is refused until they are linked again.
async fn admin_unlink_user(
    AdminUser(me): AdminUser,
    State(st): State<AppState>,
    Path(id): Path<i64>,
) -> ApiResult<StatusCode> {
    if st.oidc.is_none() {
        return Err(ApiError::NotFound);
    }
    if db::unlink_oidc(&st.pool, id).await? {
        tracing::info!(user_id = id, admin = %me.user.username, "Kutup account link removed by an admin");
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
        Err(ApiError::bad(
            "key_name_invalid",
            "key name: 1-64 characters, letters, digits, space, '.', '_' or '-'",
        )
        .param("max", 64))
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
        return Err(ApiError::bad("limits_negative", "limits cannot be negative"));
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
        Some(t) if t <= now() => Err(ApiError::bad(
            "expiry_past",
            "the expiry date must be in the future",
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
        .ok_or(ApiError::conflict("key_name_taken", "a key with this name exists"))?;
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
        return Err(ApiError::bad(
            "allowed_models_invalid",
            "allowed models must look like \"upstream/model\" or \"upstream/*\"",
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
            ApiError::conflict("key_name_taken", "a key with this name exists")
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
        "slots": st.upstreams.list().iter().map(|e| {
            let mut s = serde_json::to_value(e.slots.status()).unwrap_or_default();
            if let Some(obj) = s.as_object_mut() {
                obj.insert("kind".into(), json!(e.up.kind));
                obj.insert("sleeping".into(), json!(e.sleep.is_sleeping()));
                obj.insert("sleep_idle_secs".into(), json!(e.up.sleep_idle_secs));
            }
            s
        }).collect::<Vec<_>>(),
        "totals_24h": db::usage_totals_since(&st.pool, day).await?,
        "by_key_24h": db::usage_by_key(&st.pool, day).await?,
        "by_model_24h": db::usage_by_model(&st.pool, day).await?,
        "by_key_model_24h": db::usage_by_key_model(&st.pool, day).await?,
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
                "kind": u.kind,
                "base_url": u.base_url,
                "api_key_set": crate::models::api_key(u).is_some(),
                "api_key_hint": u.api_key.as_deref().map(crate::crypto::hint),
                "api_key_env": u.api_key_env,
                "max_sessions": u.max_sessions,
                "session_idle_secs": u.session_idle_secs,
                "queue_max": u.queue_max,
                "queue_timeout_secs": u.queue_timeout_secs,
                "read_timeout_secs": u.read_timeout_secs,
                "sleep_idle_secs": u.sleep_idle_secs,
                "sleeping": e.sleep.is_sleeping(),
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
        kind: UpstreamKind::Openai,
        base_url: row.base_url.clone(),
        api_key_env: None,
        max_sessions: row.max_sessions.max(1) as usize,
        session_idle_secs: row.session_idle_secs.max(0) as u64,
        queue_max: row.queue_max.max(0) as usize,
        queue_timeout_secs: row.queue_timeout_secs.max(0) as u64,
        read_timeout_secs: row.read_timeout_secs.max(1) as u64,
        context_lengths: Default::default(),
        sleep_idle_secs: 0,
        sleep_level: 1,
        sleep_group: None,
        default_alias: false,
        default_reasoning_effort: None,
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

/// An upstream's values refused, as an API error; `name` is the upstream's name.
fn upstream_invalid(why: UpstreamInvalid, name: &str) -> ApiError {
    let text = why.text(name);
    match why {
        UpstreamInvalid::Name => ApiError::bad("upstream_name_invalid", text).param("max", 48),
        UpstreamInvalid::BaseUrl => ApiError::bad("upstream_url_invalid", text),
        UpstreamInvalid::MaxSessions => ApiError::bad("upstream_sessions_invalid", text).param("max", 1000),
        UpstreamInvalid::OutOfRange => ApiError::bad("upstream_value_out_of_range", text),
    }
    .param("name", name)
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
            kind: UpstreamKind::Openai,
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
            sleep_idle_secs: 0,
            sleep_level: 1,
            sleep_group: None,
            default_alias: false,
            default_reasoning_effort: None,
            id,
            api_key,
        };
        u.check().map_err(|e| upstream_invalid(e, &u.name))?;
        Ok(u)
    }

    /// The API key to store: None = unchanged, Some(None) = remove, Some(Some(..)) = set.
    fn key_change(&self, secret: &Secret) -> ApiResult<Option<Option<(String, String)>>> {
        Ok(match &self.api_key {
            None => None,
            Some(k) => {
                let k = k.as_deref().map(str::trim).filter(|k| !k.is_empty());
                if k.is_some_and(|k| k.len() > 4096 || k.chars().any(char::is_control)) {
                    return Err(ApiError::bad(
                        "upstream_key_invalid",
                        "the API key looks invalid",
                    ));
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
        return Err(ApiError::conflict(
            "upstream_name_taken",
            "an upstream with this name exists",
        ));
    }
    let id = db::create_upstream(&st.pool, &write_of(&u, key), now())
        .await?
        .ok_or(ApiError::conflict(
            "upstream_name_taken",
            "an upstream with this name exists",
        ))?;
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

async fn sleep_upstream(
    _a: AdminUser,
    State(st): State<AppState>,
    Path(name): Path<String>,
) -> ApiResult<Json<Value>> {
    let e = st.upstreams.get(&name).ok_or(ApiError::NotFound)?;
    let changed = e
        .sleep
        .sleep_now(&st.http, &e.up)
        .await
        .map_err(|err| ApiError::unavailable("upstream_sleep_failed", err))?;
    Ok(Json(json!({
        "ok": true,
        "changed": changed,
        "sleeping": e.sleep.is_sleeping(),
    })))
}

async fn wake_upstream(
    _a: AdminUser,
    State(st): State<AppState>,
    Path(name): Path<String>,
) -> ApiResult<Json<Value>> {
    let e = st.upstreams.get(&name).ok_or(ApiError::NotFound)?;
    let changed = e
        .sleep
        .wake_now(&st.http, &e.up)
        .await
        .map_err(|err| ApiError::unavailable("upstream_sleep_failed", err))?;
    Ok(Json(json!({
        "ok": true,
        "changed": changed,
        "sleeping": e.sleep.is_sleeping(),
    })))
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
        Err(ApiError::conflict(
            "slot_not_idle",
            "the session is not holding an idle slot",
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::http::Request;
    use kutup_home_oidc_client::testing::FakeProvider;
    use tower::ServiceExt as _;

    const ORIGIN: &str = "https://llm.example.com";

    struct App {
        router: Router,
        st: AppState,
        provider: FakeProvider,
    }

    /// The gateway with "Sign in with Kutup" against a provider inside the test process.
    async fn app(oidc: impl FnOnce(&mut oidc_client::OidcConfig)) -> App {
        let provider = FakeProvider::start().await;
        let mut oidc_cfg = provider.config("ai-gateway");
        oidc(&mut oidc_cfg);
        let cfg = crate::config::parse(&format!("allowed_origins = ['{ORIGIN}']")).unwrap();
        let st = AppState {
            cfg: Arc::new(cfg),
            pool: db::test_pool().await,
            http: reqwest::Client::new(),
            catalog: Default::default(),
            upstreams: Default::default(),
            secret: Arc::new(Secret::test()),
            limiter: Arc::default(),
            ledger: Arc::default(),
            oidc: Some(Arc::new(Oidc::new(oidc_cfg, ORIGIN).unwrap())),
        };
        App {
            router: router(st.clone()),
            st,
            provider,
        }
    }

    impl App {
        async fn send(&self, method: Method, uri: &str, cookie: Option<&str>, body: Option<Value>) -> Response {
            let mut req = Request::builder().method(method).uri(uri).header(header::ORIGIN, ORIGIN);
            if let Some(c) = cookie {
                req = req.header(header::COOKIE, c);
            }
            let body = match body {
                Some(v) => {
                    req = req.header(header::CONTENT_TYPE, "application/json");
                    Body::from(v.to_string())
                }
                None => Body::empty(),
            };
            self.router.clone().oneshot(req.body(body).unwrap()).await.unwrap()
        }

        async fn get(&self, uri: &str, cookie: Option<&str>) -> Response {
            self.send(Method::GET, uri, cookie, None).await
        }

        /// The browser's part of a sign-in: to the provider and back to the callback.
        async fn through_provider(&self, started: &Response, authorize_url: &str) -> Response {
            let state_cookie = cookie_pair(started, oidc_client::STATE_COOKIE).expect("state cookie");
            let back = self.provider.authorize(authorize_url);
            self.get(
                &format!("/auth/kutup/callback?code={}&state={}", back.code, back.state),
                Some(&state_cookie),
            )
            .await
        }

        /// Signs in with Kutup as the account the provider has signed in; the session cookie.
        async fn sign_in(&self) -> Result<String, String> {
            let r = self.get("/auth/kutup/login?next=%2Fkeys", None).await;
            let url = location(&r).to_string();
            let r = self.through_provider(&r, &url).await;
            cookie_pair(&r, auth::COOKIE).ok_or_else(|| location(&r).to_string())
        }

        /// A local user with a passphrase session.
        async fn local_user(&self, name: &str) -> (i64, String) {
            let id = db::create_user(&self.st.pool, name, "hash", 1).await.unwrap().unwrap();
            let token = auth::new_token();
            db::create_session(&self.st.pool, &auth::hash_token(&token), id, now(), now() + 600, None).await.unwrap();
            (id, format!("{}={token}", auth::COOKIE))
        }

        /// Starts linking from Settings and goes through the provider; where the browser lands.
        async fn link(&self, session: &str) -> String {
            let r = self.send(Method::POST, "/api/me/kutup-link", Some(session), None).await;
            assert_eq!(r.status(), StatusCode::OK);
            let state = cookie_pair(&r, oidc_client::STATE_COOKIE).expect("state cookie");
            let url = json_body(r).await["url"].as_str().unwrap().to_string();
            let back = self.provider.authorize(&url);
            let r = self.get(&format!("/auth/kutup/callback?code={}&state={}", back.code, back.state), Some(&state)).await;
            assert!(cookie_pair(&r, auth::COOKIE).is_none(), "linking starts no session");
            location(&r).to_string()
        }
    }

    fn location(r: &Response) -> &str {
        r.headers().get(header::LOCATION).expect("a redirect").to_str().unwrap()
    }

    fn set_cookies(r: &Response) -> Vec<&str> {
        r.headers().get_all(header::SET_COOKIE).iter().map(|v| v.to_str().unwrap()).collect()
    }

    /// `name=value` of a cookie the response sets (not one it clears).
    fn cookie_pair(r: &Response, name: &str) -> Option<String> {
        set_cookies(r)
            .iter()
            .filter_map(|c| c.split(';').next())
            .find(|p| p.split_once('=').is_some_and(|(k, v)| k == name && !v.is_empty()))
            .map(str::to_string)
    }

    async fn json_body(r: Response) -> Value {
        let bytes = axum::body::to_bytes(r.into_body(), 1 << 20).await.unwrap();
        serde_json::from_slice(&bytes).unwrap()
    }

    #[tokio::test]
    async fn app_switcher() {
        let app = app(|_| {}).await;
        assert_eq!(app.get("/api/apps", None).await.status(), StatusCode::UNAUTHORIZED);
        // not linked: no menu, and the provider is not asked
        let (id, session) = app.local_user("carol").await;
        app.provider.set_apps("sub-carol", json!([{"id": "ai-gateway", "name": "This app", "url": ORIGIN, "kind": "oidc", "icon": null}]));
        let empty = json_body(app.get("/api/apps", Some(&session)).await).await;
        assert_eq!((empty, app.provider.apps_requests()), (json!({"current": "", "apps": []}), 0));
        // linked: the list, also for this passphrase session
        db::link_oidc(&app.st.pool, id, "sub-carol").await.unwrap().unwrap();
        let menu = json_body(app.get("/api/apps", Some(&session)).await).await;
        assert_eq!((menu["current"].as_str(), menu["apps"][0]["id"].as_str()), (Some("ai-gateway"), Some("ai-gateway")));
        // a provider that cannot answer costs the menu, not the request
        let (other, session) = app.local_user("dave").await;
        db::link_oidc(&app.st.pool, other, "sub-dave").await.unwrap().unwrap();
        app.provider.set_apps("sub-dave", Value::Null);
        let r = app.get("/api/apps", Some(&session)).await;
        assert_eq!(r.status(), StatusCode::OK);
        assert_eq!(json_body(r).await, json!({"current": "", "apps": []}));
    }

    #[tokio::test]
    async fn kutup_sign_in_session_and_sign_out() {
        let app = app(|_| {}).await;
        let r = app.get("/auth/kutup/login?next=%2Fkeys", None).await;
        assert_eq!(r.status(), StatusCode::SEE_OTHER);
        let url = location(&r).to_string();
        assert!(url.starts_with(&format!("{}/oauth2/authorize?", app.provider.issuer())));
        assert!(url.contains("redirect_uri=https%3A%2F%2Fllm.example.com%2Fauth%2Fkutup%2Fcallback"));
        let cookies = set_cookies(&r);
        assert_eq!(cookies.len(), 1);
        for attr in ["kutup_oidc_state=", "HttpOnly", "SameSite=Lax", "Path=/auth/kutup", "; Secure"] {
            assert!(cookies[0].contains(attr), "{attr}: {}", cookies[0]);
        }

        let r = app.through_provider(&r, &url).await;
        assert_eq!(location(&r), "/keys");
        assert!(set_cookies(&r).iter().any(|c| c.starts_with("kutup_oidc_state=;") && c.contains("Max-Age=0")));
        let session = cookie_pair(&r, auth::COOKIE).expect("session cookie");
        let max_age = format!("Max-Age={}", 24 * 3600);
        assert!(set_cookies(&r).iter().any(|c| c.starts_with(auth::COOKIE) && c.contains(&max_age)), "the cookie lives as long as the session may");

        // a new local user, linked by subject, admin by group; the session has a fixed end
        let me = json_body(app.get("/api/me", Some(&session)).await).await;
        assert_eq!(me["user"]["username"], "alice");
        assert_eq!(me["kutup"], json!({ "label": "Kutup Home", "linked": true }));
        assert!(me["user"].get("kutup_linked").is_none() && me["user"].get("oidc_linked").is_none());
        let token_hash = auth::hash_token(session.split_once('=').unwrap().1);
        let s = db::session_user(&app.st.pool, &token_hash, now()).await.unwrap().unwrap();
        assert!(s.is_admin && s.kutup_linked);
        assert!(s.absolute_expires_at.is_some_and(|t| (t - now() - 24 * 3600).abs() < 60));
        let admins = json_body(app.get("/api/admins", Some(&session)).await).await;
        assert_eq!(admins[0]["kutup_linked"], true);

        // signing out ends the session here and sends the browser to the provider with the ID token
        let r = app.send(Method::POST, "/api/logout", Some(&session), None).await;
        assert_eq!(r.status(), StatusCode::OK);
        assert!(set_cookies(&r).iter().any(|c| c.starts_with(auth::COOKIE) && c.contains("Max-Age=0")));
        let redirect = json_body(r).await["redirect"].as_str().expect("redirect").to_string();
        assert!(redirect.starts_with(&format!("{}/oauth2/logout?id_token_hint=ey", app.provider.issuer())), "{redirect}");
        assert!(redirect.contains("client_id=ai-gateway"));
        assert!(redirect.ends_with("post_logout_redirect_uri=https%3A%2F%2Fllm.example.com%2F"), "{redirect}");
        assert_eq!(app.get("/api/me", Some(&session)).await.status(), StatusCode::UNAUTHORIZED);

        // a passphrase session has no provider session to end
        let (_, pw) = app.local_user("bob").await;
        let r = app.send(Method::POST, "/api/logout", Some(&pw), None).await;
        assert_eq!(r.status(), StatusCode::OK);
        assert_eq!(json_body(r).await, json!({ "redirect": null }));
    }

    #[tokio::test]
    async fn kutup_sign_in_is_bound_to_the_browser() {
        let app = app(|_| {}).await;
        // hostile `next` values neither panic nor leave the site (tab, newline, backslash, //)
        for next in ["%2F%09%2Fevil.example", "%2F%0A%2Fevil.example", "%2F%5Cevil.example", "%2F%2Fevil.example", "https%3A%2F%2Fevil.example"] {
            let r = app.get(&format!("/auth/kutup/login?next={next}"), None).await;
            assert_eq!(r.status(), StatusCode::SEE_OTHER, "{next}");
            let url = location(&r).to_string();
            let r = app.through_provider(&r, &url).await;
            assert_eq!(location(&r), "/", "{next}");
        }
        assert_eq!(db::user_count(&app.st.pool).await.unwrap(), 1);

        // the callback without the cookie, or with another one, fails and clears the cookie
        let r = app.get("/auth/kutup/login", None).await;
        let back = app.provider.authorize(location(&r));
        let callback = format!("/auth/kutup/callback?code={}&state={}", back.code, back.state);
        for c in [None, Some("kutup_oidc_state=somethingelse")] {
            let r = app.get(&callback, c).await;
            assert_eq!(location(&r), "/?login_error=failed");
            assert!(set_cookies(&r).iter().any(|c| c.starts_with("kutup_oidc_state=;") && c.contains("Max-Age=0")));
            assert!(cookie_pair(&r, auth::COOKIE).is_none(), "no session");
        }
        // which did not use up the sign-in of the browser that started it
        let own = cookie_pair(&r, oidc_client::STATE_COOKIE).unwrap();
        assert_eq!(location(&app.get(&callback, Some(&own)).await), "/");
        // and a callback is good once
        assert_eq!(location(&app.get(&callback, Some(&own)).await), "/?login_error=failed");
        assert_eq!(location(&app.get("/auth/kutup/callback?error=access_denied", None).await), "/?login_error=denied");
        assert_eq!(location(&app.get("/auth/kutup/callback?state=x", None).await), "/?login_error=failed");
    }

    #[tokio::test]
    async fn kutup_sign_in_refusals() {
        // a local user with the account's name is not taken over
        let app = app(|_| {}).await;
        let (alice, _) = app.local_user("alice").await;
        assert_eq!(app.sign_in().await.unwrap_err(), "/?login_error=username_taken");
        // an admin links the account by its subject: from then on it signs in as that user
        db::link_oidc(&app.st.pool, alice, "sub-alice").await.unwrap().unwrap();
        assert!(app.sign_in().await.is_ok());
        assert_eq!(db::user_count(&app.st.pool).await.unwrap(), 1);
        app.provider.sign_in_as("sub-x", "not a name", &[]);
        assert_eq!(app.sign_in().await.unwrap_err(), "/?login_error=username_invalid");

        let closed = self::app(|c| c.auto_create = false).await;
        assert_eq!(closed.sign_in().await.unwrap_err(), "/?login_error=not_linked");
        let family = self::app(|c| c.allowed_groups = vec!["family".into()]).await;
        assert_eq!(family.sign_in().await.unwrap_err(), "/?login_error=denied");
        assert_eq!(db::user_count(&family.st.pool).await.unwrap(), 0);

        // admin_group = "": the provider's groups do not change admin rights here
        let local_roles = self::app(|c| c.admin_group = String::new()).await;
        let session = local_roles.sign_in().await.unwrap();
        let s = db::session_user(&local_roles.st.pool, &auth::hash_token(session.split_once('=').unwrap().1), now()).await.unwrap().unwrap();
        assert!(!s.is_admin, "a new user is no admin, whatever the groups say");
    }

    #[tokio::test]
    async fn linking_from_settings() {
        let app = app(|_| {}).await;
        let (alice, session) = app.local_user("alice").await;

        // needs the session and an allowed origin
        let post = |cookie: Option<&str>, origin: Option<&'static str>| {
            let mut req = Request::builder().method(Method::POST).uri("/api/me/kutup-link");
            if let Some(c) = cookie {
                req = req.header(header::COOKIE, c);
            }
            if let Some(o) = origin {
                req = req.header(header::ORIGIN, o);
            }
            app.router.clone().oneshot(req.body(Body::empty()).unwrap())
        };
        assert_eq!(post(None, Some(ORIGIN)).await.unwrap().status(), StatusCode::UNAUTHORIZED);
        assert_eq!(post(Some(&session), Some("https://evil.example")).await.unwrap().status(), StatusCode::FORBIDDEN);
        assert_eq!(post(Some(&session), None).await.unwrap().status(), StatusCode::FORBIDDEN);
        assert_eq!(app.get("/auth/kutup/login?link=1", Some(&session)).await.status(), StatusCode::SEE_OTHER, "a plain sign-in, no link");

        // not linked yet
        let me = json_body(app.get("/api/me", Some(&session)).await).await;
        assert_eq!(me["kutup"], json!({ "label": "Kutup Home", "linked": false }));

        // the session that asked ends before the callback: nothing is linked
        let (carol, ending) = app.local_user("carol").await;
        let r = app.send(Method::POST, "/api/me/kutup-link", Some(&ending), None).await;
        let state = cookie_pair(&r, oidc_client::STATE_COOKIE).unwrap();
        let back = app.provider.authorize(json_body(r).await["url"].as_str().unwrap());
        db::delete_user_sessions(&app.st.pool, carol, None).await.unwrap();
        let r = app.get(&format!("/auth/kutup/callback?code={}&state={}", back.code, back.state), Some(&state)).await;
        assert_eq!(location(&r), "/settings?kutup_link=failed");

        // linked: the account now signs in as alice
        assert_eq!(app.link(&session).await, "/settings?kutup_link=linked");
        let me = json_body(app.get("/api/me", Some(&session)).await).await;
        assert_eq!(me["kutup"]["linked"], true);
        let sso = app.sign_in().await.unwrap();
        assert_eq!(json_body(app.get("/api/me", Some(&sso)).await).await["user"]["id"], alice);
        // once linked there is nothing to start
        let r = app.send(Method::POST, "/api/me/kutup-link", Some(&session), None).await;
        assert_eq!(r.status(), StatusCode::CONFLICT);
        let body = json_body(r).await;
        assert_eq!((body["error"].as_str(), body["code"].as_str()), (Some("this user is already linked to a Kutup account"), Some("kutup_already_linked")));

        // the same account cannot be linked to a second user
        let (_, bob) = app.local_user("bob").await;
        assert_eq!(app.link(&bob).await, "/settings?kutup_link=in_use");

        // an account that may not use the app cannot be linked either
        let family = self::app(|c| c.allowed_groups = vec!["family".into()]).await;
        let (_, session) = family.local_user("alice").await;
        assert_eq!(family.link(&session).await, "/settings?kutup_link=denied");
    }

    #[tokio::test]
    async fn admins_link_and_unlink_users() {
        let app = app(|_| {}).await;
        let (_, admin) = app.local_user("root").await;
        let (alice, _) = app.local_user("alice").await;
        let (bob, _) = app.local_user("bob").await;
        let uri = |id: i64| format!("/api/admins/{id}/kutup-link");
        let put = async |id: i64, subject: &str| app.send(Method::PUT, &uri(id), Some(&admin), Some(json!({ "subject": subject }))).await;

        assert_eq!(app.send(Method::PUT, &uri(alice), None, Some(json!({ "subject": "sub-alice" }))).await.status(), StatusCode::UNAUTHORIZED);
        for bad in ["", "  ", "a\nb", &"x".repeat(256)] {
            assert_eq!(put(alice, bad).await.status(), StatusCode::BAD_REQUEST, "{bad:?}");
        }
        assert_eq!(put(999, "sub-alice").await.status(), StatusCode::NOT_FOUND);
        assert_eq!(put(alice, " sub-alice ").await.status(), StatusCode::NO_CONTENT);
        assert_eq!(put(alice, "sub-alice").await.status(), StatusCode::NO_CONTENT, "the same link again is fine");
        let r = put(alice, "sub-other").await;
        assert_eq!(r.status(), StatusCode::CONFLICT);
        let body = json_body(r).await;
        assert_eq!((body["error"].as_str(), body["code"].as_str()), (Some("this user is already linked to a Kutup account"), Some("kutup_already_linked")));
        let r = put(bob, "sub-alice").await;
        assert_eq!(r.status(), StatusCode::CONFLICT);
        let body = json_body(r).await;
        assert_eq!((body["error"].as_str(), body["code"].as_str()), (Some("that Kutup account is linked to another user"), Some("kutup_in_use")));

        // the linked account signs in as alice; unlinking ends that session and the sign-in
        let sso = app.sign_in().await.unwrap();
        assert_eq!(json_body(app.get("/api/me", Some(&sso)).await).await["user"]["id"], alice);
        assert_eq!(app.send(Method::DELETE, &uri(alice), Some(&admin), None).await.status(), StatusCode::NO_CONTENT);
        assert_eq!(app.get("/api/me", Some(&sso)).await.status(), StatusCode::UNAUTHORIZED);
        assert_eq!(app.sign_in().await.unwrap_err(), "/?login_error=username_taken");
        assert_eq!(app.send(Method::DELETE, &uri(alice), Some(&admin), None).await.status(), StatusCode::NOT_FOUND);
        assert_eq!(app.send(Method::DELETE, &uri(999), Some(&admin), None).await.status(), StatusCode::NOT_FOUND);

        // without [oidc] there is nothing to link to
        let mut st = app.st.clone();
        st.oidc = None;
        let plain = router(st);
        for (method, uri) in [(Method::PUT, uri(alice)), (Method::DELETE, uri(alice)), (Method::POST, "/api/me/kutup-link".to_string())] {
            let req = Request::builder().method(method).uri(uri).header(header::ORIGIN, ORIGIN).header(header::COOKIE, &admin).header(header::CONTENT_TYPE, "application/json");
            let r = plain.clone().oneshot(req.body(Body::from(r#"{"subject":"s"}"#)).unwrap()).await.unwrap();
            assert_eq!(r.status(), StatusCode::NOT_FOUND);
        }
        let r = plain.oneshot(Request::get("/api/me").header(header::COOKIE, &admin).body(Body::empty()).unwrap()).await.unwrap();
        assert_eq!(json_body(r).await["kutup"], Value::Null);
    }

    #[tokio::test]
    async fn a_provider_that_is_not_there() {
        let app = app(|c| c.issuer = "http://127.0.0.1:9".into()).await;
        assert_eq!(location(&app.get("/auth/kutup/login", None).await), "/?login_error=unavailable");
        let (_, session) = app.local_user("alice").await;
        let r = app.send(Method::POST, "/api/me/kutup-link", Some(&session), None).await;
        assert_eq!(r.status(), StatusCode::SERVICE_UNAVAILABLE);
        let body = json_body(r).await;
        assert_eq!((body["error"].as_str(), body["code"].as_str()), (Some("the Kutup sign-in service is not reachable"), Some("kutup_unavailable")));
    }
}
