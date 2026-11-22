#![allow(dead_code)] // shared module: not every app uses every part
//! "Sign in with Kutup": an OpenID Connect client for kutup-home-accounts (or any OIDC provider
//! that signs ID tokens with ES256). Shared, unchanged, by the kutup-home apps.
//!
//! Flow: `start()` → provider's authorize URL (state, nonce, PKCE S256) → provider redirects to
//! `<public url>/auth/kutup/callback` → `finish()` exchanges the code (client_secret_basic),
//! verifies the ID token (signature via JWKS, iss, aud, exp, nonce) and returns the claims.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use anyhow::{Context, anyhow, bail};
use base64::Engine as _;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use p256::ecdsa::signature::Verifier as _;
use p256::ecdsa::{Signature, VerifyingKey};
use rand_core::{OsRng, RngCore};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use tokio::sync::RwLock;

fn yes() -> bool {
    true
}
fn default_admin_group() -> Option<String> {
    Some("admins".into())
}

/// `[oidc]` in the app's config.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OidcConfig {
    /// e.g. "https://accounts.example.com"
    pub issuer: String,
    pub client_id: String,
    /// File holding the client secret (systemd LoadCredential path recommended).
    pub client_secret_file: PathBuf,
    /// Button label on the sign-in page.
    #[serde(default = "default_label")]
    pub label: String,
    /// Keep the username + passphrase form as well.
    #[serde(default = "yes")]
    pub password_login: bool,
    /// Create a local user on first sign-in (else only existing usernames can sign in).
    #[serde(default = "yes")]
    pub auto_create: bool,
    /// Members of this group are admins here (synced at each sign-in); null = leave as is.
    #[serde(default = "default_admin_group")]
    pub admin_group: Option<String>,
    /// Only members of these groups may sign in (empty = everyone the provider lets through).
    #[serde(default)]
    pub allowed_groups: Vec<String>,
}

fn default_label() -> String {
    "Kutup Home".into()
}

#[derive(Debug, Clone, Default)]
pub struct Claims {
    pub sub: String,
    pub username: String,
    pub name: Option<String>,
    pub email: Option<String>,
    pub groups: Vec<String>,
}

impl Claims {
    pub fn is_admin(&self, cfg: &OidcConfig) -> Option<bool> {
        cfg.admin_group.as_ref().map(|g| self.groups.iter().any(|x| x == g))
    }
    pub fn allowed(&self, cfg: &OidcConfig) -> bool {
        cfg.allowed_groups.is_empty() || cfg.allowed_groups.iter().any(|g| self.groups.contains(g))
    }
}

#[derive(Debug, Clone, Deserialize)]
struct Discovery {
    issuer: String,
    authorization_endpoint: String,
    token_endpoint: String,
    jwks_uri: String,
    end_session_endpoint: Option<String>,
}

struct Meta {
    d: Discovery,
    keys: HashMap<String, VerifyingKey>,
    fetched: Instant,
}

struct Pending {
    verifier: String,
    nonce: String,
    next: String,
    created: Instant,
}

pub struct Oidc {
    pub cfg: OidcConfig,
    secret: String,
    redirect_uri: String,
    http: reqwest::Client,
    meta: RwLock<Option<Meta>>,
    pending: Mutex<HashMap<String, Pending>>,
}

fn random_b64(n: usize) -> String {
    let mut b = vec![0u8; n];
    OsRng.fill_bytes(&mut b);
    URL_SAFE_NO_PAD.encode(b)
}

/// Only local paths are allowed as the place to land after sign-in.
pub fn safe_next(next: Option<&str>) -> String {
    match next {
        Some(n) if n.starts_with('/') && !n.starts_with("//") && !n.starts_with("/\\") && n.len() < 2048 => n.to_string(),
        _ => "/".into(),
    }
}

impl Oidc {
    pub fn new(cfg: OidcConfig, public_url: &str) -> anyhow::Result<Oidc> {
        let secret = std::fs::read_to_string(&cfg.client_secret_file)
            .with_context(|| format!("reading OIDC client secret {}", cfg.client_secret_file.display()))?
            .trim()
            .to_string();
        if secret.is_empty() {
            bail!("OIDC client secret file is empty");
        }
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(10))
            .redirect(reqwest::redirect::Policy::none())
            .user_agent(concat!(env!("CARGO_PKG_NAME"), "/", env!("CARGO_PKG_VERSION")))
            .build()?;
        Ok(Oidc {
            redirect_uri: format!("{}/auth/kutup/callback", public_url.trim_end_matches('/')),
            cfg,
            secret,
            http,
            meta: RwLock::new(None),
            pending: Mutex::new(HashMap::new()),
        })
    }

    async fn fetch_meta(&self) -> anyhow::Result<Meta> {
        let url = format!("{}/.well-known/openid-configuration", self.cfg.issuer.trim_end_matches('/'));
        let d: Discovery = self.http.get(&url).send().await?.error_for_status()?.json().await.context("discovery document")?;
        if d.issuer != self.cfg.issuer.trim_end_matches('/') {
            bail!("issuer mismatch: discovery says {}", d.issuer);
        }
        let jwks: serde_json::Value = self.http.get(&d.jwks_uri).send().await?.error_for_status()?.json().await.context("JWKS")?;
        let mut keys = HashMap::new();
        for k in jwks["keys"].as_array().into_iter().flatten() {
            if k["kty"] != "EC" || k["crv"] != "P-256" {
                continue;
            }
            let (Some(kid), Some(x), Some(y)) = (k["kid"].as_str(), k["x"].as_str(), k["y"].as_str()) else { continue };
            let (Ok(x), Ok(y)) = (URL_SAFE_NO_PAD.decode(x), URL_SAFE_NO_PAD.decode(y)) else { continue };
            if x.len() != 32 || y.len() != 32 {
                continue;
            }
            let point = p256::EncodedPoint::from_affine_coordinates(x.as_slice().into(), y.as_slice().into(), false);
            if let Ok(vk) = VerifyingKey::from_encoded_point(&point) {
                keys.insert(kid.to_string(), vk);
            }
        }
        Ok(Meta { d, keys, fetched: Instant::now() })
    }

    /// Discovery + keys, cached for an hour (refetched early when a token names an unknown key).
    async fn meta(&self, force: bool) -> anyhow::Result<(Discovery, HashMap<String, VerifyingKey>)> {
        if !force
            && let Some(m) = self.meta.read().await.as_ref()
            && m.fetched.elapsed() < Duration::from_secs(3600)
        {
            return Ok((m.d.clone(), m.keys.clone()));
        }
        let m = self.fetch_meta().await?;
        let out = (m.d.clone(), m.keys.clone());
        *self.meta.write().await = Some(m);
        Ok(out)
    }

    /// The provider's authorize URL for a new sign-in that lands on `next` afterwards.
    pub async fn start(&self, next: &str) -> anyhow::Result<String> {
        let (d, _) = self.meta(false).await?;
        let state = random_b64(24);
        let nonce = random_b64(24);
        let verifier = random_b64(48);
        let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
        {
            let mut p = self.pending.lock().unwrap();
            p.retain(|_, x| x.created.elapsed() < Duration::from_secs(600));
            if p.len() > 1000 {
                bail!("too many sign-ins in progress");
            }
            p.insert(state.clone(), Pending { verifier, nonce: nonce.clone(), next: safe_next(Some(next)), created: Instant::now() });
        }
        let mut u = url::Url::parse(&d.authorization_endpoint)?;
        u.query_pairs_mut()
            .append_pair("response_type", "code")
            .append_pair("client_id", &self.cfg.client_id)
            .append_pair("redirect_uri", &self.redirect_uri)
            .append_pair("scope", "openid profile email groups")
            .append_pair("state", &state)
            .append_pair("nonce", &nonce)
            .append_pair("code_challenge", &challenge)
            .append_pair("code_challenge_method", "S256");
        Ok(u.into())
    }

    /// Completes a sign-in: returns the verified claims and where to go next.
    pub async fn finish(&self, code: &str, state: &str) -> anyhow::Result<(Claims, String)> {
        let p = self.pending.lock().unwrap().remove(state).ok_or_else(|| anyhow!("unknown or expired sign-in (state)"))?;
        if p.created.elapsed() > Duration::from_secs(600) {
            bail!("sign-in took too long");
        }
        let (d, _) = self.meta(false).await?;
        let basic = STANDARD.encode(format!(
            "{}:{}",
            url::form_urlencoded::byte_serialize(self.cfg.client_id.as_bytes()).collect::<String>(),
            url::form_urlencoded::byte_serialize(self.secret.as_bytes()).collect::<String>()
        ));
        let resp = self
            .http
            .post(&d.token_endpoint)
            .header(reqwest::header::AUTHORIZATION, format!("Basic {basic}"))
            .form(&[("grant_type", "authorization_code"), ("code", code), ("redirect_uri", &self.redirect_uri), ("code_verifier", &p.verifier)])
            .send()
            .await?;
        let status = resp.status();
        let body: serde_json::Value = resp.json().await.unwrap_or_default();
        if !status.is_success() {
            bail!("token endpoint: {status} {}", body["error_description"].as_str().or(body["error"].as_str()).unwrap_or(""));
        }
        let id_token = body["id_token"].as_str().ok_or_else(|| anyhow!("no id_token"))?;
        let claims = self.verify(id_token, &p.nonce).await?;
        Ok((claims, p.next))
    }

    async fn verify(&self, jwt: &str, nonce: &str) -> anyhow::Result<Claims> {
        let mut parts = jwt.split('.');
        let (h, c, s) = (parts.next().unwrap_or(""), parts.next().unwrap_or(""), parts.next().unwrap_or(""));
        let header: serde_json::Value = serde_json::from_slice(&URL_SAFE_NO_PAD.decode(h)?)?;
        if header["alg"] != "ES256" {
            bail!("unexpected ID token algorithm {}", header["alg"]);
        }
        let kid = header["kid"].as_str().unwrap_or("").to_string();
        let (_, mut keys) = self.meta(false).await?;
        if !keys.contains_key(&kid) {
            keys = self.meta(true).await?.1;
        }
        let key = keys.get(&kid).ok_or_else(|| anyhow!("ID token signed with an unknown key"))?;
        let sig = Signature::from_slice(&URL_SAFE_NO_PAD.decode(s)?).map_err(|_| anyhow!("bad signature encoding"))?;
        key.verify(format!("{h}.{c}").as_bytes(), &sig).map_err(|_| anyhow!("ID token signature is invalid"))?;
        let v: serde_json::Value = serde_json::from_slice(&URL_SAFE_NO_PAD.decode(c)?)?;
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or_default();
        if v["iss"] != self.cfg.issuer.trim_end_matches('/') {
            bail!("ID token issuer mismatch");
        }
        let aud_ok = v["aud"] == self.cfg.client_id || v["aud"].as_array().is_some_and(|a| a.iter().any(|x| x == &self.cfg.client_id));
        if !aud_ok {
            bail!("ID token is for another client");
        }
        if v["exp"].as_i64().unwrap_or(0) < now - 60 {
            bail!("ID token expired");
        }
        if v["nonce"] != nonce {
            bail!("ID token nonce mismatch");
        }
        let sub = v["sub"].as_str().filter(|s| !s.is_empty()).ok_or_else(|| anyhow!("no sub"))?.to_string();
        Ok(Claims {
            sub,
            username: v["preferred_username"].as_str().unwrap_or("").to_string(),
            name: v["name"].as_str().map(str::to_string),
            email: v["email"].as_str().map(str::to_string),
            groups: v["groups"].as_array().map(|a| a.iter().filter_map(|g| g.as_str().map(str::to_string)).collect()).unwrap_or_default(),
        })
    }

    /// Where to send the browser to also end the provider session (RP-initiated logout).
    pub async fn end_session_url(&self, post_logout: &str) -> Option<String> {
        let (d, _) = self.meta(false).await.ok()?;
        let mut u = url::Url::parse(d.end_session_endpoint.as_deref()?).ok()?;
        u.query_pairs_mut().append_pair("client_id", &self.cfg.client_id).append_pair("post_logout_redirect_uri", post_logout);
        Some(u.into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use p256::ecdsa::SigningKey;
    use p256::ecdsa::signature::Signer as _;

    fn sign(key: &SigningKey, kid: &str, claims: serde_json::Value) -> String {
        let h = URL_SAFE_NO_PAD.encode(serde_json::to_vec(&serde_json::json!({"alg":"ES256","kid":kid})).unwrap());
        let c = URL_SAFE_NO_PAD.encode(serde_json::to_vec(&claims).unwrap());
        let sig: Signature = key.sign(format!("{h}.{c}").as_bytes());
        format!("{h}.{c}.{}", URL_SAFE_NO_PAD.encode(sig.to_bytes()))
    }

    #[tokio::test]
    async fn verifies_tokens() {
        let dir = std::env::temp_dir().join(format!("oidc-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("s"), "secret\n").unwrap();
        let cfg = OidcConfig {
            issuer: "https://accounts.example.com".into(),
            client_id: "books".into(),
            client_secret_file: dir.join("s"),
            label: "Kutup".into(),
            password_login: true,
            auto_create: true,
            admin_group: Some("admins".into()),
            allowed_groups: vec![],
        };
        let o = Oidc::new(cfg, "https://books.example.com/").unwrap();
        assert_eq!(o.redirect_uri, "https://books.example.com/auth/kutup/callback");
        let key = SigningKey::from_bytes(&[7u8; 32].into()).unwrap();
        let d = Discovery {
            issuer: "https://accounts.example.com".into(),
            authorization_endpoint: "https://accounts.example.com/oauth2/authorize".into(),
            token_endpoint: "t".into(),
            jwks_uri: "j".into(),
            end_session_endpoint: None,
        };
        *o.meta.write().await = Some(Meta { d, keys: HashMap::from([("k1".to_string(), *key.verifying_key())]), fetched: Instant::now() });
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs() as i64;
        let good = serde_json::json!({"iss":"https://accounts.example.com","aud":"books","exp":now+60,"nonce":"n","sub":"u1","preferred_username":"alice","groups":["admins"]});
        let c = o.verify(&sign(&key, "k1", good.clone()), "n").await.unwrap();
        assert_eq!((c.sub.as_str(), c.username.as_str()), ("u1", "alice"));
        assert_eq!(c.is_admin(&o.cfg), Some(true));
        assert!(o.verify(&sign(&key, "k1", good.clone()), "other").await.is_err(), "nonce");
        let mut bad = good.clone();
        bad["aud"] = "chat".into();
        assert!(o.verify(&sign(&key, "k1", bad), "n").await.is_err(), "audience");
        let other = SigningKey::from_bytes(&[8u8; 32].into()).unwrap();
        assert!(o.verify(&sign(&other, "k1", good), "n").await.is_err(), "signature");
        // the authorize URL carries PKCE and the registered redirect
        let u = o.start("/books/3").await.unwrap();
        assert!(u.contains("code_challenge_method=S256") && u.contains("redirect_uri=https%3A%2F%2Fbooks.example.com%2Fauth%2Fkutup%2Fcallback"));
        assert_eq!(safe_next(Some("//evil.com")), "/");
        std::fs::remove_dir_all(&dir).ok();
    }
}
