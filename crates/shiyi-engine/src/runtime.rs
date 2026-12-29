//! Shared local runtime initialization, MCP dispatch, and background embedding backfill.

use std::{path::PathBuf, sync::Arc};

use serde_json::Value;

use crate::{
    MemoryEngine,
    embed::{EmbeddingConfig, OpenAiEmbedder},
    mcp::handle_mcp_request,
    telemetry::InvocationLogger,
};

#[derive(Clone)]
pub struct LocalRuntime {
    pub engine: Arc<MemoryEngine>,
    pub invocations: Option<Arc<InvocationLogger>>,
    pub embedding_model: Option<String>,
}

#[derive(Debug, Clone)]
pub struct RuntimeConfig {
    pub db_path: PathBuf,
    pub data_dir: PathBuf,
    pub embedding: Option<EmbeddingConfig>,
    pub retention_days: u64,
}

impl RuntimeConfig {
    pub fn open(&self, long_lived: bool) -> Result<LocalRuntime, String> {
        let db_path = &self.db_path;
        let retention_days = self.retention_days;
        let mut engine = MemoryEngine::open(db_path)
            .map_err(|e| format!("open db {}: {e}", db_path.display()))?;
        let embedding_model = if let Some(cfg) = self.embedding.clone() {
            let key = cfg.model_key();
            let emb = OpenAiEmbedder::new(cfg, tokio::runtime::Handle::current())
                .map_err(|e| format!("init embedder: {e}"))?;
            engine = engine.with_embedder(Arc::new(emb));
            Some(key)
        } else {
            None
        };
        let engine = Arc::new(engine);
        if long_lived && let Some(model) = embedding_model.clone() {
            spawn_backfill(engine.clone(), model);
        }
        let invocations = (retention_days > 0)
            .then(|| {
                InvocationLogger::open(
                    self.data_dir.join("invocations.db"),
                    retention_days,
                    long_lived,
                )
                .map(Arc::new)
                .map_err(|e| format!("open invocations db: {e}"))
            })
            .transpose()?;
        Ok(LocalRuntime {
            engine,
            invocations,
            embedding_model,
        })
    }
}

impl LocalRuntime {
    pub async fn dispatch_mcp(
        &self,
        transport: &'static str,
        caller_id: String,
        oauth_scope: Option<&'static str>,
        body: Value,
    ) -> std::result::Result<Option<Value>, String> {
        if let Some(model) = self.embedding_model.clone()
            && body.pointer("/params/name").and_then(Value::as_str) == Some("memory_maintain")
        {
            spawn_backfill(self.engine.clone(), model);
        }
        let runtime = self.clone();
        tokio::task::spawn_blocking(move || {
            handle_mcp_request(
                &runtime.engine,
                runtime.invocations.as_deref(),
                transport,
                &caller_id,
                oauth_scope,
                body,
            )
        })
        .await
        .map_err(|e| e.to_string())
    }
}

pub fn spawn_backfill(engine: Arc<MemoryEngine>, model: String) {
    tokio::spawn(async move {
        match tokio::task::spawn_blocking(move || engine.backfill_embeddings(25)).await {
            Ok(Ok(n)) if n > 0 => {
                eprintln!("embedding backfill indexed {n} claims (model={model})")
            }
            Ok(Err(e)) => eprintln!("embedding backfill failed (model={model}): {e}"),
            Err(e) => eprintln!("embedding backfill task error: {e}"),
            _ => {}
        }
    });
}
