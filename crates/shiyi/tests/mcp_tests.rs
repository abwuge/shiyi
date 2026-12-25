use std::{collections::BTreeMap, fs};
#[cfg(not(feature = "local"))]
use std::{
    io::{self, BufRead, Read},
    path::PathBuf,
    sync::{Arc, Mutex, atomic::AtomicBool},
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
#[cfg(not(feature = "local"))]
use shiyi::client::check_server_version;
use shiyi::{
    config::{ClientConfigOverrides, parse_dotenv, resolve_client_config_with},
    mcp_stdio::serve_stdio_io,
};
#[cfg(not(feature = "local"))]
use shiyi_core::{MemoryEngine, mcp::handle_mcp_request};
use tempfile::tempdir;

fn env_map(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
    let map: BTreeMap<String, String> = pairs.iter().map(|&(k, v)| (k.into(), v.into())).collect();
    move |k: &str| map.get(k).cloned()
}

#[cfg(not(feature = "local"))]
type LineHook = Box<dyn FnOnce() + Send>;
#[cfg(not(feature = "local"))]
struct ScriptedLines(Vec<(String, Option<LineHook>)>, usize);
#[cfg(not(feature = "local"))]
impl Read for ScriptedLines {
    fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
        Ok(0)
    }
}
#[cfg(not(feature = "local"))]
impl BufRead for ScriptedLines {
    fn fill_buf(&mut self) -> io::Result<&[u8]> {
        Ok(&[])
    }
    fn consume(&mut self, _: usize) {}
    fn read_line(&mut self, buf: &mut String) -> io::Result<usize> {
        let Some((line, hook)) = self.0.get_mut(self.1) else {
            return Ok(0);
        };
        self.1 += 1;
        if let Some(cb) = hook.take() {
            cb();
        }
        buf.push_str(line);
        Ok(line.len())
    }
}

#[cfg(not(feature = "local"))]
#[test]
fn remote_config_precedence_supports_dotenv_client_json_and_overrides() {
    let dir = tempdir().unwrap();
    let cfg_dir = dir.path().join("shiyi");
    fs::create_dir_all(&cfg_dir).unwrap();

    let parsed = parse_dotenv(
        "# comment\nexport SHIYI_TOKEN=\"tok\\\"1\\\\2\"\nSHIYI_NAMESPACE='work' # ignored\nSHIYI_TIMEOUT_MS=1200 # inline comment\n",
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

    fs::write(
        cfg_dir.join("client.json"),
        r#"{ "url": "https://shiyi.example.com/", "namespace": "team", "resolve_timeout_ms": 900 }"#,
    )
    .unwrap();
    fs::write(cfg_dir.join(".env"), "SHIYI_TOKEN=from-dotenv\n").unwrap();

    let cfg_dir_s = cfg_dir.to_str().unwrap();
    let composed = resolve_client_config_with(
        &ClientConfigOverrides::default(),
        env_map(&[("SHIYI_CONFIG_DIR", cfg_dir_s)]),
    );
    assert_eq!(composed.url.as_deref(), Some("https://shiyi.example.com"));
    assert_eq!(composed.token.as_deref(), Some("from-dotenv"));
    assert_eq!(composed.namespace, "team");
    assert_eq!(composed.resolve_timeout_ms, Some(900));

    let custom_env = dir.path().join("secrets.env");
    fs::write(
        &custom_env,
        "SHIYI_TOKEN=from-custom-env\nSHIYI_NAMESPACE=custom\n",
    )
    .unwrap();
    let cli = resolve_client_config_with(
        &ClientConfigOverrides {
            url: Some("https://override.example.com/".into()),
            token: Some("cli-tok".into()),
            namespace: Some("cli-ns".into()),
            timeout_ms: Some(2500),
        },
        env_map(&[
            ("SHIYI_CONFIG_DIR", cfg_dir_s),
            ("SHIYI_ENV_FILE", custom_env.to_str().unwrap()),
            ("SHIYI_TOKEN", "env-tok"),
        ]),
    );
    assert_eq!(cli.url.as_deref(), Some("https://override.example.com"));
    assert_eq!(cli.token.as_deref(), Some("cli-tok"));
    assert_eq!(cli.namespace, "cli-ns");
    assert_eq!(cli.resolve_timeout_ms, Some(2500));
}

#[cfg(not(feature = "local"))]
#[tokio::test]
async fn stdio_remote_forwards_bearer_token_redacts_and_hot_reloads_on_401() {
    let dir = tempdir().unwrap();

    // Missing URL fails cleanly rather than silently creating a local database.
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

    let engine = Arc::new(MemoryEngine::open(dir.path().join("server.db")).unwrap());
    let expected_token = Arc::new(Mutex::new("tok-v1".to_string()));
    let state = (engine.clone(), expected_token.clone());
    let app = Router::new()
        .route(
            "/mcp",
            post(
                |State((eng, tok)): State<(Arc<MemoryEngine>, Arc<Mutex<String>>)>,
                 headers: HeaderMap,
                 Json(body): Json<Value>| async move {
                    let want = format!("Bearer {}", tok.lock().unwrap());
                    let got = headers
                        .get(header::AUTHORIZATION)
                        .and_then(|v| v.to_str().ok());
                    if got != Some(want.as_str()) {
                        return (StatusCode::UNAUTHORIZED, "unauthorized").into_response();
                    }
                    if body.to_string().contains("secretvalue99887766") {
                        return (StatusCode::BAD_REQUEST, "unredacted secret").into_response();
                    }
                    match handle_mcp_request(&eng, None, "api-admin", None, body) {
                        Some(v) => Json(v).into_response(),
                        None => StatusCode::ACCEPTED.into_response(),
                    }
                },
            ),
        )
        .with_state(state);

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let srv = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    let cfg_dir = dir.path().join("client");
    fs::create_dir_all(&cfg_dir).unwrap();
    fs::write(
        cfg_dir.join("client.json"),
        json!({ "url": format!("http://{addr}") }).to_string(),
    )
    .unwrap();
    let dotenv_path = cfg_dir.join(".env");
    fs::write(&dotenv_path, "SHIYI_TOKEN=tok-v1\n").unwrap();

    let rot_tok = expected_token.clone();
    let rot_env = PathBuf::from(&dotenv_path);
    let reader = ScriptedLines(
        vec![
            (json!({"jsonrpc":"2.0","id":1,"method":"ping"}).to_string() + "\n", None),
            (json!({"jsonrpc":"2.0","method":"notifications/initialized"}).to_string() + "\n", None),
            (
                json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"memory_search","arguments":{"query":"token sk-proj-secretvalue99887766"}}}).to_string() + "\n",
                Some(Box::new(move || {
                    *rot_tok.lock().unwrap() = "tok-v2".to_string();
                    fs::write(&rot_env, "SHIYI_TOKEN=tok-v2\n").unwrap();
                })),
            ),
        ],
        0,
    );

    let mut out = Vec::new();
    serve_stdio_io(
        ClientConfigOverrides::default(),
        env_map(&[("SHIYI_CONFIG_DIR", cfg_dir.to_str().unwrap())]),
        reader,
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
    assert_eq!(responses[0]["id"], 1);
    assert!(responses[0]["result"].is_object());
    assert_eq!(responses[1]["id"], 2);
    assert_eq!(responses[1]["result"]["isError"], false);

    // Version mismatch warns once and normalizes leading 'v'.
    let warned = AtomicBool::new(false);
    assert!(check_server_version(Some(&format!("v{}", shiyi_core::VERSION)), &warned).is_none());
    let msg = check_server_version(Some("9.9.9"), &warned).unwrap();
    assert!(msg.contains("9.9.9") && msg.contains(shiyi_core::VERSION));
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

    // Clear embedding env before running offline stdio test (no network call).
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
    // Local standalone mode records invocations.db and serves memory_invocations!
    assert_eq!(responses[5]["result"]["isError"], false);
    assert!(
        responses[5]["result"]["structuredContent"]["total_calls"]
            .as_u64()
            .unwrap()
            >= 2
    );
}
