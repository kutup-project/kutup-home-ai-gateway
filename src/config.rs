use std::collections::HashSet;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};

use anyhow::{Context, bail};
use serde::Deserialize;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    #[serde(default = "default_listen")]
    pub listen: SocketAddr,
    #[serde(default = "default_db")]
    pub db: PathBuf,
    /// Built admin frontend (web/dist). When unset only the APIs are served.
    pub static_dir: Option<PathBuf>,
    /// Origins allowed to make state-changing admin requests, e.g. "https://llm.example.com".
    pub allowed_origins: Vec<String>,
    #[serde(default = "yes")]
    pub cookie_secure: bool,
    #[serde(default = "default_session_days")]
    pub session_days: u32,
    /// Days of request log kept.
    #[serde(default = "default_retention")]
    pub log_retention_days: u32,
    /// Days stored prompts/responses are kept (keys with "store prompts and responses").
    #[serde(default = "default_body_retention")]
    pub body_retention_days: u32,
    /// Bytes of request and of response stored per request; longer content is cut.
    #[serde(default = "default_body_max")]
    pub body_max_bytes: usize,
    /// Key file for upstream API keys stored in the database (default: secret.key next to the db).
    pub secret_key_file: Option<PathBuf>,
    /// Upstreams from this file; more can be added in the admin UI.
    #[serde(rename = "upstream", default)]
    pub upstreams: Vec<Upstream>,
    /// "Sign in with Kutup" (kutup-home-accounts).
    pub oidc: Option<crate::oidc_client::OidcConfig>,
}

/// One inference server (vLLM, llama.cpp, another OpenAI-compatible API).
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Upstream {
    /// Prefix in model names: "local" -> "local/model-a".
    pub name: String,
    /// OpenAI-compatible base URL ending in /v1.
    pub base_url: String,
    /// Environment variable holding the upstream's API key (optional).
    pub api_key_env: Option<String>,
    /// Sessions served at the same time; others wait in the queue.
    #[serde(default = "default_sessions")]
    pub max_sessions: usize,
    /// A session keeps its slot until it has been idle this long.
    #[serde(default = "default_idle")]
    pub session_idle_secs: u64,
    /// Requests waiting for a slot before new ones are refused.
    #[serde(default = "default_queue")]
    pub queue_max: usize,
    /// How long a request may wait in the queue.
    #[serde(default = "default_queue_timeout")]
    pub queue_timeout_secs: u64,
    /// A response that sends nothing for this long fails.
    #[serde(default = "default_read_timeout")]
    pub read_timeout_secs: u64,
    /// Context length per model when the server does not report it ({ "model-a" = 262144 }).
    #[serde(default)]
    pub context_lengths: std::collections::HashMap<String, i64>,
    /// Database id for upstreams added in the admin UI (None = from the config file).
    #[serde(skip)]
    pub id: Option<i64>,
    /// API key of an upstream added in the admin UI (decrypted at load).
    #[serde(skip)]
    pub api_key: Option<String>,
}

/// Name rule for upstreams (it becomes the model prefix).
pub fn valid_upstream_name(name: &str) -> bool {
    (1..=48).contains(&name.len())
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
}

impl Upstream {
    /// Checks one upstream's values; the message is shown to the admin.
    pub fn check(&self) -> Result<(), String> {
        if !valid_upstream_name(&self.name) {
            return Err(format!(
                "upstream name {:?}: 1-48 letters, digits, '-', '_' or '.'",
                self.name
            ));
        }
        if !(self.base_url.starts_with("https://") || self.base_url.starts_with("http://"))
            || self.base_url.chars().any(char::is_whitespace)
        {
            return Err(format!(
                "upstream {}: base_url must be an http(s) URL",
                self.name
            ));
        }
        if self.max_sessions == 0 || self.max_sessions > 1000 {
            return Err(format!(
                "upstream {}: max_sessions must be 1-1000",
                self.name
            ));
        }
        if self.queue_max > 100_000
            || self.session_idle_secs > 86_400
            || self.queue_timeout_secs > 86_400
            || self.read_timeout_secs == 0
            || self.read_timeout_secs > 86_400
        {
            return Err(format!(
                "upstream {}: a time or queue value is out of range",
                self.name
            ));
        }
        Ok(())
    }
}

impl Config {
    fn validate(&self) -> anyhow::Result<()> {
        if self.allowed_origins.is_empty() {
            bail!("allowed_origins must list at least one origin");
        }
        for o in &self.allowed_origins {
            if !(o.starts_with("https://") || o.starts_with("http://")) || o.ends_with('/') {
                bail!(
                    "allowed origin {o:?} must look like https://host[:port] (no trailing slash)"
                );
            }
        }
        let mut names = HashSet::new();
        for u in &self.upstreams {
            if let Err(e) = u.check() {
                bail!("{e}");
            }
            if !names.insert(u.name.to_ascii_lowercase()) {
                bail!("duplicate upstream {:?}", u.name);
            }
        }
        if self.body_retention_days == 0 || self.body_max_bytes < 1024 {
            bail!("body_retention_days must be > 0 and body_max_bytes at least 1024");
        }
        if self.session_days == 0 || self.log_retention_days == 0 {
            bail!("session_days and log_retention_days must be > 0");
        }
        Ok(())
    }

    pub fn secret_key_path(&self) -> PathBuf {
        self.secret_key_file.clone().unwrap_or_else(|| {
            self.db
                .parent()
                .filter(|d| !d.as_os_str().is_empty())
                .map_or_else(|| PathBuf::from("secret.key"), |d| d.join("secret.key"))
        })
    }
}

pub fn parse(text: &str) -> anyhow::Result<Config> {
    let cfg: Config = toml::from_str(text)?;
    cfg.validate()?;
    Ok(cfg)
}

pub fn load(path: &Path) -> anyhow::Result<Config> {
    let text =
        std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
    parse(&text).with_context(|| format!("parsing {}", path.display()))
}

fn default_listen() -> SocketAddr {
    ([127, 0, 0, 1], 8095).into()
}
fn default_db() -> PathBuf {
    "/var/lib/kutup-ai-gateway/kutup-ai-gateway.db".into()
}
fn yes() -> bool {
    true
}
fn default_session_days() -> u32 {
    30
}
fn default_retention() -> u32 {
    90
}
fn default_body_retention() -> u32 {
    30
}
fn default_body_max() -> usize {
    1_000_000
}
pub fn default_sessions() -> usize {
    3
}
pub fn default_idle() -> u64 {
    600
}
pub fn default_queue() -> usize {
    50
}
pub fn default_queue_timeout() -> u64 {
    600
}
pub fn default_read_timeout() -> u64 {
    600
}

#[cfg(test)]
mod tests {
    use super::*;

    const OK: &str = r#"
        allowed_origins = ["https://llm.example.com"]
        [[upstream]]
        name = "local"
        base_url = "http://10.0.0.71:8080/v1"
        context_lengths = { "model-a" = 262144 }
    "#;

    #[test]
    fn parses_with_defaults() {
        let c = parse(OK).unwrap();
        let u = &c.upstreams[0];
        assert_eq!(
            (u.max_sessions, u.session_idle_secs, u.queue_max),
            (3, 600, 50)
        );
        assert_eq!(u.context_lengths["model-a"], 262_144);
    }

    #[test]
    fn rejects_bad_values() {
        assert!(parse(&OK.replace("local", "bad name")).is_err());
        assert!(parse(&OK.replace("http://10", "ftp://10")).is_err());
        assert!(
            parse(&format!(
                "{OK}\n[[upstream]]\nname='LOCAL'\nbase_url='http://x/v1'\n"
            ))
            .is_err()
        );
        assert!(
            parse(&OK.replace("context_lengths", "max_sessions = 0\ncontext_lengths")).is_err()
        );
    }
}
