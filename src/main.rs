//! kutup-ai-gateway: an OpenAI-compatible gateway in front of inference servers.
//!
//! - /v1/*: chat/completions, completions, embeddings, models (virtual keys)
//! - session slots per upstream with a fair queue
//! - request log with usage, per-key limits
//! - /api/*: admin API for the static admin UI in `web/`
//!
//! Usage:
//!   kutup-ai-gateway [CONFIG]                               run
//!   kutup-ai-gateway create-admin USERNAME [CONFIG]         create an admin (prompts for the passphrase)
//!   kutup-ai-gateway reset-password USERNAME [CONFIG]       new passphrase, signed out everywhere
//!   kutup-ai-gateway link-oidc USERNAME SUBJECT [CONFIG]    link a local user to a sign-in provider account
//!   kutup-ai-gateway unlink-oidc USERNAME [CONFIG]          remove that link, signed out everywhere
//!
//! CONFIG defaults to $KUTUP_AI_GATEWAY_CONFIG, then /etc/kutup-ai-gateway/config.toml.

mod api;
mod auth;
mod client_ip;
mod config;
mod crypto;
mod db;
mod oidc_client;
mod error;
mod limits;
mod models;
mod proxy;
#[cfg(test)]
mod proxy_tests;
mod server;
mod slots;
mod upstreams;

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Context, bail};
use tokio::net::TcpListener;
use tokio::signal::unix::{SignalKind, signal};
use tracing::{info, warn};
use tracing_subscriber::EnvFilter;

pub fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or_default()
}

pub fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or_default()
}

const USAGE: &str = "usage: kutup-ai-gateway [CONFIG]
       kutup-ai-gateway create-admin USERNAME [CONFIG]
       kutup-ai-gateway reset-password USERNAME [CONFIG]
       kutup-ai-gateway link-oidc USERNAME SUBJECT [CONFIG]
       kutup-ai-gateway unlink-oidc USERNAME [CONFIG]
       kutup-ai-gateway --help | --version

CONFIG defaults to $KUTUP_AI_GATEWAY_CONFIG, then /etc/kutup-ai-gateway/config.toml.";

fn config_path(arg: Option<String>) -> PathBuf {
    arg.map(PathBuf::from)
        .or_else(|| std::env::var_os("KUTUP_AI_GATEWAY_CONFIG").map(PathBuf::from))
        .unwrap_or_else(|| "/etc/kutup-ai-gateway/config.toml".into())
}

/// A change to a local user, made from the command line.
enum UserCommand {
    CreateAdmin { password: String },
    ResetPassword { password: String },
    LinkOidc { subject: String },
    UnlinkOidc,
}

fn main() -> anyhow::Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let rt = || {
        tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
    };
    let arg = |i: usize| args.get(i).cloned();
    match args.first().map(String::as_str) {
        Some("-h" | "--help") => {
            println!("{USAGE}");
            Ok(())
        }
        Some("-V" | "--version") => {
            println!("kutup-ai-gateway {}", env!("CARGO_PKG_VERSION"));
            Ok(())
        }
        Some(cmd @ ("create-admin" | "reset-password" | "link-oidc" | "unlink-oidc")) => {
            let Some(username) = arg(1) else {
                bail!("{USAGE}");
            };
            let (command, path) = match cmd {
                "link-oidc" => {
                    let Some(subject) = arg(2).filter(|s| !s.trim().is_empty()) else {
                        bail!("{USAGE}");
                    };
                    (UserCommand::LinkOidc { subject }, arg(3))
                }
                "unlink-oidc" => (UserCommand::UnlinkOidc, arg(2)),
                "create-admin" => {
                    let password = prompt_new_password()?;
                    (UserCommand::CreateAdmin { password }, arg(2))
                }
                _ => {
                    let password = prompt_new_password()?;
                    (UserCommand::ResetPassword { password }, arg(2))
                }
            };
            rt()?.block_on(user_command(command, username, config_path(path)))
        }
        Some(other) if other.starts_with('-') => bail!("unknown option {other:?}\n{USAGE}"),
        _ => rt()?.block_on(serve(config_path(arg(0)))),
    }
}

fn prompt_new_password() -> anyhow::Result<String> {
    let p1 = rpassword::prompt_password("Passphrase: ")?;
    if let Err(e) = auth::check_new_password(&p1) {
        bail!("{e:?}");
    }
    let p2 = rpassword::prompt_password("Again: ")?;
    if p1 != p2 {
        bail!("passphrases do not match");
    }
    Ok(p1)
}

async fn user_command(command: UserCommand, username: String, path: PathBuf) -> anyhow::Result<()> {
    let cfg = config::load(&path)?;
    if auth::check_username(&username).is_err() {
        bail!("username: 1-32 characters, letters, digits, '.', '_' or '-'");
    }
    let pool = db::open(&cfg.db).await?;
    let existing = db::user_auth(&pool, &username).await?;
    let user = || existing.clone().with_context(|| format!("no user {username:?}"));
    match command {
        UserCommand::CreateAdmin { password } => {
            let hash = auth::hash_password(&password)?;
            db::create_user(&pool, &username, &hash, now())
                .await?
                .with_context(|| format!("user {username:?} already exists"))?;
            println!("admin {username:?} created");
        }
        UserCommand::ResetPassword { password } => {
            let user = user()?;
            let hash = auth::hash_password(&password)?;
            db::set_password(&pool, user.id, &hash, now()).await?;
            db::delete_user_sessions(&pool, user.id, None).await?;
            println!("passphrase of {username:?} reset; signed out everywhere");
        }
        UserCommand::LinkOidc { subject } => {
            let user = user()?;
            match db::link_oidc(&pool, user.id, subject.trim()).await? {
                Ok(()) => println!("{username:?} is linked to the account with subject {:?}", subject.trim()),
                Err(db::LinkError::InUse) => bail!("this account is linked to another local user"),
                Err(db::LinkError::AlreadyLinked) => {
                    bail!("{username:?} is linked to another account; run unlink-oidc first")
                }
                Err(db::LinkError::NoUser) => bail!("no user {username:?}"),
            }
        }
        UserCommand::UnlinkOidc => {
            let user = user()?;
            if db::unlink_oidc(&pool, user.id).await? {
                db::delete_user_sessions(&pool, user.id, None).await?;
                println!("{username:?} is no longer linked; signed out everywhere");
            } else {
                println!("{username:?} was not linked");
            }
        }
    }
    pool.close().await;
    Ok(())
}

async fn serve(path: PathBuf) -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| EnvFilter::new("kutup_ai_gateway=info,tower_http=warn")),
        )
        .init();

    let cfg = Arc::new(config::load(&path)?);
    let pool = db::open(&cfg.db)
        .await
        .with_context(|| format!("opening database {}", cfg.db.display()))?;
    if db::user_count(&pool).await? == 0 {
        warn!("no admins yet: create one with `kutup-ai-gateway create-admin USERNAME`");
    }
    let http = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(10))
        .user_agent(concat!("kutup-ai-gateway/", env!("CARGO_PKG_VERSION")))
        .build()?;

    let secret = Arc::new(
        crypto::Secret::load_or_create(&cfg.secret_key_path())
            .context("upstream key file (secret_key_file)")?,
    );
    // upstreams: the config file's, then those added in the admin UI
    let registry = upstreams::Registry::default();
    for u in &cfg.upstreams {
        registry.upsert(u.clone());
    }
    for row in db::list_upstreams(&pool).await? {
        if registry.get(&row.name).is_some() {
            warn!(upstream = %row.name, "an upstream in the database has the same name as one in the config file; using the config file's");
            continue;
        }
        match api::upstream_from_db(&row, &secret) {
            Ok(u) => registry.upsert(u),
            Err(e) => {
                warn!(upstream = %row.name, "cannot read the stored API key ({e}); upstream skipped")
            }
        }
    }
    if registry.list().is_empty() {
        warn!("no upstreams yet: add one in the admin UI (Models) or in the config file");
    }

    let catalog = models::Catalog::default();
    models::refresh(&registry, &http, &catalog).await;
    models::spawn_refresher(registry.clone(), http.clone(), catalog.clone());
    slots::spawn_ticker(registry.clone());

    // hourly housekeeping: expired admin sessions, old request log rows
    let (prune_pool, retention, body_retention) = (
        pool.clone(),
        i64::from(cfg.log_retention_days),
        i64::from(cfg.body_retention_days),
    );
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(Duration::from_secs(3600));
        loop {
            tick.tick().await;
            let _ = db::prune_sessions(&prune_pool, now()).await;
            match db::prune_bodies(&prune_pool, now_ms() - body_retention * 86_400_000).await {
                Ok(n) if n > 0 => info!(rows = n, "pruned stored prompts/responses"),
                Ok(_) => {}
                Err(e) => warn!("body prune failed: {e}"),
            }
            match db::prune_logs(&prune_pool, now_ms() - retention * 86_400_000).await {
                Ok(n) if n > 0 => info!(rows = n, "pruned request log"),
                Ok(_) => {}
                Err(e) => warn!("log prune failed: {e}"),
            }
        }
    });

    for e in registry.list() {
        let u = &e.up;
        info!(upstream = %u.name, base = %u.base_url, sessions = u.max_sessions, idle_s = u.session_idle_secs, from_ui = u.id.is_some(), "upstream");
    }
    let state = api::AppState {
        cfg: cfg.clone(),
        pool: pool.clone(),
        http,
        catalog,
        upstreams: registry,
        secret,
        limiter: Arc::default(),
        ledger: Arc::default(),
        oidc: match &cfg.oidc {
            Some(o) => Some(Arc::new(oidc_client::Oidc::new(o.clone(), &cfg.allowed_origins[0]).context("[oidc]")?)),
            None => None,
        },
    };
    let listener = TcpListener::bind(cfg.listen)
        .await
        .with_context(|| format!("binding {}", cfg.listen))?;
    info!(listen = %cfg.listen, config = %path.display(), "kutup-ai-gateway running");
    server::serve(listener, api::router(state), server::Limits::of(&cfg), shutdown()).await;
    pool.close().await;
    info!("stopped");
    Ok(())
}

async fn shutdown() {
    let mut term = signal(SignalKind::terminate()).expect("install SIGTERM handler");
    tokio::select! {
        _ = tokio::signal::ctrl_c() => {}
        _ = term.recv() => {}
    }
}
