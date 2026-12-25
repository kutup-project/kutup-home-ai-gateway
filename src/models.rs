//! Model discovery: reads each upstream's /v1/models every minute and keeps the
//! model ids with their context length (vLLM `max_model_len`, or `context_length` /
//! `context_window` from other servers, or the configured value).

use std::collections::HashMap;
use std::sync::{Arc, RwLock};
use std::time::Duration;

use serde::Serialize;
use serde_json::Value;
use tracing::{debug, info, warn};

use crate::config::{Upstream, UpstreamKind};
use crate::upstreams::Registry;

#[derive(Debug, Clone, Serialize)]
pub struct ModelInfo {
    /// "upstream/model"
    pub id: String,
    pub upstream: String,
    pub model: String,
    pub context_length: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Default)]
pub struct UpstreamState {
    pub name: String,
    pub ok: bool,
    pub error: Option<String>,
    pub checked_at: Option<i64>,
    pub models: Vec<ModelInfo>,
}

pub type Catalog = Arc<RwLock<HashMap<String, UpstreamState>>>;

/// The upstream's API key: stored in the database (UI upstreams) or from `api_key_env`.
pub fn api_key(u: &Upstream) -> Option<String> {
    u.api_key
        .clone()
        .or_else(|| u.api_key_env.as_deref().and_then(|v| std::env::var(v).ok()))
        .filter(|k| !k.trim().is_empty())
}

/// Context length from one entry of an OpenAI-style model list.
pub fn context_of(entry: &Value) -> Option<i64> {
    [
        "max_model_len",
        "context_length",
        "context_window",
        "max_context_length",
    ]
    .iter()
    .find_map(|k| entry[*k].as_i64())
}

pub fn parse_models(u: &Upstream, body: &Value) -> Vec<ModelInfo> {
    let mut out: Vec<ModelInfo> = body["data"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|m| {
            let model = m["id"].as_str()?.to_string();
            let context_length = context_of(m).or_else(|| u.context_lengths.get(&model).copied());
            Some(ModelInfo {
                id: format!("{}/{model}", u.name),
                upstream: u.name.clone(),
                model,
                context_length,
            })
        })
        .collect();
    out.sort_by(|a, b| a.id.cmp(&b.id));
    out
}

fn tool_capabilities(u: &Upstream) -> Vec<ModelInfo> {
    let caps: &[&str] = match u.kind {
        UpstreamKind::Crawl => &["scrape", "search", "map", "crawl", "pdf"],
        UpstreamKind::Sandbox => &["run", "convert"],
        UpstreamKind::Openai => &[],
    };
    caps.iter()
        .map(|cap| ModelInfo {
            id: format!("{}/{cap}", u.name),
            upstream: u.name.clone(),
            model: (*cap).to_string(),
            context_length: None,
        })
        .collect()
}

async fn refresh_one(client: &reqwest::Client, u: &Upstream) -> UpstreamState {
    let checked_at = Some(crate::now());
    let base = u.base_url.trim_end_matches('/');
    if u.kind.is_tool() {
        let health_path = match u.kind {
            UpstreamKind::Crawl => "/health",
            UpstreamKind::Sandbox => "/healthz",
            UpstreamKind::Openai => unreachable!(),
        };
        let mut req = client
            .get(format!("{base}{health_path}"))
            .timeout(Duration::from_secs(10));
        if let Some(k) = api_key(u) {
            req = req.bearer_auth(k);
        }
        let result = async {
            let resp = req.send().await.map_err(|e| {
                if e.is_timeout() {
                    "timeout".to_string()
                } else {
                    "unreachable".to_string()
                }
            })?;
            if !resp.status().is_success() {
                return Err(format!("HTTP {}", resp.status().as_u16()));
            }
            Ok(())
        }
        .await;
        let models = tool_capabilities(u);
        return match result {
            Ok(()) => UpstreamState {
                name: u.name.clone(),
                ok: true,
                error: None,
                checked_at,
                models,
            },
            Err(e) => UpstreamState {
                name: u.name.clone(),
                ok: false,
                error: Some(e),
                checked_at,
                models,
            },
        };
    }

    let mut req = client
        .get(format!("{base}/models"))
        .timeout(Duration::from_secs(10));
    if let Some(k) = api_key(u) {
        req = req.bearer_auth(k);
    }
    let result = async {
        let resp = req.send().await.map_err(|e| {
            if e.is_timeout() {
                "timeout".to_string()
            } else {
                "unreachable".to_string()
            }
        })?;
        if !resp.status().is_success() {
            return Err(format!("HTTP {}", resp.status().as_u16()));
        }
        resp.json::<Value>()
            .await
            .map_err(|_| "invalid JSON".to_string())
    }
    .await;
    match result {
        Ok(body) => UpstreamState {
            name: u.name.clone(),
            ok: true,
            error: None,
            checked_at,
            models: parse_models(u, &body),
        },
        Err(e) => UpstreamState {
            name: u.name.clone(),
            ok: false,
            error: Some(e),
            checked_at,
            models: Vec::new(),
        },
    }
}

/// Refreshes one upstream now, keeping its last known models if it fails.
/// Logs only changes: the first failure (an upstream that is switched off on purpose would
/// otherwise log every minute) and the recovery.
pub async fn refresh_upstream(client: &reqwest::Client, catalog: &Catalog, u: &Upstream) {
    let mut state = refresh_one(client, u).await;
    let prev = catalog.read().unwrap().get(&u.name).cloned();
    let was_ok = prev.as_ref().map(|p| p.ok);
    if !state.ok {
        if was_ok == Some(false) {
            debug!(upstream = %u.name, error = ?state.error, "model list still failing");
        } else {
            warn!(upstream = %u.name, error = ?state.error, "model list failed; not logged again until the upstream is back");
        }
        if let Some(prev) = prev {
            state.models = prev.models;
        }
    } else if was_ok == Some(false) {
        info!(upstream = %u.name, models = state.models.len(), "upstream reachable again");
    }
    catalog.write().unwrap().insert(u.name.clone(), state);
}

/// Refreshes all upstreams now; drops entries of upstreams that were removed.
pub async fn refresh(registry: &Registry, client: &reqwest::Client, catalog: &Catalog) {
    let list = registry.list();
    for e in &list {
        refresh_upstream(client, catalog, &e.up).await;
    }
    catalog
        .write()
        .unwrap()
        .retain(|name, _| list.iter().any(|e| &e.up.name == name));
}

pub fn spawn_refresher(registry: Registry, client: reqwest::Client, catalog: Catalog) {
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(Duration::from_secs(15));
        loop {
            tick.tick().await;
            refresh(&registry, &client, &catalog).await;
        }
    });
}

/// First discovered model currently served by `upstream`, if any.
pub fn primary_model(catalog: &Catalog, upstream: &str) -> Option<ModelInfo> {
    catalog
        .read()
        .unwrap()
        .get(upstream)
        .and_then(|s| s.models.first().cloned())
}

/// All known models, in upstream order.
pub fn all(registry: &Registry, catalog: &Catalog) -> Vec<ModelInfo> {
    let cat = catalog.read().unwrap();
    registry
        .list()
        .iter()
        .filter_map(|e| cat.get(&e.up.name))
        .flat_map(|s| s.models.clone())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn reads_context_lengths() {
        let cfg = crate::config::parse(
            "allowed_origins=['https://x.example']\n[[upstream]]\nname='local'\nbase_url='http://h/v1'\ncontext_lengths={ 'B' = 4096 }\n",
        )
        .unwrap();
        let body = json!({ "data": [
            { "id": "model-a", "max_model_len": 262144 },
            { "id": "B" },
            { "id": "C", "context_length": 8192 },
            { "object": "model" }
        ]});
        let m = parse_models(&cfg.upstreams[0], &body);
        assert_eq!(
            m.iter()
                .map(|x| (x.id.as_str(), x.context_length))
                .collect::<Vec<_>>(),
            [
                ("local/B", Some(4096)),
                ("local/C", Some(8192)),
                ("local/model-a", Some(262_144)),
            ]
        );
    }
}
