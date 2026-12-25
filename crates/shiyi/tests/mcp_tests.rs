#[cfg(not(feature = "local"))]
use std::sync::{Arc, Mutex, atomic::AtomicBool};
use std::{collections::BTreeMap, fs};

#[cfg(not(feature = "local"))]
use axum::{
    Json, Router,
    extract::State,
    http::{HeaderMap, StatusCode, header},
    response::IntoResponse,
    routing::post,
};
use serde_json::{Value, json};
#[cfg(not(feature = "local"))]
use shiyi::backend::{Backend, check_server_version};
use shiyi::{
    config::{ClientConfigOverrides, parse_dotenv, resolve_client_config_with},
    mcp_stdio::serve_stdio_io,
};
#[cfg(not(feature = "local"))]
use shiyi_core::{MemoryEngine, mcp::handle_mcp_request};
#[cfg(not(feature = "local"))]
use shiyi_proto::{EventKind, ResolveContext, ResolveEvent, VERSION};
use tempfile::tempdir;

fn env_map(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
    let map: BTreeMap<String, String> = pairs.iter().map(|&(k, v)| (k.into(), v.into())).collect();
    move |k: &str| map.get(k).cloned()
}

#[cfg(not(feature = "local"))]
#[tokio::test]
async fn remote_config_stdio_reload_resolve_and_version_check() {
    let dir = tempdir().unwrap();
    let parsed = parse_dotenv(
        "# comment\nexport SHIYI_TOKEN=\"tok\\\"1\\\\2\"\nSHIYI_NAMESPACE='work' # ignored\nSHIYI_TIMEOUT_MS=1200 # inline\n",
    );
    assert_eq!(
        parsed.get("SHIYI_TOKEN").map(String::as_str),
        Some("tok\"1\\2")
    );
    assert_eq!(
        parsed.get("SHIYI_NAMESPACE").map(String::as_str),
        Some("work")
    );
    assert_eq!(
        parsed.get("SHIYI_TIMEOUT_MS").map(String::as_str),
        Some("1200")
    );

    let mut empty_out = Vec::new();
    let missing_err = serve_stdio_io(
        ClientConfigOverrides::default(),
        env_map(&[("SHIYI_CONFIG_DIR", dir.path().to_str().unwrap())]),
        std::io::Cursor::new(""),
        &mut empty_out,
    )
    .await
    .unwrap_err();
    assert!(missing_err.contains("remote server URL is not configured"));

    let cfg_dir = dir.path().join("client");
    fs::create_dir_all(&cfg_dir).unwrap();
    let dotenv_path = cfg_dir.join(".env");
    fs::write(&dotenv_path, "SHIYI_TOKEN=tok-v1\n").unwrap();

    let engine = Arc::new(MemoryEngine::open(dir.path().join("server.db")).unwrap());
    let expected_token = Arc::new(Mutex::new("tok-v1".to_string()));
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
                        let resp =
                            match handle_mcp_request(&eng, None, "api-admin", None, body.clone()) {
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
        .with_state((engine.clone(), expected_token.clone()));

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let srv = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    fs::write(
        cfg_dir.join("client.json"),
        json!({ "url": format!("http://{addr}/"), "namespace": "team", "resolve_timeout_ms": 900 })
            .to_string(),
    )
    .unwrap();

    let composed = resolve_client_config_with(
        &ClientConfigOverrides::default(),
        env_map(&[("SHIYI_CONFIG_DIR", cfg_dir.to_str().unwrap())]),
    );
    assert_eq!(
        composed.url.as_deref(),
        Some(format!("http://{addr}")).as_deref()
    );
    assert_eq!(composed.token.as_deref(), Some("tok-v1"));
    assert_eq!(composed.namespace, "team");
    assert_eq!(composed.resolve_timeout_ms, Some(900));

    let remote_backend = Backend::open(&composed, dir.path().join("state"), false).unwrap();
    let packed = remote_backend
        .resolve_and_pack(
            "remote-sess",
            &ResolveContext::default(),
            ResolveEvent {
                kind: EventKind::Boot,
                ..ResolveEvent::default()
            },
        )
        .await;
    assert!(!packed.stale_cache);

    let input = [
        json!({"jsonrpc":"2.0","id":1,"method":"ping"}).to_string(),
        json!({"jsonrpc":"2.0","method":"notifications/initialized"}).to_string(),
        json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"memory_search","arguments":{"query":"token sk-proj-secretvalue99887766"}}}).to_string(),
    ]
    .join("\n")
        + "\n";

    let mut out = Vec::new();
    serve_stdio_io(
        ClientConfigOverrides::default(),
        env_map(&[("SHIYI_CONFIG_DIR", cfg_dir.to_str().unwrap())]),
        std::io::Cursor::new(input),
        &mut out,
    )
    .await
    .unwrap();
    srv.abort();

    let responses: Vec<Value> = String::from_utf8(out)
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(responses.len(), 2);
    assert_eq!(responses[1]["result"]["isError"], false);

    let warned = AtomicBool::new(false);
    assert!(check_server_version(Some(&format!("v{VERSION}")), &warned).is_none());
    let msg = check_server_version(Some("9.9.9"), &warned).unwrap();
    assert!(msg.contains("9.9.9") && msg.contains(VERSION));
    assert!(check_server_version(Some("9.9.9"), &warned).is_none());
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

    let parsed = parse_dotenv("export SHIYI_NAMESPACE='work' # comment\n");
    assert_eq!(
        parsed.get("SHIYI_NAMESPACE").map(String::as_str),
        Some("work")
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
