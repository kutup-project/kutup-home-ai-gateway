use std::collections::HashSet;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};

use anyhow::{Context, bail};
use serde::{Deserialize, Serialize};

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
    /// Days an admin session lasts without being used.
    #[serde(default = "default_session_days")]
    pub session_days: u32,
    /// Reverse proxies in front of the gateway (addresses or CIDR networks). Only from these
    /// is `X-Forwarded-For` believed; it is used to count failed sign-ins per client.
    #[serde(default)]
    pub trusted_proxies: Vec<crate::client_ip::Net>,
    /// Days of request log kept.
    #[serde(default = "default_retention")]
    pub log_retention_days: u32,
    /// Days stored prompts/responses are kept (keys with "store prompts and responses").
    #[serde(default = "default_body_retention")]
    pub body_retention_days: u32,
    /// Bytes of request and of response stored per request; longer content is cut.
    #[serde(default = "default_body_max")]
    pub body_max_bytes: usize,
    /// Seconds a streaming client may take to accept the next piece of an answer; a client
    /// that stopped reading is disconnected after this and its request ends.
    #[serde(default = "default_client_write_timeout")]
    pub client_write_timeout_secs: u64,
    /// Largest non-streamed upstream response that is passed on (bytes).
    #[serde(default = "default_response_max")]
    pub response_max_bytes: usize,
    /// Seconds a connection may take to send a request's headers. Also closes connections
    /// that stay idle between requests for this long.
    #[serde(default = "default_header_read_timeout")]
    pub header_read_timeout_secs: u64,
    /// Seconds a request body may stall while it is being received.
    #[serde(default = "default_body_read_timeout")]
    pub body_read_timeout_secs: u64,
    /// Connections served at the same time; more wait in the listen backlog.
    #[serde(default = "default_max_connections")]
    pub max_connections: usize,
    /// Key file for upstream API keys stored in the database (default: secret.key next to the db).
    pub secret_key_file: Option<PathBuf>,
    /// Upstreams from this file; more can be added in the admin UI.
    #[serde(rename = "upstream", default)]
    pub upstreams: Vec<Upstream>,
    /// "Sign in with Kutup" (kutup-home-account).
    pub oidc: Option<kutup_home_oidc_client::OidcConfig>,
}

/// Kind of upstream server: OpenAI-compatible inference server (default) or a tool service.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum UpstreamKind {
    #[default]
    Openai,
    Crawl,
    Sandbox,
}

impl UpstreamKind {
    pub fn is_tool(self) -> bool {
        !matches!(self, Self::Openai)
    }
}

/// One inference server (vLLM, llama.cpp, another OpenAI-compatible API) or tool service.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Upstream {
    /// Prefix in model names: "local" -> "local/model-a".
    pub name: String,
    /// Upstream kind: "openai" (default), "crawl", or "sandbox".
    #[serde(default)]
    pub kind: UpstreamKind,
    /// Base URL (ending in /v1 for OpenAI-compatible upstreams, or root URL for tools).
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
    /// Auto-sleep after this many idle seconds via POST /sleep (0 = disabled).
    #[serde(default)]
    pub sleep_idle_secs: u64,
    /// vLLM sleep level (1 = offload to host RAM, 2 = discard weights).
    #[serde(default = "default_sleep_level")]
    pub sleep_level: u8,
    /// Optional mutual-exclusion group (e.g. "gpu0"): waking this upstream first puts awake
    /// siblings in the same group to sleep so they can safely share limited VRAM.
    #[serde(default)]
    pub sleep_group: Option<String>,
    /// Advertise `<name>/default` in `/v1/models` and route it to whichever model this
    /// upstream currently serves.
    #[serde(default)]
    pub default_alias: bool,
    /// Default reasoning effort (e.g. "low", "medium", "high", "xhigh") injected on
    /// chat/completions for models whose template supports it when the client omits one.
    #[serde(default)]
    pub default_reasoning_effort: Option<String>,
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

/// Why an upstream's values were refused (from the config file or the admin API).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UpstreamInvalid {
    Name,
    BaseUrl,
    MaxSessions,
    /// A time or queue value.
    OutOfRange,
}

impl UpstreamInvalid {
    /// English text, naming the upstream.
    pub fn text(self, name: &str) -> String {
        match self {
            Self::Name => format!("upstream name {name:?}: 1-48 letters, digits, '-', '_' or '.'"),
            Self::BaseUrl => format!("upstream {name}: base_url must be an http(s) URL"),
            Self::MaxSessions => format!("upstream {name}: max_sessions must be 1-1000"),
            Self::OutOfRange => format!("upstream {name}: a time or queue value is out of range"),
        }
    }
}

impl Upstream {
    /// Checks one upstream's values.
    pub fn check(&self) -> Result<(), UpstreamInvalid> {
        if !valid_upstream_name(&self.name) {
            return Err(UpstreamInvalid::Name);
        }
        if !(self.base_url.starts_with("https://") || self.base_url.starts_with("http://"))
            || self.base_url.chars().any(char::is_whitespace)
        {
            return Err(UpstreamInvalid::BaseUrl);
        }
        if self.max_sessions == 0 || self.max_sessions > 1000 {
            return Err(UpstreamInvalid::MaxSessions);
        }
        if self.queue_max > 100_000
            || self.session_idle_secs > 86_400
            || self.queue_timeout_secs > 86_400
            || self.read_timeout_secs == 0
            || self.read_timeout_secs > 86_400
        {
            return Err(UpstreamInvalid::OutOfRange);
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
                bail!("{}", e.text(&u.name));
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
        if self.client_write_timeout_secs == 0
            || self.header_read_timeout_secs == 0
            || self.body_read_timeout_secs == 0
        {
            bail!("client_write_timeout_secs, header_read_timeout_secs and body_read_timeout_secs must be > 0");
        }
        if self.response_max_bytes < 1024 || self.max_connections == 0 {
            bail!("response_max_bytes must be at least 1024 and max_connections > 0");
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
    // the setting has a new place; say so instead of "unknown field"
    if text.parse::<toml::Table>().is_ok_and(|t| t.contains_key("oidc_session_hours")) {
        bail!("oidc_session_hours moved into [oidc] as session_hours");
    }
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
fn default_client_write_timeout() -> u64 {
    120
}
fn default_response_max() -> usize {
    64 * 1024 * 1024
}
fn default_header_read_timeout() -> u64 {
    180
}
fn default_body_read_timeout() -> u64 {
    60
}
fn default_max_connections() -> usize {
    512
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
fn default_sleep_level() -> u8 {
    1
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
    fn global_defaults() {
        let c = parse(OK).unwrap();
        assert_eq!(c.listen, "127.0.0.1:8095".parse().unwrap());
        assert_eq!(c.session_days, 30);
        assert_eq!((c.log_retention_days, c.body_retention_days, c.body_max_bytes), (90, 30, 1_000_000));
        assert_eq!((c.client_write_timeout_secs, c.response_max_bytes), (120, 64 * 1024 * 1024));
        assert_eq!((c.header_read_timeout_secs, c.body_read_timeout_secs, c.max_connections), (180, 60, 512));
        assert!(c.cookie_secure && c.trusted_proxies.is_empty() && c.oidc.is_none() && c.static_dir.is_none());
        assert_eq!(c.secret_key_path(), PathBuf::from("/var/lib/kutup-ai-gateway/secret.key"));

        let c = parse(&format!("trusted_proxies = ['127.0.0.1', '10.0.0.0/24']\n{OK}")).unwrap();
        assert!(c.trusted_proxies[1].contains("10.0.0.9".parse().unwrap()));
        assert!(parse(&format!("trusted_proxies = ['proxy.example.com']\n{OK}")).is_err());
        // the lifetime of sessions that began with Kutup sign-in lives in [oidc] now
        let moved = parse(&format!("oidc_session_hours = 12\n{OK}")).unwrap_err().to_string();
        assert_eq!(moved, "oidc_session_hours moved into [oidc] as session_hours");
        assert!(parse(&format!("no_such_key = 1\n{OK}")).is_err());
    }

    /// The example file is what a new installation starts from: it must load, as it is and
    /// with every commented-out setting switched on.
    #[test]
    fn example_config_parses() {
        let example = include_str!("../config.example.toml");
        let c = parse(example).expect("config.example.toml");
        assert_eq!(c.upstreams.len(), 1);
        assert!(c.oidc.is_none());

        let all: String = example
            .lines()
            .map(|l| {
                let on = l.strip_prefix("# ").filter(|r| {
                    r.starts_with('[')
                        || r.split_once(" = ").is_some_and(|(k, _)| {
                            !k.is_empty() && k.chars().all(|c| c.is_ascii_lowercase() || c == '_')
                        })
                });
                format!("{}\n", on.unwrap_or(l))
            })
            .collect();
        let c = parse(&all).expect("config.example.toml with the optional settings switched on");
        let o = c.oidc.expect("[oidc] example");
        assert_eq!((o.admin_group.as_str(), o.session_hours), ("admins", 24));
        assert!(o.password_login && o.auto_create);
        assert!(!c.trusted_proxies.is_empty() && c.secret_key_file.is_some());
        assert!(c.upstreams[0].api_key_env.is_some() && !c.upstreams[0].context_lengths.is_empty());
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
