//! Shared local runtime initialization and background embedding backfill.

use std::{path::Path, sync::Arc};

use crate::{
    MemoryEngine,
    embed::{EmbeddingConfig, OpenAiEmbedder},
    telemetry::InvocationLogger,
};

pub struct LocalRuntime {
    pub engine: Arc<MemoryEngine>,
    pub invocations: Option<Arc<InvocationLogger>>,
    pub embedding_model: Option<String>,
}

pub fn open_runtime(
    db_path: &Path,
    data_dir: &Path,
    embedding: Option<EmbeddingConfig>,
    retention_days: u64,
    long_lived: bool,
    log_prefix: &'static str,
) -> std::result::Result<LocalRuntime, String> {
    let mut engine =
        MemoryEngine::open(db_path).map_err(|e| format!("open db {}: {e}", db_path.display()))?;
    let embedding_model = if let Some(cfg) = embedding {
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
        spawn_backfill(engine.clone(), Some(model), log_prefix);
    }
    let invocations = (retention_days > 0)
        .then(|| {
            InvocationLogger::open(data_dir.join("invocations.db"), retention_days, long_lived)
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

pub fn spawn_backfill(engine: Arc<MemoryEngine>, model: Option<String>, prefix: &'static str) {
    tokio::spawn(async move {
        let res = tokio::task::spawn_blocking(move || engine.backfill_embeddings(25)).await;
        if let Some(m) = model {
            match res {
                Ok(Ok(n)) if n > 0 => {
                    eprintln!("{prefix}embedding backfill indexed {n} claims (model={m})")
                }
                Ok(Err(e)) => eprintln!("{prefix}embedding backfill failed (model={m}): {e}"),
                Err(e) => eprintln!("{prefix}embedding backfill task error: {e}"),
                _ => {}
            }
        }
    });
}
