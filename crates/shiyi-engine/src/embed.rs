use std::{
    collections::{HashMap, VecDeque},
    sync::Mutex,
    time::Duration,
};

use reqwest::Client;
use serde::{Deserialize, Serialize};
use tokio::runtime::Handle;

use crate::{CoreError, Embedder, Result, VERSION};

const CACHE_CAPACITY: usize = 256;
const MIN_BATCH_TIMEOUT_MS: u64 = 15_000;
const BATCH_RATE_LIMIT_WAIT_SECS: u64 = 62;
const MAX_BATCH_RATE_LIMIT_RETRIES: usize = 3;

#[derive(Debug, Clone)]
pub struct EmbeddingConfig {
    pub url: String,
    pub api_key: String,
    pub model: String,
    pub dimensions: Option<usize>,
    pub timeout_ms: u64,
}

impl EmbeddingConfig {
    pub fn from_parts(
        url: Option<String>,
        api_key: Option<String>,
        model: Option<String>,
        dimensions: Option<usize>,
        timeout_ms: Option<u64>,
    ) -> Option<Self> {
        let trim = |v: Option<String>| v.map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
        Some(Self {
            url: trim(url)?,
            api_key: trim(api_key)?,
            model: trim(model)?,
            dimensions: dimensions.filter(|&d| d > 0),
            timeout_ms: timeout_ms.unwrap_or(800).max(100),
        })
    }

    pub fn model_key(&self) -> String {
        self.dimensions
            .map_or_else(|| self.model.clone(), |d| format!("{}@{d}", self.model))
    }
}

#[derive(Default)]
struct QueryCache {
    map: HashMap<String, Vec<f32>>,
    order: VecDeque<String>,
}

#[derive(Serialize)]
struct EmbedRequest<'a> {
    model: &'a str,
    input: &'a [String],
    #[serde(skip_serializing_if = "Option::is_none")]
    dimensions: Option<usize>,
}

#[derive(Deserialize)]
struct EmbedItem {
    #[serde(default)]
    index: usize,
    embedding: Vec<f32>,
}

#[derive(Deserialize)]
struct EmbedResponse {
    data: Vec<EmbedItem>,
}

pub struct OpenAiEmbedder {
    http: Client,
    runtime: Handle,
    cfg: EmbeddingConfig,
    model_key: String,
    cache: Mutex<QueryCache>,
}

impl OpenAiEmbedder {
    pub fn new(cfg: EmbeddingConfig, runtime: Handle) -> Result<Self> {
        let http = Client::builder()
            .user_agent(format!("shiyi/{VERSION}"))
            .pool_idle_timeout(Duration::from_secs(90))
            .build()
            .map_err(|e| CoreError::Validation(format!("init embedding http client: {e}")))?;
        let model_key = cfg.model_key();
        Ok(Self {
            http,
            runtime,
            cfg,
            model_key,
            cache: Mutex::new(QueryCache::default()),
        })
    }

    fn fetch_embeddings(
        &self,
        inputs: &[String],
        timeout: Duration,
        retry_429: bool,
    ) -> Result<Vec<Vec<f32>>> {
        if inputs.is_empty() {
            return Ok(Vec::new());
        }
        let payload = serde_json::to_vec(&EmbedRequest {
            model: &self.cfg.model,
            input: inputs,
            dimensions: self.cfg.dimensions,
        })?;
        let max_attempts = if retry_429 {
            MAX_BATCH_RATE_LIMIT_RETRIES + 1
        } else {
            1
        };
        for attempt in 0..max_attempts {
            let (http, url, key, bytes) = (
                self.http.clone(),
                self.cfg.url.clone(),
                self.cfg.api_key.clone(),
                payload.clone(),
            );
            let res = self.runtime.block_on(async move {
                let err = |msg: String| (None, CoreError::Validation(msg));
                let resp = http
                    .post(&url)
                    .bearer_auth(&key)
                    .header(reqwest::header::CONTENT_TYPE, "application/json")
                    .timeout(timeout)
                    .body(bytes)
                    .send()
                    .await
                    .map_err(|e| err(format!("embedding http error: {e}")))?;
                let status = resp.status();
                if !status.is_success() {
                    let wait = (status.as_u16() == 429).then(|| {
                        resp.headers()
                            .get(reqwest::header::RETRY_AFTER)
                            .and_then(|v| v.to_str().ok())
                            .and_then(|s| s.parse().ok())
                            .unwrap_or(BATCH_RATE_LIMIT_WAIT_SECS)
                    });
                    let snippet: String = resp
                        .text()
                        .await
                        .unwrap_or_default()
                        .chars()
                        .take(200)
                        .collect();
                    return Err((
                        wait,
                        CoreError::Validation(format!(
                            "embedding API returned {status}: {snippet}"
                        )),
                    ));
                }
                let mut parsed: EmbedResponse = resp
                    .json()
                    .await
                    .map_err(|e| err(format!("invalid embedding json: {e}")))?;
                parsed.data.sort_by_key(|i| i.index);
                Ok(parsed.data.into_iter().map(|i| i.embedding).collect())
            });
            match res {
                Ok(vecs) => return Ok(vecs),
                Err((Some(wait), _)) if retry_429 && attempt + 1 < max_attempts => {
                    eprintln!(
                        "embedding batch rate-limited (429), sleeping {wait}s before retry..."
                    );
                    std::thread::sleep(Duration::from_secs(wait.clamp(5, 120)));
                }
                Err((_, e)) => return Err(e),
            }
        }
        Err(CoreError::Validation(
            "embedding batch retries exhausted".into(),
        ))
    }
}

impl Embedder for OpenAiEmbedder {
    fn model_id(&self) -> &str {
        &self.model_key
    }

    fn embed(&self, text: &str) -> Result<Vec<f32>> {
        let key = text.trim();
        if key.is_empty() {
            return Ok(Vec::new());
        }
        let cache = self.cache.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(hit) = cache.map.get(key) {
            return Ok(hit.clone());
        }
        drop(cache);
        let vec = self
            .fetch_embeddings(
                &[key.into()],
                Duration::from_millis(self.cfg.timeout_ms),
                false,
            )?
            .pop()
            .ok_or_else(|| CoreError::Validation("empty embedding response".into()))?;
        let mut cache = self.cache.lock().unwrap_or_else(|e| e.into_inner());
        if !cache.map.contains_key(key) {
            if cache.order.len() >= CACHE_CAPACITY
                && let Some(oldest) = cache.order.pop_front()
            {
                cache.map.remove(&oldest);
            }
            cache.order.push_back(key.into());
        }
        cache.map.insert(key.into(), vec.clone());
        Ok(vec)
    }

    fn embed_batch(&self, texts: &[String]) -> Result<Vec<Vec<f32>>> {
        self.fetch_embeddings(
            texts,
            Duration::from_millis(self.cfg.timeout_ms.max(MIN_BATCH_TIMEOUT_MS)),
            true,
        )
    }
}
