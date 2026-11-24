use axum::Json;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use serde_json::{Map, Value, json};
use tracing::error;

/// What a client of the admin API is told about a refused request.
///
/// `code` is stable and is what the web interface translates (`errors.<code>` in its locale
/// files); `text` is the English wording for API clients and logs; `params` are named values a
/// translation may use (`{{min}}`). A new message needs a new code and an entry in every locale
/// file, and nothing else. The OpenAI-compatible API (`/v1/*`) does not use this type: its
/// errors keep OpenAI's format.
#[derive(Debug)]
pub struct Msg {
    pub code: &'static str,
    pub text: String,
    pub params: Vec<(&'static str, Value)>,
}

#[derive(Debug)]
pub enum ApiError {
    BadRequest(Msg),
    Unauthorized,
    WrongPassword,
    Forbidden(Msg),
    NotFound,
    Conflict(Msg),
    TooManyRequests,
    /// A service this one needs does not answer.
    Unavailable(Msg),
    Internal(anyhow::Error),
}

pub type ApiResult<T> = Result<T, ApiError>;

fn msg(code: &'static str, text: impl Into<String>) -> Msg {
    Msg {
        code,
        text: text.into(),
        params: Vec::new(),
    }
}

impl ApiError {
    pub fn bad(code: &'static str, text: impl Into<String>) -> Self {
        ApiError::BadRequest(msg(code, text))
    }
    pub fn forbidden(code: &'static str, text: impl Into<String>) -> Self {
        ApiError::Forbidden(msg(code, text))
    }
    pub fn conflict(code: &'static str, text: impl Into<String>) -> Self {
        ApiError::Conflict(msg(code, text))
    }
    pub fn unavailable(code: &'static str, text: impl Into<String>) -> Self {
        ApiError::Unavailable(msg(code, text))
    }
    /// A named value for the translation; no effect on the variants without a message.
    pub fn param(mut self, name: &'static str, value: impl Into<Value>) -> Self {
        if let ApiError::BadRequest(m)
        | ApiError::Forbidden(m)
        | ApiError::Conflict(m)
        | ApiError::Unavailable(m) = &mut self
        {
            m.params.push((name, value.into()));
        }
        self
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let fixed = |code: &'static str, text: &str| msg(code, text);
        let (status, msg) = match self {
            ApiError::BadRequest(m) => (StatusCode::BAD_REQUEST, m),
            ApiError::Unauthorized => (
                StatusCode::UNAUTHORIZED,
                fixed("not_logged_in", "not logged in"),
            ),
            ApiError::WrongPassword => (
                StatusCode::UNAUTHORIZED,
                fixed("wrong_passphrase", "wrong passphrase"),
            ),
            ApiError::Forbidden(m) => (StatusCode::FORBIDDEN, m),
            ApiError::NotFound => (StatusCode::NOT_FOUND, fixed("not_found", "not found")),
            ApiError::Conflict(m) => (StatusCode::CONFLICT, m),
            ApiError::TooManyRequests => (
                StatusCode::TOO_MANY_REQUESTS,
                fixed("too_many_attempts", "too many attempts, wait a few minutes"),
            ),
            ApiError::Unavailable(m) => (StatusCode::SERVICE_UNAVAILABLE, m),
            ApiError::Internal(e) => {
                error!("internal error: {e:#}");
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    fixed("internal_error", "internal error"),
                )
            }
        };
        let mut body = json!({ "error": msg.text, "code": msg.code });
        if !msg.params.is_empty() {
            body["params"] = Value::Object(
                msg.params
                    .into_iter()
                    .map(|(k, v)| (k.to_string(), v))
                    .collect::<Map<_, _>>(),
            );
        }
        (status, Json(body)).into_response()
    }
}

impl From<sqlx::Error> for ApiError {
    fn from(e: sqlx::Error) -> Self {
        ApiError::Internal(e.into())
    }
}

impl From<anyhow::Error> for ApiError {
    fn from(e: anyhow::Error) -> Self {
        ApiError::Internal(e)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn body_carries_code_text_and_params() {
        let r = ApiError::bad("password_too_short", "passphrase needs at least 12 characters")
            .param("min", 12)
            .into_response();
        assert_eq!(r.status(), StatusCode::BAD_REQUEST);
        let b = axum::body::to_bytes(r.into_body(), 1 << 16).await.unwrap();
        let v: Value = serde_json::from_slice(&b).unwrap();
        assert_eq!(
            v,
            json!({ "error": "passphrase needs at least 12 characters", "code": "password_too_short", "params": { "min": 12 } })
        );
    }

    #[tokio::test]
    async fn fixed_variants_have_a_code() {
        let b = axum::body::to_bytes(ApiError::NotFound.into_response().into_body(), 1 << 16)
            .await
            .unwrap();
        let v: Value = serde_json::from_slice(&b).unwrap();
        assert_eq!(v, json!({ "error": "not found", "code": "not_found" }));
    }

    /// Every code the server can send has a text in the web interface's English locale file
    /// (which, through the `Messages` type, every other locale file must have too).
    #[test]
    fn every_error_code_has_a_text_in_the_web_interface() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        let mut codes = std::collections::BTreeSet::new();
        let mut dirs = vec![root.join("src")];
        while let Some(d) = dirs.pop() {
            for e in std::fs::read_dir(&d).unwrap() {
                let p = e.unwrap().path();
                if p.is_dir() {
                    dirs.push(p);
                } else if p.extension().is_some_and(|x| x == "rs") {
                    let text = std::fs::read_to_string(&p).unwrap();
                    for call in [
                        "ApiError::bad(",
                        "ApiError::forbidden(",
                        "ApiError::conflict(",
                        "ApiError::unavailable(",
                        "fixed(",
                    ] {
                        for (i, _) in text.match_indices(call) {
                            // the code is the first argument, maybe on the next line
                            let Some(rest) = text[i + call.len()..].trim_start().strip_prefix('"')
                            else {
                                continue;
                            };
                            let code = &rest[..rest.find('"').unwrap()];
                            if !code.is_empty()
                                && code.bytes().all(|b| b.is_ascii_lowercase() || b == b'_')
                            {
                                codes.insert(code.to_string());
                            }
                        }
                    }
                }
            }
        }
        assert!(codes.len() > 8, "found only {codes:?}");
        assert!(codes.contains("slot_not_idle"), "a code on the line after the call: {codes:?}");
        let en = std::fs::read_to_string(root.join("web/src/locales/en.ts")).unwrap();
        let start = en.find("\n  errors: {").expect("errors section in en.ts");
        let section = &en[start..start + en[start..].find("\n  },").unwrap()];
        let missing: Vec<_> = codes
            .iter()
            .filter(|c| !section.contains(&format!("\n    {c}: ")))
            .collect();
        assert!(
            missing.is_empty(),
            "no text in web/src/locales/en.ts for: {missing:?}"
        );
    }
}
