use std::{collections::BTreeMap, fs};
#[cfg(not(feature = "local"))]
use std::{
    sync::{Arc, Mutex, atomic::AtomicBool},
    time::Duration,
};

#[cfg(not(feature = "local"))]
use axum::{
    Json, Router,
    extract::State,
    http::{HeaderMap, StatusCode, header},
    response::IntoResponse,
    routing::post,
};
use serde_json::{Value, json};
#[cfg(all(unix, not(feature = "local")))]
use shiyi::backend::serve_relay;
#[cfg(not(feature = "local"))]
use shiyi::backend::{Backend, check_server_version};
#[cfg(feature = "local")]
use shiyi::config::parse_dotenv;
use shiyi::{
    config::{ClientConfigOverrides, resolve_client_config_with},
    mcp_stdio::serve_stdio_io,
};
#[cfg(not(feature = "local"))]
use shiyi_engine::{MemoryEngine, mcp::handle_mcp_request};
#[cfg(not(feature = "local"))]
use shiyi_proto::{EventKind, ResolveContext, ResolveEvent, VERSION};
use tempfile::tempdir;

fn env_map(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> + use<> {
    let map: BTreeMap<String, String> = pairs.iter().map(|&(k, v)| (k.into(), v.into())).collect();
    move |k: &str| map.get(k).cloned()
}

#[cfg(not(feature = "local"))]
fn seed_boot_rule(db: &std::path::Path) -> Arc<MemoryEngine> {
    let eng = Arc::new(MemoryEngine::open(db).unwrap());
    let seed = json!({"namespace":"default","actor_role":"user","actor_id":"hxwu","proposals":[{"reason":"seed","op":{"op":"create","draft":{"key":"workflow/commit","kind":"rule","source_kind":"user_explicit","title":"Commit locally","cue":"Commit verified units locally.","conditions":{"always_boot":true}}}}]});
    eng.submit_batch(&serde_json::from_value(seed).unwrap())
        .unwrap();
    eng
}

#[cfg(not(feature = "local"))]
#[tokio::test]
async fn remote_config_stdio_reload_resolve_and_version_check() {
    let dir = tempdir().unwrap();
    let missing_err = serve_stdio_io(
        ClientConfigOverrides::default(),
        env_map(&[
            ("SHIYI_CONFIG_DIR", dir.path().to_str().unwrap()),
            ("SHIYI_DB", "/tmp/local.db"),
        ]),
        std::io::Cursor::new(""),
        &mut Vec::new(),
    )
    .await
    .unwrap_err();
    assert!(
        missing_err.contains("remote server URL is not configured")
            && missing_err.contains("shiyi-local")
    );
    let cfg_dir = dir.path().join("client");
    fs::create_dir_all(&cfg_dir).unwrap();
    let dotenv_path = cfg_dir.join(".env");
    fs::write(&dotenv_path, "SHIYI_TOKEN=tok-v1\n").unwrap();

    let eng = seed_boot_rule(&dir.path().join("server.db"));
    let tok = Arc::new(Mutex::new("tok-v1".to_string()));
    let rot_env = dotenv_path.clone();
    let app = Router::new()
        .route(
            "/mcp",
            post(
                move |State((eng, tok)): State<(Arc<MemoryEngine>, Arc<Mutex<String>>)>,
                      headers: HeaderMap,
                      Json(body): Json<Value>| {
                    let rot_env = rot_env.clone();
                    async move {
                        let want = format!("Bearer {}", tok.lock().unwrap());
                        if headers
                            .get(header::AUTHORIZATION)
                            .and_then(|v| v.to_str().ok())
                            != Some(want.as_str())
                        {
                            return (StatusCode::UNAUTHORIZED, "unauthorized").into_response();
                        }
                        if body.to_string().contains("secretvalue99887766") {
                            return (StatusCode::BAD_REQUEST, "unredacted secret").into_response();
                        }
                        let transport = headers
                            .get(shiyi_proto::TRANSPORT_HEADER)
                            .and_then(|v| v.to_str().ok())
                            .unwrap_or("mcp");
                        let resp = match handle_mcp_request(
                            &eng,
                            None,
                            transport,
                            "api-admin",
                            None,
                            body.clone(),
                        ) {
                            Some(v) => Json(v).into_response(),
                            None => StatusCode::ACCEPTED.into_response(),
                        };
                        if body.get("method").and_then(Value::as_str) == Some("ping") {
                            *tok.lock().unwrap() = "tok-v2".to_string();
                            fs::write(&rot_env, "SHIYI_TOKEN=tok-v2\n").unwrap();
                        }
                        resp
                    }
                },
            ),
        )
        .with_state((eng, tok));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let srv = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    fs::write(
        cfg_dir.join("client.json"),
        json!({ "url": format!("http://{addr}/"), "namespace": "team", "resolve_timeout_ms": 900 })
            .to_string(),
    )
    .unwrap();
    let cfg_env = env_map(&[("SHIYI_CONFIG_DIR", cfg_dir.to_str().unwrap())]);
    let composed = resolve_client_config_with(&ClientConfigOverrides::default(), &cfg_env);
    assert_eq!(
        composed.url.as_deref(),
        Some(format!("http://{addr}")).as_deref()
    );
    assert_eq!(composed.token.as_deref(), Some("tok-v1"));
    assert_eq!(
        (composed.namespace.as_str(), composed.resolve_timeout_ms),
        ("team", Some(900))
    );

    let state_dir = dir.path().join("state");
    let boot_ev = ResolveEvent {
        kind: EventKind::Boot,
        ..ResolveEvent::default()
    };
    let packed = Backend::open(&composed, state_dir.clone(), false)
        .unwrap()
        .resolve_and_pack("remote-sess-1", &ResolveContext::default(), boot_ev.clone())
        .await;
    assert!(!packed.stale_cache);
    assert!(packed.prompt_block.unwrap().contains("Commit locally"));

    let input = [
        json!({"jsonrpc":"2.0","id":1,"method":"ping"}).to_string(),
        json!({"jsonrpc":"2.0","method":"notifications/initialized"}).to_string(),
        json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"memory_search","arguments":{"query":"token sk-proj-secretvalue99887766"}}}).to_string(),
    ].join("\n") + "\n";
    let mut out = Vec::new();
    serve_stdio_io(
        ClientConfigOverrides::default(),
        &cfg_env,
        std::io::Cursor::new(input),
        &mut out,
    )
    .await
    .unwrap();
    srv.abort();

    // Offline new conversation reuses the shared ledger boot cache; non-boot events stay quiet.
    let offline_backend = Backend::open(&composed, state_dir, false).unwrap();
    let offline = offline_backend
        .resolve_and_pack("remote-sess-2", &ResolveContext::default(), boot_ev)
        .await;
    assert!(offline.stale_cache && offline.prompt_block.unwrap().contains("Commit locally"));
    let offline_tool = offline_backend
        .resolve_and_pack(
            "remote-sess-2",
            &ResolveContext::default(),
            ResolveEvent {
                kind: EventKind::ToolCall,
                ..ResolveEvent::default()
            },
        )
        .await;
    assert!(offline_tool.prompt_block.is_none());

    let responses: Vec<Value> = String::from_utf8(out)
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(
        (responses.len(), responses[1]["result"]["isError"].as_bool()),
        (2, Some(false))
    );
    let warned = AtomicBool::new(false);
    assert!(check_server_version(Some(&format!("v{VERSION}")), &warned).is_none());
    assert!(
        check_server_version(Some("9.9.9"), &warned)
            .unwrap()
            .contains("9.9.9")
    );
    assert!(check_server_version(Some("9.9.9"), &warned).is_none());
}

#[cfg(not(feature = "local"))]
#[tokio::test]
async fn remote_boot_timeout_floor_and_unix_relay_lifecycle() {
    let dir = tempdir().unwrap();
    let eng = seed_boot_rule(&dir.path().join("server.db"));
    let app = Router::new()
        .route(
            "/mcp",
            post(
                move |State(eng): State<Arc<MemoryEngine>>, Json(body): Json<Value>| async move {
                    tokio::time::sleep(Duration::from_millis(220)).await;
                    Json(handle_mcp_request(&eng, None, "hook", "api-admin", None, body).unwrap())
                },
            ),
        )
        .with_state(eng);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let srv = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    let state_dir = dir.path().join("state");
    let cfg = shiyi::config::ResolvedClientConfig {
        url: Some(format!("http://{addr}")),
        token: None,
        namespace: "default".into(),
        resolve_timeout_ms: Some(100),
        local_db_configured: false,
        state_dir: state_dir.clone(),
    };
    let boot_ev = ResolveEvent {
        kind: EventKind::Boot,
        ..ResolveEvent::default()
    };
    // Boot uses its 4s budget floor and succeeds even when delay (220ms) > resolve_timeout_ms (100ms).
    let packed = Backend::open(&cfg, state_dir.clone(), false)
        .unwrap()
        .resolve_and_pack("boot-floor-1", &ResolveContext::default(), boot_ev.clone())
        .await;
    assert!(!packed.stale_cache && packed.prompt_block.unwrap().contains("Commit locally"));

    #[cfg(unix)]
    {
        let relay_cfg = cfg.clone();
        let relay =
            tokio::spawn(async move { serve_relay(&relay_cfg, Duration::from_secs(5)).await });
        let sock = state_dir.join("relay.sock");
        for _ in 0..40 {
            if sock.exists() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(sock.exists());
        let via_relay = Backend::open(&cfg, state_dir, false)
            .unwrap()
            .resolve_and_pack("relay-sess-1", &ResolveContext::default(), boot_ev)
            .await;
        assert!(
            !via_relay.stale_cache && via_relay.prompt_block.unwrap().contains("Commit locally")
        );
        relay.abort();
        let _ = fs::remove_file(&sock);
    }
    srv.abort();
}

#[cfg(feature = "local")]
#[tokio::test]
async fn stdio_local_standalone_serves_mcp_tools_embed_config_and_invocations() {
    let dir = tempdir().unwrap();
    let db = dir.path().join("local.db");
    fs::write(
        dir.path().join("client.json"),
        json!({ "db_path": db.to_str().unwrap(), "namespace": "default" }).to_string(),
    )
    .unwrap();
    fs::write(
        dir.path().join(".env"),
        "SHIYI_EMBEDDING_URL=https://embed.example/v1\nSHIYI_EMBEDDING_API_KEY=k\nSHIYI_EMBEDDING_MODEL=m\n",
    )
    .unwrap();

    let parsed = parse_dotenv(
        "# c\nexport SHIYI_TOKEN=\"tok\\\"1\\\\2\"\nSHIYI_NAMESPACE='work' # comment\nSHIYI_TIMEOUT_MS=1200 # y\n",
    );
    assert_eq!(
        (
            parsed.get("SHIYI_TOKEN").map(String::as_str),
            parsed.get("SHIYI_NAMESPACE").map(String::as_str),
            parsed.get("SHIYI_TIMEOUT_MS").map(String::as_str),
        ),
        (Some("tok\"1\\2"), Some("work"), Some("1200"))
    );
    let cfg = resolve_client_config_with(
        &ClientConfigOverrides::default(),
        env_map(&[("SHIYI_CONFIG_DIR", dir.path().to_str().unwrap())]),
    );
    assert_eq!(cfg.db_path, db);
    assert_eq!(cfg.embedding.as_ref().unwrap().model, "m");
    assert_eq!(cfg.invocation_log_retention_days, 30);

    fs::remove_file(dir.path().join(".env")).unwrap();

    let input = [
        json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-03-26"}}).to_string(),
        json!({"jsonrpc":"2.0","method":"notifications/initialized"}).to_string(),
        "{invalid json".to_string(),
        json!({"jsonrpc":"2.0","id":2,"method":"tools/list"}).to_string(),
        json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"memory_propose","arguments":{
            "namespace":"default","actor_role":"user","proposals":[{
                "reason":"seed","op":{"op":"create","draft":{
                    "key":"stdio/local-test","scope":{"namespace":"default"},
                    "kind":"fact","source_kind":"user_explicit",
                    "title":"Local standalone works","cue":"Full local SQLite MCP + telemetry."
                }}
            }]
        }}}).to_string(),
        json!({"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"memory_get","arguments":{"id_or_key":"stdio/local-test"}}}).to_string(),
        json!({"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"memory_invocations","arguments":{"mode":"stats","since_hours":1}}}).to_string(),
    ]
    .join("\n")
        + "\n";

    let mut out = Vec::new();
    serve_stdio_io(
        ClientConfigOverrides::default(),
        env_map(&[("SHIYI_CONFIG_DIR", dir.path().to_str().unwrap())]),
        std::io::Cursor::new(input),
        &mut out,
    )
    .await
    .unwrap();

    let responses: Vec<Value> = String::from_utf8(out)
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(responses.len(), 6);
    assert_eq!(responses[0]["result"]["serverInfo"]["name"], "shiyi");
    assert_eq!(responses[1]["error"]["code"], -32700);
    assert_eq!(
        responses[2]["result"]["tools"].as_array().unwrap().len(),
        10
    );
    assert_eq!(responses[3]["result"]["isError"], false);
    assert_eq!(
        responses[4]["result"]["structuredContent"]["claim"]["title"],
        "Local standalone works"
    );
    assert_eq!(responses[5]["result"]["isError"], false);
    assert!(
        responses[5]["result"]["structuredContent"]["total_calls"]
            .as_u64()
            .unwrap()
            >= 2
    );
}
