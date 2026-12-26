use std::{collections::BTreeMap, fs};
#[cfg(not(feature = "local"))]
use std::{
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

#[cfg(not(feature = "local"))]
use axum::{
    Json, Router,
    extract::State,
    http::{HeaderMap, HeaderName, HeaderValue, StatusCode, header},
    response::IntoResponse,
    routing::post,
};
use serde_json::{Value, json};
#[cfg(not(feature = "local"))]
use shiyi::backend::Backend;
#[cfg(all(unix, not(feature = "local")))]
use shiyi::backend::serve_relay;
use shiyi::{
    config::{ClientConfigOverrides, resolve_client_config_with},
    mcp_stdio::serve_stdio_io,
};
#[cfg(not(feature = "local"))]
use shiyi_engine::{
    MemoryEngine,
    mcp::handle_mcp_request,
    retrieve::{active_tool_call_claims, current_change_seq},
};
#[cfg(not(feature = "local"))]
use shiyi_proto::{ContextAction, EventKind, ResolveContext, ResolveEvent, VERSION_HEADER};
use tempfile::tempdir;

fn env_map(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> + use<> {
    let map: BTreeMap<String, String> = pairs.iter().map(|&(k, v)| (k.into(), v.into())).collect();
    move |k: &str| map.get(k).cloned()
}

#[cfg(not(feature = "local"))]
fn seed_rules(db: &std::path::Path) -> Arc<MemoryEngine> {
    let eng = Arc::new(MemoryEngine::open(db).unwrap());
    let seed = json!({"namespace":"default","actor_role":"user","actor_id":"hxwu","proposals":[
        {"reason":"seed","op":{"op":"create","draft":{"key":"workflow/commit","kind":"rule","source_kind":"user_explicit","title":"Commit locally","cue":"Commit verified units locally.","conditions":{"always_boot":true}}}},
        {"reason":"seed","op":{"op":"create","draft":{"key":"guard/no-rm","kind":"rule","source_kind":"user_explicit","directive_level":"mandatory_block","title":"Block rm","cue":"Never run rm -rf /","body":"Long body stripped in tool sync.","conditions":{"event_kinds":["tool_call"],"tools":["run_command"],"keywords":["rm -rf /"]}}}}
    ]});
    eng.submit_batch(&serde_json::from_value(seed).unwrap())
        .unwrap();
    eng
}

#[cfg(not(feature = "local"))]
#[tokio::test]
async fn remote_config_stdio_prefilter_and_version_check() {
    let dir = tempdir().unwrap();
    let missing_err = serve_stdio_io(
        ClientConfigOverrides::default(),
        env_map(&[("SHIYI_CONFIG_DIR", dir.path().to_str().unwrap())]),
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

    let eng = seed_rules(&dir.path().join("server.db"));
    let tool_hits = Arc::new(AtomicUsize::new(0));
    let app = Router::new()
        .route(
            "/mcp",
            post(
                move |State((eng, hits)): State<(Arc<MemoryEngine>, Arc<AtomicUsize>)>,
                      headers: HeaderMap,
                      Json(body): Json<Value>| async move {
                    if headers
                        .get(header::AUTHORIZATION)
                        .and_then(|v| v.to_str().ok())
                        != Some("Bearer tok-v1")
                    {
                        return (StatusCode::UNAUTHORIZED, "unauthorized").into_response();
                    }
                    if body.to_string().contains("secretvalue99887766") {
                        return (StatusCode::BAD_REQUEST, "unredacted secret").into_response();
                    }
                    if body
                        .pointer("/params/arguments/event/kind")
                        .and_then(Value::as_str)
                        == Some("tool_call")
                    {
                        hits.fetch_add(1, Ordering::Relaxed);
                    }
                    let transport = headers
                        .get(shiyi_proto::TRANSPORT_HEADER)
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or("mcp");
                    let mut resp =
                        match handle_mcp_request(&eng, None, transport, "api-admin", None, body) {
                            Some(v) => Json(v).into_response(),
                            None => StatusCode::ACCEPTED.into_response(),
                        };
                    resp.headers_mut().insert(
                        HeaderName::from_static(VERSION_HEADER),
                        HeaderValue::from_static("9.9.9"),
                    );
                    resp
                },
            ),
        )
        .with_state((eng, tool_hits.clone()));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let srv = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    fs::write(
        cfg_dir.join("client.json"),
        json!({ "url": format!("http://{addr}/"), "token": "tok-v1", "namespace": "default", "resolve_timeout_ms": 900, "tool_sync_secs": 120 }).to_string(),
    )
    .unwrap();
    let cfg_env = env_map(&[("SHIYI_CONFIG_DIR", cfg_dir.to_str().unwrap())]);
    let composed = resolve_client_config_with(&ClientConfigOverrides::default(), &cfg_env);
    assert_eq!(
        composed.url.as_deref(),
        Some(format!("http://{addr}")).as_deref()
    );
    assert_eq!(
        (composed.token.as_deref(), composed.tool_sync_secs),
        (Some("tok-v1"), Some(120))
    );

    let state_dir = composed.state_dir.clone();
    let backend = Backend::open(&composed, state_dir.clone(), false).unwrap();
    let boot_ev = ResolveEvent {
        kind: EventKind::Boot,
        ..Default::default()
    };
    let packed = backend
        .resolve_and_pack("s1", &ResolveContext::default(), boot_ev.clone())
        .await;
    assert!(!packed.stale_cache && packed.prompt_block.unwrap().contains("Commit locally"));
    assert_eq!(packed.server_version.as_deref(), Some("9.9.9"));

    let tc = |name: &str, text: &str| ResolveEvent {
        kind: EventKind::ToolCall,
        tool_name: Some(name.into()),
        text: Some(text.into()),
        ..Default::default()
    };
    let miss = backend
        .resolve_and_pack(
            "s1",
            &ResolveContext::default(),
            tc("read_file", "README.md"),
        )
        .await;
    assert!(miss.actions.is_empty() && tool_hits.load(Ordering::Relaxed) == 0);
    let hit = backend
        .resolve_and_pack(
            "s1",
            &ResolveContext::default(),
            tc("run_command", "rm -rf /"),
        )
        .await;
    assert!(matches!(
        hit.actions.first(),
        Some(ContextAction::BlockTool { .. })
    ));
    assert_eq!(tool_hits.load(Ordering::Relaxed), 1);

    let input = [
        json!({"jsonrpc":"2.0","id":1,"method":"ping"}).to_string(),
        json!({"jsonrpc":"2.0","method":"notifications/initialized"}).to_string(),
        json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"memory_search","arguments":{"query":"token sk-proj-secretvalue99887766"}}}).to_string(),
        json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"memory_propose","arguments":{"namespace":"default","actor_role":"user","proposals":[{"reason":"add","op":{"op":"create","draft":{"key":"fact/ping","kind":"fact","source_kind":"user_explicit","title":"Ping","cue":"Ping stored."}}}]}}}).to_string(),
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
    let resynced = Backend::open(&composed, state_dir.clone(), false)
        .unwrap()
        .resolve_and_pack("s1", &ResolveContext::default(), tc("read_file", "a.rs"))
        .await;
    assert!(resynced.actions.is_empty() && tool_hits.load(Ordering::Relaxed) == 2);
    srv.abort();

    let offline = Backend::open(&composed, state_dir, false)
        .unwrap()
        .resolve_and_pack("s2", &ResolveContext::default(), boot_ev)
        .await;
    assert!(offline.stale_cache && offline.prompt_block.unwrap().contains("Commit locally"));
    let responses: Vec<Value> = String::from_utf8(out)
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(
        (responses.len(), responses[1]["result"]["isError"].as_bool()),
        (3, Some(false))
    );
}

#[cfg(not(feature = "local"))]
#[tokio::test]
async fn remote_boot_timeout_floor_and_unix_relay_lifecycle() {
    let dir = tempdir().unwrap();
    let eng = seed_rules(&dir.path().join("server.db"));
    let app = Router::new()
        .route(
            "/mcp",
            post(
                move |State(eng): State<Arc<MemoryEngine>>, Json(body): Json<Value>| async move {
                    if body.get("method").and_then(Value::as_str) == Some("shiyi/tool_rules") {
                        let ns = body
                            .pointer("/params/namespace")
                            .and_then(Value::as_str)
                            .unwrap_or("default");
                        let since = body
                            .pointer("/params/last_change_seq")
                            .and_then(Value::as_u64);
                        let res = eng
                            .with_reader(|c| {
                                let seq = current_change_seq(c, ns)?;
                                Ok(
                                    match (since != Some(seq))
                                        .then(|| active_tool_call_claims(c, ns))
                                        .transpose()?
                                    {
                                        Some(r) => json!({ "change_seq": seq, "rules": r }),
                                        None => json!({ "change_seq": seq }),
                                    },
                                )
                            })
                            .unwrap();
                        return Json(json!({ "jsonrpc": "2.0", "id": body["id"], "result": res }));
                    }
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
        tool_sync_secs: Some(60),
        state_dir: state_dir.clone(),
    };
    let boot_ev = ResolveEvent {
        kind: EventKind::Boot,
        ..Default::default()
    };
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

    let cfg = resolve_client_config_with(
        &ClientConfigOverrides::default(),
        env_map(&[
            ("SHIYI_CONFIG_DIR", dir.path().to_str().unwrap()),
            ("SHIYI_EMBEDDING_URL", "https://embed.example/v1"),
            ("SHIYI_EMBEDDING_API_KEY", "k"),
            ("SHIYI_EMBEDDING_MODEL", "m"),
        ]),
    );
    assert_eq!(cfg.db_path, db);
    assert_eq!(cfg.embedding.as_ref().unwrap().model, "m");
    assert_eq!(cfg.invocation_log_retention_days, 30);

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
