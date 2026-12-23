use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::{Instant, SystemTime, UNIX_EPOCH},
};

use axum::{
    extract::Request,
    http::{HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;

use crate::oauth::OAuth;

#[derive(Debug, Clone)]
pub struct CallerIdentity {
    pub caller_id: String,
    pub is_admin: bool,
}

struct Bucket {
    tokens: f64,
    last: Instant,
}

pub struct AuthGuard {
    api_token_hashes: Vec<(String, [u8; 32], bool)>,
    oauth: Option<Arc<OAuth>>,
    buckets: Mutex<HashMap<String, Bucket>>,
    rate_per_sec: f64,
    burst: f64,
}

impl AuthGuard {
    pub fn new(api_token: Option<String>, oauth: Option<Arc<OAuth>>) -> Self {
        let mut api_token_hashes = Vec::new();
        if let Some(tok) = api_token.filter(|t| !t.trim().is_empty()) {
            let hash: [u8; 32] = Sha256::digest(tok.as_bytes()).into();
            api_token_hashes.push(("api-admin".to_string(), hash, true));
        }
        Self {
            api_token_hashes,
            oauth,
            buckets: Mutex::new(HashMap::new()),
            rate_per_sec: 40.0,
            burst: 80.0,
        }
    }

    pub fn authenticate(&self, req: &Request) -> Result<CallerIdentity, Response> {
        let bearer = req
            .headers()
            .get(header::AUTHORIZATION)
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.strip_prefix("Bearer "))
            .map(str::trim);

        if self.api_token_hashes.is_empty() && self.oauth.is_none() {
            return Ok(CallerIdentity {
                caller_id: "local-open".to_string(),
                is_admin: true,
            });
        }

        let Some(token) = bearer.filter(|t| !t.is_empty()) else {
            return Err(self.unauthorized_response());
        };

        let digest: [u8; 32] = Sha256::digest(token.as_bytes()).into();
        for (id, expected, is_admin) in &self.api_token_hashes {
            if bool::from(digest.ct_eq(expected)) {
                self.check_rate_limit(id)?;
                return Ok(CallerIdentity {
                    caller_id: id.clone(),
                    is_admin: *is_admin,
                });
            }
        }

        if let Some(oauth) = &self.oauth
            && let Some(client_id) = oauth.accepts(token)
        {
            self.check_rate_limit(&client_id)?;
            return Ok(CallerIdentity {
                caller_id: format!("oauth:{client_id}"),
                is_admin: false,
            });
        }

        Err(self.unauthorized_response())
    }

    fn check_rate_limit(&self, key: &str) -> Result<(), Response> {
        let mut map = self.buckets.lock().unwrap_or_else(|e| e.into_inner());
        let now = Instant::now();
        let entry = map.entry(key.to_string()).or_insert_with(|| Bucket {
            tokens: self.burst,
            last: now,
        });
        let elapsed = now.duration_since(entry.last).as_secs_f64();
        entry.tokens = (entry.tokens + elapsed * self.rate_per_sec).min(self.burst);
        entry.last = now;
        if entry.tokens < 1.0 {
            return Err((StatusCode::TOO_MANY_REQUESTS, "rate limit exceeded").into_response());
        }
        entry.tokens -= 1.0;
        Ok(())
    }

    fn unauthorized_response(&self) -> Response {
        let mut resp = (StatusCode::UNAUTHORIZED, "unauthorized").into_response();
        if let Some(oauth) = &self.oauth
            && let Ok(val) = HeaderValue::from_str(&oauth.challenge())
        {
            resp.headers_mut().insert(header::WWW_AUTHENTICATE, val);
        }
        resp
    }
}

pub fn random_token(prefix: &str) -> String {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).expect("OS randomness required");
    format!("{prefix}{}", URL_SAFE_NO_PAD.encode(bytes))
}

pub fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}
