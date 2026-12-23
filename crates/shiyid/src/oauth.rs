use std::{
    collections::HashMap,
    fs,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

use axum::{
    Form, Json, Router,
    extract::{DefaultBodyLimit, Query, State},
    http::{HeaderValue, StatusCode, header},
    response::{Html, IntoResponse, Response},
    routing::{get, post},
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;
use url::Url;

use crate::auth::{now_secs, random_token};

pub const OAUTH_SCOPE: &str = "mcp:tools";
const RESOURCE_META_PATH: &str = "/.well-known/oauth-protected-resource";
const CODE_TTL_SECS: u64 = 600;
const ACCESS_TTL_SECS: u64 = 3600;
const REFRESH_TTL_SECS: u64 = 30 * 24 * 3600;

pub struct OAuth {
    issuer: String,
    resource: String,
    password: Arc<str>,
    state_path: PathBuf,
    state: Mutex<FlowState>,
}

#[derive(Default)]
struct FlowState {
    persisted: Persisted,
    consent: HashMap<String, Pending>,
    codes: HashMap<String, Pending>,
}

#[derive(Clone, Default, Deserialize, Serialize)]
struct Persisted {
    resource: String,
    clients: HashMap<String, Vec<String>>,
    /// Map of token hash -> (client_id, expires_epoch_secs).
    access: HashMap<String, (String, u64)>,
    refresh: HashMap<String, (String, u64)>,
}

struct Pending {
    request: AuthorizeQuery,
    expires: u64,
}

#[derive(Deserialize)]
struct RegisterReq {
    redirect_uris: Vec<String>,
    token_endpoint_auth_method: Option<String>,
}

#[derive(Deserialize)]
struct AuthorizeQuery {
    client_id: String,
    redirect_uri: String,
    response_type: String,
    code_challenge: String,
    code_challenge_method: String,
    state: Option<String>,
    resource: Option<String>,
    scope: Option<String>,
}

#[derive(Deserialize)]
struct ConsentForm {
    request: String,
    #[serde(default)]
    password: String,
    decision: String,
}

#[derive(Deserialize)]
struct TokenForm {
    grant_type: String,
    client_id: String,
    code: Option<String>,
    redirect_uri: Option<String>,
    code_verifier: Option<String>,
    refresh_token: Option<String>,
    resource: Option<String>,
    scope: Option<String>,
}

#[derive(Deserialize)]
struct RevokeForm {
    token: String,
}

impl OAuth {
    pub fn open(base: &str, password: Arc<str>, state_path: PathBuf) -> std::io::Result<Self> {
        let issuer = base.trim_end_matches('/').to_owned();
        let resource = format!("{issuer}/mcp");
        let mut persisted: Persisted = match fs::read(&state_path) {
            Ok(bytes) => serde_json::from_slice(&bytes).unwrap_or_default(),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Persisted::default(),
            Err(e) => return Err(e),
        };
        if persisted.resource != resource {
            persisted = Persisted {
                resource: resource.clone(),
                ..Persisted::default()
            };
        }
        Ok(Self {
            issuer,
            resource,
            password,
            state_path,
            state: Mutex::new(FlowState {
                persisted,
                ..FlowState::default()
            }),
        })
    }

    pub fn router(self: Arc<Self>) -> Router {
        Router::new()
            .route(RESOURCE_META_PATH, get(protected_resource))
            .route(
                "/.well-known/oauth-protected-resource/mcp",
                get(protected_resource),
            )
            .route(
                "/.well-known/oauth-authorization-server",
                get(authorization_server),
            )
            .route("/oauth/register", post(register))
            .route("/oauth/authorize", get(authorize).post(consent))
            .route("/oauth/token", post(exchange))
            .route("/oauth/revoke", post(revoke))
            .layer(DefaultBodyLimit::max(16 * 1024))
            .with_state(self)
    }

    pub fn challenge(&self) -> String {
        format!(
            "Bearer resource_metadata=\"{}{RESOURCE_META_PATH}\", scope=\"{OAUTH_SCOPE}\"",
            self.issuer
        )
    }

    pub fn accepts(&self, token: &str) -> Option<String> {
        let g = self.state.lock().unwrap_or_else(|e| e.into_inner());
        g.persisted
            .access
            .get(&hash_b64(token))
            .filter(|(_, exp)| *exp > now_secs())
            .map(|(cid, _)| cid.clone())
    }

    fn valid_target(&self, resource: Option<&str>, scope: Option<&str>) -> bool {
        resource.is_none_or(|r| r == self.resource || r == self.issuer)
            && scope.is_none_or(|s| s.split_whitespace().all(|i| i == OAUTH_SCOPE))
    }

    fn persist(&self, data: &Persisted) -> std::io::Result<()> {
        write_private_json(&self.state_path, data)
    }
}

fn hash_b64(v: &str) -> String {
    URL_SAFE_NO_PAD.encode(Sha256::digest(v.as_bytes()))
}

fn pkce_chars(v: &str) -> bool {
    v.bytes()
        .all(|b| b.is_ascii_alphanumeric() || b"-._~".contains(&b))
}

fn allowed_redirect(input: &str) -> bool {
    let Ok(url) = Url::parse(input) else {
        return false;
    };
    if url.fragment().is_some() || !url.username().is_empty() || url.password().is_some() {
        return false;
    }
    match (url.scheme(), url.host_str()) {
        ("http", Some("127.0.0.1" | "localhost" | "[::1]")) => true,
        ("https", Some("chatgpt.com" | "chat.openai.com")) => {
            url.port().is_none()
                && (url.path() == "/connector_platform_oauth_redirect"
                    || url.path().starts_with("/connector/oauth/"))
        }
        _ => false,
    }
}

fn json_resp(status: StatusCode, data: Value) -> Response {
    (status, [(header::CACHE_CONTROL, "no-store")], Json(data)).into_response()
}

fn err_resp(error: &'static str) -> Response {
    let s = if error == "server_error" {
        StatusCode::INTERNAL_SERVER_ERROR
    } else {
        StatusCode::BAD_REQUEST
    };
    json_resp(s, json!({ "error": error }))
}

fn escape_html(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

async fn protected_resource(State(oauth): State<Arc<OAuth>>) -> Response {
    json_resp(
        StatusCode::OK,
        json!({
            "resource": oauth.resource,
            "authorization_servers": [oauth.issuer],
            "scopes_supported": [OAUTH_SCOPE],
            "bearer_methods_supported": ["header"]
        }),
    )
}

async fn authorization_server(State(oauth): State<Arc<OAuth>>) -> Response {
    json_resp(
        StatusCode::OK,
        json!({
            "issuer": oauth.issuer,
            "authorization_endpoint": format!("{}/oauth/authorize", oauth.issuer),
            "token_endpoint": format!("{}/oauth/token", oauth.issuer),
            "registration_endpoint": format!("{}/oauth/register", oauth.issuer),
            "revocation_endpoint": format!("{}/oauth/revoke", oauth.issuer),
            "response_types_supported": ["code"],
            "grant_types_supported": ["authorization_code", "refresh_token"],
            "code_challenge_methods_supported": ["S256"],
            "token_endpoint_auth_methods_supported": ["none"],
            "scopes_supported": [OAUTH_SCOPE],
            "authorization_response_iss_parameter_supported": true
        }),
    )
}

async fn register(State(oauth): State<Arc<OAuth>>, Json(body): Json<RegisterReq>) -> Response {
    if body
        .token_endpoint_auth_method
        .as_deref()
        .is_some_and(|m| m != "none")
    {
        return err_resp("invalid_client_metadata");
    }
    if body.redirect_uris.is_empty()
        || body.redirect_uris.len() > 8
        || body.redirect_uris.iter().any(|u| !allowed_redirect(u))
    {
        return err_resp("invalid_redirect_uri");
    }
    let mut state = oauth.state.lock().unwrap_or_else(|e| e.into_inner());
    let existing = state
        .persisted
        .clients
        .iter()
        .find_map(|(id, uris)| (uris == &body.redirect_uris).then(|| id.clone()));
    let client_id = if let Some(id) = existing {
        id
    } else {
        if state.persisted.clients.len() >= 512 {
            return err_resp("temporarily_unavailable");
        }
        let id = random_token("cli_");
        let mut next = state.persisted.clone();
        next.clients.insert(id.clone(), body.redirect_uris.clone());
        if oauth.persist(&next).is_err() {
            return err_resp("server_error");
        }
        state.persisted = next;
        id
    };
    json_resp(
        StatusCode::CREATED,
        json!({
            "client_id": client_id, "redirect_uris": body.redirect_uris,
            "response_types": ["code"], "grant_types": ["authorization_code", "refresh_token"],
            "token_endpoint_auth_method": "none", "scope": OAUTH_SCOPE
        }),
    )
}

async fn authorize(State(oauth): State<Arc<OAuth>>, Query(req): Query<AuthorizeQuery>) -> Response {
    let mut state = oauth.state.lock().unwrap_or_else(|e| e.into_inner());
    if !state
        .persisted
        .clients
        .get(&req.client_id)
        .is_some_and(|l| l.contains(&req.redirect_uri))
    {
        return err_resp("invalid_request");
    }
    if req.response_type != "code"
        || req.code_challenge_method != "S256"
        || req.code_challenge.len() != 43
        || !pkce_chars(&req.code_challenge)
    {
        return callback(&oauth, &req, "error", "invalid_request");
    }
    if !oauth.valid_target(req.resource.as_deref(), req.scope.as_deref()) {
        return callback(&oauth, &req, "error", "invalid_target");
    }
    let id = random_token("req_");
    let origin = Url::parse(&req.redirect_uri)
        .unwrap()
        .origin()
        .ascii_serialization();
    let redir = req.redirect_uri.clone();
    let now = now_secs();
    state.consent.retain(|_, p| p.expires > now);
    if state.consent.len() >= 128 {
        return callback(&oauth, &req, "error", "temporarily_unavailable");
    }
    state.consent.insert(
        id.clone(),
        Pending {
            request: req,
            expires: now + CODE_TTL_SECS,
        },
    );
    consent_page(&origin, &id, &redir, false)
}

fn consent_page(origin: &str, req_id: &str, redirect_uri: &str, retry: bool) -> Response {
    let err = if retry {
        r#"<div class="error" role="alert">Invalid access key. Try again.</div>"#
    } else {
        ""
    };
    let html = include_str!("../assets/authorize.html")
        .replace("{{REQUEST}}", &escape_html(req_id))
        .replace("{{REDIRECT_URI}}", &escape_html(redirect_uri))
        .replace("{{SCOPE}}", OAUTH_SCOPE)
        .replace("{{ERROR}}", err);
    let csp = format!(
        "default-src 'none'; style-src 'unsafe-inline'; frame-ancestors 'none'; base-uri 'none'; form-action 'self' {origin}"
    );
    let mut resp = (
        if retry {
            StatusCode::UNAUTHORIZED
        } else {
            StatusCode::OK
        },
        Html(html),
    )
        .into_response();
    let h = resp.headers_mut();
    h.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_str(&csp).unwrap(),
    );
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    h.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    resp
}

async fn consent(State(oauth): State<Arc<OAuth>>, Form(form): Form<ConsentForm>) -> Response {
    let mut state = oauth.state.lock().unwrap_or_else(|e| e.into_inner());
    let now = now_secs();
    state.consent.retain(|_, p| p.expires > now);
    let Some(pending) = state.consent.get(&form.request) else {
        return err_resp("invalid_request");
    };
    if form.decision == "approve"
        && !bool::from(form.password.as_bytes().ct_eq(oauth.password.as_bytes()))
    {
        let origin = Url::parse(&pending.request.redirect_uri)
            .unwrap()
            .origin()
            .ascii_serialization();
        return consent_page(&origin, &form.request, &pending.request.redirect_uri, true);
    }
    let mut pending = state.consent.remove(&form.request).unwrap();
    if form.decision != "approve" {
        return callback(&oauth, &pending.request, "error", "access_denied");
    }
    let code = random_token("cod_");
    let resp = callback(&oauth, &pending.request, "code", &code);
    pending.expires = now + CODE_TTL_SECS;
    state.codes.retain(|_, c| c.expires > now);
    state.codes.insert(hash_b64(&code), pending);
    resp
}

fn callback(oauth: &OAuth, req: &AuthorizeQuery, name: &str, value: &str) -> Response {
    let mut url = Url::parse(&req.redirect_uri).unwrap();
    {
        let mut q = url.query_pairs_mut();
        q.append_pair(name, value).append_pair("iss", &oauth.issuer);
        if let Some(st) = &req.state {
            q.append_pair("state", st);
        }
    }
    (
        StatusCode::SEE_OTHER,
        [
            (header::LOCATION, url.as_str()),
            (header::CACHE_CONTROL, "no-store"),
            (header::REFERRER_POLICY, "no-referrer"),
        ],
    )
        .into_response()
}

async fn exchange(State(oauth): State<Arc<OAuth>>, Form(grant): Form<TokenForm>) -> Response {
    if !oauth.valid_target(grant.resource.as_deref(), grant.scope.as_deref()) {
        return err_resp("invalid_target");
    }
    let now = now_secs();
    let mut state = oauth.state.lock().unwrap_or_else(|e| e.into_inner());
    let mut next = state.persisted.clone();
    next.access.retain(|_, (_, exp)| *exp > now);
    next.refresh.retain(|_, (_, exp)| *exp > now);

    let consumed = match grant.grant_type.as_str() {
        "authorization_code" => {
            let (Some(code), Some(redirect), Some(verifier)) =
                (&grant.code, &grant.redirect_uri, &grant.code_verifier)
            else {
                return err_resp("invalid_request");
            };
            let key = hash_b64(code);
            let Some(p) = state.codes.get(&key) else {
                return err_resp("invalid_grant");
            };
            if p.expires <= now
                || p.request.client_id != grant.client_id
                || p.request.redirect_uri != *redirect
                || !(43..=128).contains(&verifier.len())
                || !pkce_chars(verifier)
                || !bool::from(
                    hash_b64(verifier)
                        .as_bytes()
                        .ct_eq(p.request.code_challenge.as_bytes()),
                )
            {
                return err_resp("invalid_grant");
            }
            Some(key)
        }
        "refresh_token" => {
            let Some(rt) = grant.refresh_token.as_ref() else {
                return err_resp("invalid_request");
            };
            if next
                .refresh
                .remove(&hash_b64(rt))
                .is_none_or(|(cid, _)| cid != grant.client_id)
            {
                return err_resp("invalid_grant");
            }
            None
        }
        _ => return err_resp("unsupported_grant_type"),
    };

    let access = random_token("shiyi_at_");
    let refresh = random_token("shiyi_rt_");
    next.access.insert(
        hash_b64(&access),
        (grant.client_id.clone(), now + ACCESS_TTL_SECS),
    );
    next.refresh.insert(
        hash_b64(&refresh),
        (grant.client_id, now + REFRESH_TTL_SECS),
    );
    if oauth.persist(&next).is_err() {
        return err_resp("server_error");
    }
    state.persisted = next;
    if let Some(k) = consumed {
        state.codes.remove(&k);
    }
    json_resp(
        StatusCode::OK,
        json!({
            "access_token": access, "refresh_token": refresh,
            "token_type": "Bearer", "expires_in": ACCESS_TTL_SECS, "scope": OAUTH_SCOPE
        }),
    )
}

async fn revoke(State(oauth): State<Arc<OAuth>>, Form(form): Form<RevokeForm>) -> Response {
    let mut state = oauth.state.lock().unwrap_or_else(|e| e.into_inner());
    let key = hash_b64(&form.token);
    let mut next = state.persisted.clone();
    if (next.access.remove(&key).is_some() | next.refresh.remove(&key).is_some())
        && oauth.persist(&next).is_ok()
    {
        state.persisted = next;
    }
    StatusCode::OK.into_response()
}

fn write_private_json<T: Serialize>(path: &Path, value: &T) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let tmp = PathBuf::from(format!("{}.tmp", path.display()));
    let bytes = serde_json::to_vec(value).map_err(std::io::Error::other)?;
    #[cfg(unix)]
    {
        use std::{io::Write, os::unix::fs::OpenOptionsExt};
        fs::OpenOptions::new()
            .create(true)
            .truncate(true)
            .write(true)
            .mode(0o600)
            .open(&tmp)?
            .write_all(&bytes)?;
    }
    #[cfg(not(unix))]
    fs::write(&tmp, &bytes)?;
    fs::rename(&tmp, path)
}
