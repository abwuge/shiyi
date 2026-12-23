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

struct SpawnedServer {
    child: Child,
    base_url: String,
}

impl Drop for SpawnedServer {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn free_port() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.local_addr().unwrap().port()
}

async fn start_server(
    data_dir: &std::path::Path,
    api_token: &str,
    oauth_pass: &str,
) -> SpawnedServer {
    let port = free_port();
    let base_url = format!("http://127.0.0.1:{port}");
    let bin = env!("CARGO_BIN_EXE_shiyid");
    let srv = SpawnedServer {
        child: Command::new(bin)
            .args([
                "serve",
                "--listen",
                &format!("127.0.0.1:{port}"),
                "--data-dir",
                data_dir.to_str().unwrap(),
                "--api-token",
                api_token,
                "--public-base-url",
                &base_url,
                "--oauth-password",
                oauth_pass,
            ])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn shiyid"),
        base_url: base_url.clone(),
    };

    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    for _ in 0..40 {
        if let Ok(resp) = client.get(format!("{base_url}/healthz")).send().await
            && resp.status().is_success()
        {
            return srv;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("shiyid failed to become healthy");
}

#[tokio::test]
async fn oauth_chatgpt_flow_and_mcp_and_rest_work_end_to_end() {
    let dir = tempdir().unwrap();
    let api_token = "shiyi_live_test_token_1234567890";
    let oauth_pass = "test-deploy-secret-key";
    let srv = start_server(dir.path(), api_token, oauth_pass).await;

    let http = reqwest::Client::builder()
        .no_proxy()
        .redirect(Policy::none())
        .build()
        .unwrap();

    // 1. Unauthenticated /mcp returns 401 + WWW-Authenticate protected-resource metadata.
    let unauth = http
        .post(format!("{}/mcp", srv.base_url))
        .json(&json!({"jsonrpc":"2.0","id":1,"method":"ping"}))
        .send()
        .await
        .unwrap();
    assert_eq!(unauth.status(), 401);
    let www_auth = unauth
        .headers()
        .get("www-authenticate")
        .unwrap()
        .to_str()
        .unwrap();
    assert!(www_auth.contains("/.well-known/oauth-protected-resource"));

    // 2. OAuth discovery metadata.
    let meta: Value = http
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

    // 3. Dynamic Client Registration for ChatGPT redirect URI.
    let redirect_uri = "https://chatgpt.com/connector_platform_oauth_redirect";
    let reg: Value = http
        .post(format!("{}/oauth/register", srv.base_url))
        .json(&json!({
            "redirect_uris": [redirect_uri],
            "token_endpoint_auth_method": "none"
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let client_id = reg["client_id"].as_str().unwrap().to_string();

    // 4. GET /oauth/authorize returns consent page with validated callback origin in CSP form-action.
    let verifier = "abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789";
    let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
    let auth_resp = http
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
    let csp = auth_resp
        .headers()
        .get("content-security-policy")
        .unwrap()
        .to_str()
        .unwrap();
    assert!(csp.contains("form-action 'self' https://chatgpt.com"));
    let html = auth_resp.text().await.unwrap();
    let req_marker = "name=\"request\" value=\"";
    let start = html.find(req_marker).unwrap() + req_marker.len();
    let end = html[start..].find('"').unwrap() + start;
    let req_id = html[start..end].to_string();

    // Wrong password returns 401 retry page.
    let bad_post = http
        .post(format!("{}/oauth/authorize", srv.base_url))
        .form(&[
            ("request", req_id.as_str()),
            ("password", "wrong"),
            ("decision", "approve"),
        ])
        .send()
        .await
        .unwrap();
    assert_eq!(bad_post.status(), 401);

    // Valid password returns 303 redirect with authorization code.
    let ok_post = http
        .post(format!("{}/oauth/authorize", srv.base_url))
        .form(&[
            ("request", req_id.as_str()),
            ("password", oauth_pass),
            ("decision", "approve"),
        ])
        .send()
        .await
        .unwrap();
    assert_eq!(ok_post.status(), 303);
    let loc = ok_post.headers().get("location").unwrap().to_str().unwrap();
    let cb = Url::parse(loc).unwrap();
    let code = cb
        .query_pairs()
        .find(|(k, _)| k == "code")
        .unwrap()
        .1
        .into_owned();

    // 5. Exchange authorization code + PKCE verifier for access + refresh tokens.
    let tok: Value = http
        .post(format!("{}/oauth/token", srv.base_url))
        .form(&[
            ("grant_type", "authorization_code"),
            ("client_id", client_id.as_str()),
            ("code", code.as_str()),
            ("redirect_uri", redirect_uri),
            ("code_verifier", verifier),
        ])
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let access_1 = tok["access_token"].as_str().unwrap().to_string();
    let refresh_1 = tok["refresh_token"].as_str().unwrap().to_string();

    // Rotate refresh token; reusing refresh_1 must fail.
    let rot: Value = http
        .post(format!("{}/oauth/token", srv.base_url))
        .form(&[
            ("grant_type", "refresh_token"),
            ("client_id", client_id.as_str()),
            ("refresh_token", refresh_1.as_str()),
        ])
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let access_2 = rot["access_token"].as_str().unwrap().to_string();
    assert_ne!(access_1, access_2);

    let replay = http
        .post(format!("{}/oauth/token", srv.base_url))
        .form(&[
            ("grant_type", "refresh_token"),
            ("client_id", client_id.as_str()),
            ("refresh_token", refresh_1.as_str()),
        ])
        .send()
        .await
        .unwrap();
    assert_eq!(replay.status(), 400);

    // 6. Authenticated MCP initialize exposes instructions and tools/list exposes detailed schemas + OAuth securitySchemes.
    let init_resp: Value = http
        .post(format!("{}/mcp", srv.base_url))
        .bearer_auth(&access_2)
        .json(&json!({"jsonrpc":"2.0","id":10,"method":"initialize","params":{"protocolVersion":"2025-03-26"}}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let instructions = init_resp["result"]["instructions"].as_str().unwrap();
    assert!(instructions.contains("memory_propose"));
    assert!(instructions.contains("memory_invocations"));

    let tools_resp: Value = http
        .post(format!("{}/mcp", srv.base_url))
        .bearer_auth(&access_2)
        .json(&json!({"jsonrpc":"2.0","id":2,"method":"tools/list"}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let tools = tools_resp["result"]["tools"].as_array().unwrap();
    assert_eq!(tools.len(), 9);
    assert_eq!(tools[0]["securitySchemes"][0]["type"], "oauth2");
    assert_eq!(
        tools[0]["_meta"]["securitySchemes"][0]["scopes"][0],
        "mcp:tools"
    );
    let propose_tool = tools
        .iter()
        .find(|t| t["name"] == "memory_propose")
        .unwrap();
    assert_eq!(
        propose_tool["inputSchema"]["properties"]["proposals"]["items"]["properties"]["op"]["oneOf"]
            .as_array()
            .unwrap()
            .len(),
        8
    );
    let resolve_tool = tools
        .iter()
        .find(|t| t["name"] == "memory_resolve")
        .unwrap();
    assert!(
        resolve_tool["inputSchema"]["properties"]["event"]["properties"]["kind"]["enum"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v == "user_message")
    );

    // 7. MCP tools/call propose + explain + undo_batch works with Bearer API token too.
    let propose_resp: Value = http
        .post(format!("{}/mcp", srv.base_url))
        .bearer_auth(api_token)
        .json(&json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "tools/call",
            "params": {
                "name": "memory_propose",
                "arguments": {
                    "namespace": "default",
                    "actor_role": "user",
                    "proposals": [{
                        "op": {
                            "op": "create",
                            "draft": {
                                "title": "Prefer English docs",
                                "cue": "Keep documentation in English except the Chinese name for Shiyi.",
                                "source_kind": "user_explicit",
                                "kind": "rule",
                                "conditions": { "always_boot": true }
                            }
                        },
                        "reason": "test"
                    }]
                }
            }
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(propose_resp["result"]["isError"], false);
    let batch_id = propose_resp["result"]["structuredContent"]["batch_id"]
        .as_str()
        .unwrap()
        .to_string();

    let undo_resp: Value = http
        .post(format!("{}/mcp", srv.base_url))
        .bearer_auth(api_token)
        .json(&json!({
            "jsonrpc": "2.0",
            "id": 4,
            "method": "tools/call",
            "params": {
                "name": "memory_undo_batch",
                "arguments": { "batch_id": batch_id }
            }
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(undo_resp["result"]["isError"], false);
    assert_eq!(
        undo_resp["result"]["structuredContent"]["reverted_claim_ids"]
            .as_array()
            .unwrap()
            .len(),
        1
    );

    // 8. Trigger a REST resolve (with secret to verify redaction) and an invalid MCP call,
    //    then inspect server-side invocation logs via REST and MCP memory_invocations.
    let res_resp: Value = http
        .post(format!("{}/v1/resolve", srv.base_url))
        .bearer_auth(api_token)
        .json(&json!({
            "context": { "scope": { "namespace": "default", "project": "shiyi", "agent": "antigravity" } },
            "event": { "kind": "user_message", "text": "check token sk-proj-abcdefghijklmnopqrstuvwxyz123456" }
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(res_resp["event_id"].is_string());

    let bad_mcp: Value = http
        .post(format!("{}/mcp", srv.base_url))
        .bearer_auth(api_token)
        .json(&json!({
            "jsonrpc": "2.0",
            "id": 5,
            "method": "tools/call",
            "params": {
                "name": "memory_propose",
                "arguments": { "actor_role": "writer", "proposals": [] }
            }
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(bad_mcp["error"]["code"], -32602);

    let inv_list: Value = http
        .get(format!("{}/v1/invocations", srv.base_url))
        .bearer_auth(api_token)
        .query(&[("limit", "20")])
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let entries = inv_list["entries"].as_array().unwrap();
    assert!(entries.len() >= 4);
    let resolve_entry = entries
        .iter()
        .find(|e| e["operation"] == "resolve" && e["transport"] == "rest")
        .unwrap();
    let qtext = resolve_entry["query_text"].as_str().unwrap();
    assert!(!qtext.contains("abcdefghijklmnopqrstuvwxyz"));
    assert!(qtext.contains("[REDACTED:OPENAI_KEY]"));

    let inv_stats: Value = http
        .get(format!("{}/v1/invocations/stats", srv.base_url))
        .bearer_auth(api_token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(inv_stats["total_calls"].as_u64().unwrap() >= 4);
    assert!(inv_stats["error_calls"].as_u64().unwrap() >= 1);
    assert!(
        inv_stats["recent_errors"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["operation"] == "memory_propose")
    );

    let mcp_stats: Value = http
        .post(format!("{}/mcp", srv.base_url))
        .bearer_auth(api_token)
        .json(&json!({
            "jsonrpc": "2.0",
            "id": 6,
            "method": "tools/call",
            "params": {
                "name": "memory_invocations",
                "arguments": { "mode": "stats", "since_hours": 1 }
            }
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(mcp_stats["result"]["isError"], false);
    assert!(
        mcp_stats["result"]["structuredContent"]["total_calls"]
            .as_u64()
            .unwrap()
            >= 4
    );
}
