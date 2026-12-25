use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::Instant,
};

use axum::{
    extract::Request,
    http::{HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;

use crate::oauth::OAuth;

const RATE_PER_SEC: f64 = 40.0;
const BURST: f64 = 80.0;

#[derive(Debug, Clone)]
pub struct CallerIdentity {
    pub caller_id: String,
    pub is_admin: bool,
}

pub struct AuthGuard {
    api_token_hash: Option<[u8; 32]>,
    oauth: Option<Arc<OAuth>>,
    buckets: Mutex<HashMap<String, (f64, Instant)>>,
}

impl AuthGuard {
    pub fn new(api_token: Option<String>, oauth: Option<Arc<OAuth>>) -> Self {
        let api_token_hash = api_token
            .filter(|t| !t.trim().is_empty())
            .map(|t| Sha256::digest(t.as_bytes()).into());
        Self {
            api_token_hash,
            oauth,
            buckets: Mutex::new(HashMap::new()),
        }
    }

    pub fn authenticate(&self, req: &Request) -> Result<CallerIdentity, Response> {
        if self.api_token_hash.is_none() && self.oauth.is_none() {
            return Ok(CallerIdentity {
                caller_id: "local-open".into(),
                is_admin: true,
            });
        }
        let Some(token) = req
            .headers()
            .get(header::AUTHORIZATION)
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.strip_prefix("Bearer "))
            .map(str::trim)
            .filter(|t| !t.is_empty())
        else {
            return Err(self.unauthorized());
        };

        if let Some(expected) = &self.api_token_hash {
            let digest: [u8; 32] = Sha256::digest(token.as_bytes()).into();
            if bool::from(digest.ct_eq(expected)) {
                self.check_rate_limit("api-admin")?;
                return Ok(CallerIdentity {
                    caller_id: "api-admin".into(),
                    is_admin: true,
                });
            }
        }
        if let Some(client_id) = self.oauth.as_deref().and_then(|o| o.accepts(token)) {
            self.check_rate_limit(&client_id)?;
            return Ok(CallerIdentity {
                caller_id: format!("oauth:{client_id}"),
                is_admin: false,
            });
        }
        Err(self.unauthorized())
    }

    fn check_rate_limit(&self, key: &str) -> Result<(), Response> {
        let mut map = self.buckets.lock().unwrap_or_else(|e| e.into_inner());
        let now = Instant::now();
        let (tokens, last) = map.entry(key.into()).or_insert((BURST, now));
        *tokens = (*tokens + now.duration_since(*last).as_secs_f64() * RATE_PER_SEC).min(BURST);
        *last = now;
        if *tokens < 1.0 {
            return Err((StatusCode::TOO_MANY_REQUESTS, "rate limit exceeded").into_response());
        }
        *tokens -= 1.0;
        Ok(())
    }

    fn unauthorized(&self) -> Response {
        let mut resp = (StatusCode::UNAUTHORIZED, "unauthorized").into_response();
        if let Some(val) = self
            .oauth
            .as_deref()
            .and_then(|o| HeaderValue::from_str(&o.challenge()).ok())
        {
            resp.headers_mut().insert(header::WWW_AUTHENTICATE, val);
        }
        resp
    }
}
