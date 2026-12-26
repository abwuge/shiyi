use std::{
    net::TcpListener,
    process::{Child, Command, Stdio},
    time::Duration,
};

use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use reqwest::redirect::Policy;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tempfile::tempdir;
use url::Url;

const API_TOKEN: &str = "shiyi_live_test_token_1234567890";
const OAUTH_PASS: &str = "test-deploy-secret-key";

struct SpawnedServer {
    child: Child,
    base_url: String,
    http: reqwest::Client,
}

impl Drop for SpawnedServer {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

async fn start_server(data_dir: &std::path::Path) -> SpawnedServer {
    let port = TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let base_url = format!("http://127.0.0.1:{port}");
    let child = Command::new(env!("CARGO_BIN_EXE_shiyid"))
        .args([
            "serve",
            "--listen",
            &format!("127.0.0.1:{port}"),
            "--data-dir",
            data_dir.to_str().unwrap(),
            "--api-token",
            API_TOKEN,
            "--public-base-url",
            &base_url,
            "--oauth-password",
            OAUTH_PASS,
        ])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn shiyid");
    let http = reqwest::Client::builder()
        .no_proxy()
        .redirect(Policy::none())
        .build()
        .unwrap();
    let srv = SpawnedServer {
        child,
        base_url,
        http,
    };
    for _ in 0..40 {
        if let Ok(r) = srv
            .http
            .get(format!("{}/healthz", srv.base_url))
            .send()
            .await
            && r.status().is_success()
        {
            return srv;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("shiyid failed to become healthy");
}

async fn mcp_call(srv: &SpawnedServer, token: &str, body: Value) -> Value {
    srv.http
        .post(format!("{}/mcp", srv.base_url))
        .bearer_auth(token)
        .json(&body)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap()
}

async fn post_form(srv: &SpawnedServer, path: &str, form: &[(&str, &str)]) -> reqwest::Response {
    srv.http
        .post(format!("{}{path}", srv.base_url))
        .form(form)
        .send()
        .await
        .unwrap()
}

#[tokio::test]
async fn oauth_chatgpt_flow_and_refresh_rotation() {
    let dir = tempdir().unwrap();
    let srv = start_server(dir.path()).await;

    // 1. Dynamic Client Registration for ChatGPT redirect URI.
    let redirect_uri = "https://chatgpt.com/connector_platform_oauth_redirect";
    let reg: Value = srv
        .http
        .post(format!("{}/oauth/register", srv.base_url))
        .json(&json!({ "redirect_uris": [redirect_uri], "token_endpoint_auth_method": "none" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let client_id = reg["client_id"].as_str().unwrap().to_string();

    // 3. GET /oauth/authorize returns consent page with validated callback origin in CSP.
    let verifier = "abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789";
    let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
    let auth_resp = srv
        .http
        .get(format!("{}/oauth/authorize", srv.base_url))
        .query(&[
            ("client_id", client_id.as_str()),
            ("redirect_uri", redirect_uri),
            ("response_type", "code"),
            ("code_challenge", challenge.as_str()),
            ("code_challenge_method", "S256"),
            ("state", "st-xyz"),
            ("scope", "mcp:tools"),
        ])
        .send()
        .await
        .unwrap();
    assert_eq!(auth_resp.status(), 200);
    assert!(
        auth_resp.headers()["content-security-policy"]
            .to_str()
            .unwrap()
            .contains("form-action 'self' https://chatgpt.com")
    );
    let html = auth_resp.text().await.unwrap();
    let marker = "name=\"request\" value=\"";
    let start = html.find(marker).unwrap() + marker.len();
    let req_id = html[start..start + html[start..].find('"').unwrap()].to_string();

    // Wrong password returns 401; valid password returns 303 with code.
    assert_eq!(
        post_form(
            &srv,
            "/oauth/authorize",
            &[
                ("request", &req_id),
                ("password", "wrong"),
                ("decision", "approve")
            ]
        )
        .await
        .status(),
        401
    );
    let ok_post = post_form(
        &srv,
        "/oauth/authorize",
        &[
            ("request", &req_id),
            ("password", OAUTH_PASS),
            ("decision", "approve"),
        ],
    )
    .await;
    assert_eq!(ok_post.status(), 303);
    let cb = Url::parse(ok_post.headers()["location"].to_str().unwrap()).unwrap();
    let code = cb
        .query_pairs()
        .find(|(k, _)| k == "code")
        .unwrap()
        .1
        .into_owned();

    // 4. Token exchange + refresh rotation + replay rejection.
    let tok: Value = post_form(
        &srv,
        "/oauth/token",
        &[
            ("grant_type", "authorization_code"),
            ("client_id", &client_id),
            ("code", &code),
            ("redirect_uri", redirect_uri),
            ("code_verifier", verifier),
        ],
    )
    .await
    .json()
    .await
    .unwrap();
    let (access_1, refresh_1) = (
        tok["access_token"].as_str().unwrap(),
        tok["refresh_token"].as_str().unwrap(),
    );

    let rot: Value = post_form(
        &srv,
        "/oauth/token",
        &[
            ("grant_type", "refresh_token"),
            ("client_id", &client_id),
            ("refresh_token", refresh_1),
        ],
    )
    .await
    .json()
    .await
    .unwrap();
    let access_2 = rot["access_token"].as_str().unwrap();
    assert_ne!(access_1, access_2);
    assert_eq!(
        post_form(
            &srv,
            "/oauth/token",
            &[
                ("grant_type", "refresh_token"),
                ("client_id", &client_id),
                ("refresh_token", refresh_1)
            ]
        )
        .await
        .status(),
        400
    );

    // 5. Authenticated MCP initialize works with rotated OAuth access token.
    let init = mcp_call(&srv, access_2, json!({"jsonrpc":"2.0","id":10,"method":"initialize","params":{"protocolVersion":"2025-03-26"}})).await;
    let instructions = init["result"]["instructions"].as_str().unwrap();
    assert!(instructions.contains("memory_propose") && instructions.contains("memory_invocations"));
}

#[tokio::test]
async fn mcp_discovery_challenge_and_tools_list_expose_oauth_and_schemas() {
    let dir = tempdir().unwrap();
    let srv = start_server(dir.path()).await;

    // Unauthenticated /mcp returns 401 + WWW-Authenticate protected-resource metadata.
    let unauth = srv
        .http
        .post(format!("{}/mcp", srv.base_url))
        .json(&json!({"jsonrpc":"2.0","id":1,"method":"ping"}))
        .send()
        .await
        .unwrap();
    assert_eq!(unauth.status(), 401);
    assert_eq!(
        unauth.headers()["x-shiyi-version"].to_str().unwrap(),
        shiyi_engine::VERSION
    );
    assert!(
        unauth.headers()["www-authenticate"]
            .to_str()
            .unwrap()
            .contains("/.well-known/oauth-protected-resource")
    );

    // OAuth discovery metadata exposes issuer.
    let meta: Value = srv
        .http
        .get(format!(
            "{}/.well-known/oauth-authorization-server",
            srv.base_url
        ))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(meta["issuer"], srv.base_url);

    let tools_resp = mcp_call(
        &srv,
        API_TOKEN,
        json!({"jsonrpc":"2.0","id":2,"method":"tools/list"}),
    )
    .await;
    let tools = tools_resp["result"]["tools"].as_array().unwrap();
    assert_eq!(tools.len(), 10);
    assert_eq!(tools[0]["securitySchemes"][0]["type"], "oauth2");
    assert_eq!(
        tools[0]["_meta"]["securitySchemes"][0]["scopes"][0],
        "mcp:tools"
    );
    let propose = tools
        .iter()
        .find(|t| t["name"] == "memory_propose")
        .unwrap();
    assert_eq!(
        propose["inputSchema"]["properties"]["proposals"]["items"]["properties"]["op"]["oneOf"]
            .as_array()
            .unwrap()
            .len(),
        6
    );
    let resolve = tools
        .iter()
        .find(|t| t["name"] == "memory_resolve")
        .unwrap();
    assert!(
        resolve["inputSchema"]["properties"]["event"]["properties"]["kind"]["enum"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v == "user_message")
    );

    let tr_full = mcp_call(
        &srv,
        API_TOKEN,
        json!({ "jsonrpc": "2.0", "id": 10, "method": "shiyi/tool_rules", "params": { "namespace": "default" } }),
    )
    .await;
    let seq = tr_full["result"]["change_seq"].as_u64().unwrap();
    assert!(tr_full["result"]["rules"].is_array());
    let tr_same = mcp_call(
        &srv,
        API_TOKEN,
        json!({ "jsonrpc": "2.0", "id": 11, "method": "shiyi/tool_rules", "params": { "namespace": "default", "last_change_seq": seq } }),
    )
    .await;
    assert_eq!(tr_same["result"]["change_seq"].as_u64(), Some(seq));
    assert!(tr_same["result"].get("rules").is_none());
}

#[tokio::test]
async fn mcp_tools_propose_undo_and_invocation_telemetry_work_end_to_end() {
    let dir = tempdir().unwrap();
    let srv = start_server(dir.path()).await;

    // 1. MCP propose + undo_batch works with Bearer API token.
    let propose_resp = mcp_call(&srv, API_TOKEN, json!({
        "jsonrpc": "2.0", "id": 3, "method": "tools/call",
        "params": {
            "name": "memory_propose",
            "arguments": {
                "namespace": "default", "actor_role": "user",
                "proposals": [{
                    "op": {
                        "op": "create",
                        "draft": {
                            "title": "Prefer English docs",
                            "cue": "Keep documentation in English except the Chinese name for Shiyi.",
                            "source_kind": "user_explicit", "kind": "rule",
                            "conditions": { "always_boot": true }
                        }
                    },
                    "reason": "test"
                }]
            }
        }
    })).await;
    assert_eq!(propose_resp["result"]["isError"], false);
    let batch_id = propose_resp["result"]["structuredContent"]["batch_id"]
        .as_str()
        .unwrap()
        .to_string();

    let undo_resp = mcp_call(
        &srv,
        API_TOKEN,
        json!({
            "jsonrpc": "2.0", "id": 4, "method": "tools/call",
            "params": { "name": "memory_undo_batch", "arguments": { "batch_id": batch_id } }
        }),
    )
    .await;
    assert_eq!(undo_resp["result"]["isError"], false);
    assert_eq!(
        undo_resp["result"]["structuredContent"]["reverted_claim_ids"]
            .as_array()
            .unwrap()
            .len(),
        1
    );

    // 2. MCP resolve with hook transport header redacts secrets; invalid MCP call logs -32602 error.
    let res_resp: Value = srv
        .http
        .post(format!("{}/mcp", srv.base_url))
        .bearer_auth(API_TOKEN)
        .header(shiyi_engine::TRANSPORT_HEADER, "hook")
        .json(&json!({
            "jsonrpc": "2.0", "id": 5, "method": "tools/call",
            "params": {
                "name": "memory_resolve",
                "arguments": {
                    "context": { "scope": { "namespace": "default", "project": "shiyi", "agent": "antigravity" } },
                    "event": { "kind": "user_message", "text": "check token sk-proj-abcdefghijklmnopqrstuvwxyz123456" }
                }
            }
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(res_resp["result"]["isError"], false);
    assert!(res_resp["result"]["structuredContent"]["event_id"].is_string());

    let bad_mcp = mcp_call(&srv, API_TOKEN, json!({
        "jsonrpc": "2.0", "id": 6, "method": "tools/call",
        "params": { "name": "memory_propose", "arguments": { "actor_role": "writer", "proposals": [] } }
    })).await;
    assert_eq!(bad_mcp["error"]["code"], -32602);

    // 3. Inspect invocation logs (including transport="hook") and stats via MCP memory_invocations.
    let hook_inv = mcp_call(&srv, API_TOKEN, json!({
        "jsonrpc": "2.0", "id": 70, "method": "tools/call",
        "params": { "name": "memory_invocations", "arguments": { "mode": "recent", "transport": "hook", "limit": 10 } }
    })).await;
    let hook_entries = hook_inv["result"]["structuredContent"]["entries"]
        .as_array()
        .unwrap();
    assert_eq!(hook_entries.len(), 1);
    assert_eq!(hook_entries[0]["transport"], "hook");
    let qtext = hook_entries[0]["query_text"].as_str().unwrap();
    assert!(
        !qtext.contains("abcdefghijklmnopqrstuvwxyz") && qtext.contains("[REDACTED:OPENAI_KEY]")
    );

    let inv_list = mcp_call(&srv, API_TOKEN, json!({
        "jsonrpc": "2.0", "id": 7, "method": "tools/call",
        "params": { "name": "memory_invocations", "arguments": { "mode": "recent", "limit": 20 } }
    })).await;
    assert_eq!(inv_list["result"]["isError"], false);
    let entries = inv_list["result"]["structuredContent"]["entries"]
        .as_array()
        .unwrap();
    assert!(entries.len() >= 4);

    let mcp_stats = mcp_call(&srv, API_TOKEN, json!({
        "jsonrpc": "2.0", "id": 8, "method": "tools/call",
        "params": { "name": "memory_invocations", "arguments": { "mode": "stats", "since_hours": 1 } }
    })).await;
    assert_eq!(mcp_stats["result"]["isError"], false);
    let stats = &mcp_stats["result"]["structuredContent"];
    assert!(stats["total_calls"].as_u64().unwrap() >= 4);
    assert!(stats["error_calls"].as_u64().unwrap() >= 1);
    assert!(
        stats["recent_errors"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["operation"] == "memory_propose")
    );

    let audit_resp = mcp_call(
        &srv,
        API_TOKEN,
        json!({
            "jsonrpc": "2.0", "id": 9, "method": "tools/call",
            "params": { "name": "memory_audit", "arguments": { "namespace": "default" } }
        }),
    )
    .await;
    assert_eq!(audit_resp["result"]["isError"], false);
    assert!(
        audit_resp["result"]["structuredContent"]["guide"]
            .as_str()
            .unwrap()
            .contains("shiyi-memory-organize")
    );
    assert_eq!(
        audit_resp["result"]["structuredContent"]["report"]["summary"]["archived_claims"],
        1
    );
}
