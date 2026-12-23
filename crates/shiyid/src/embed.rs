use std::{
    collections::{HashMap, VecDeque},
    sync::Mutex,
    time::Duration,
};

use reqwest::Client;
use serde::{Deserialize, Serialize};
use shiyi_core::{CoreError, Embedder, Result};
use tokio::runtime::Handle;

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
    pub fn model_key(&self) -> String {
        match self.dimensions {
            Some(dims) => format!("{}@{dims}", self.model),
            None => self.model.clone(),
        }
    }
}

#[derive(Default)]
struct QueryCache {
    map: HashMap<String, Vec<f32>>,
    order: VecDeque<String>,
}

impl QueryCache {
    fn get(&self, key: &str) -> Option<Vec<f32>> {
        self.map.get(key).cloned()
    }

    fn insert(&mut self, key: String, vec: Vec<f32>) {
        if let Some(slot) = self.map.get_mut(&key) {
            *slot = vec;
            return;
        }
        if self.order.len() >= CACHE_CAPACITY
            && let Some(oldest) = self.order.pop_front()
        {
            self.map.remove(&oldest);
        }
        self.order.push_back(key.clone());
        self.map.insert(key, vec);
    }
}

#[derive(Serialize)]
struct EmbedRequest<'a> {
    model: &'a str,
    input: &'a [String],
    #[serde(skip_serializing_if = "Option::is_none")]
    dimensions: Option<usize>,
}

#[derive(Deserialize)]
struct EmbedResponse {
    data: Vec<EmbedItem>,
}

#[derive(Deserialize)]
struct EmbedItem {
    #[serde(default)]
    index: usize,
    embedding: Vec<f32>,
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
            .user_agent(concat!("shiyid/", env!("CARGO_PKG_VERSION")))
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
        let body = EmbedRequest {
            model: &self.cfg.model,
            input: inputs,
            dimensions: self.cfg.dimensions,
        };
        let payload = serde_json::to_vec(&body)?;
        let max_attempts = if retry_429 {
            MAX_BATCH_RATE_LIMIT_RETRIES + 1
        } else {
            1
        };
        for attempt in 0..max_attempts {
            let http = self.http.clone();
            let url = self.cfg.url.clone();
            let api_key = self.cfg.api_key.clone();
            let bytes = payload.clone();
            let res = self.runtime.block_on(async move {
                let resp = http
                    .post(&url)
                    .bearer_auth(&api_key)
                    .header(reqwest::header::CONTENT_TYPE, "application/json")
                    .timeout(timeout)
                    .body(bytes)
                    .send()
                    .await
                    .map_err(|e| {
                        (
                            None,
                            CoreError::Validation(format!("embedding http error: {e}")),
                        )
                    })?;
                let status = resp.status();
                if !status.is_success() {
                    let retry_after = resp
                        .headers()
                        .get(reqwest::header::RETRY_AFTER)
                        .and_then(|v| v.to_str().ok())
                        .and_then(|s| s.parse::<u64>().ok());
                    let text = resp.text().await.unwrap_or_default();
                    let snippet: String = text.chars().take(200).collect();
                    return Err((
                        (status.as_u16() == 429)
                            .then_some(retry_after.unwrap_or(BATCH_RATE_LIMIT_WAIT_SECS)),
                        CoreError::Validation(format!(
                            "embedding API returned {status}: {snippet}"
                        )),
                    ));
                }
                let mut parsed: EmbedResponse = resp.json().await.map_err(|e| {
                    (
                        None,
                        CoreError::Validation(format!("invalid embedding json: {e}")),
                    )
                })?;
                parsed.data.sort_by_key(|item| item.index);
                Ok(parsed.data.into_iter().map(|i| i.embedding).collect())
            });
            match res {
                Ok(vecs) => return Ok(vecs),
                Err((Some(wait_secs), _)) if retry_429 && attempt + 1 < max_attempts => {
                    eprintln!(
                        "embedding batch rate-limited (429), sleeping {wait_secs}s before retry..."
                    );
                    std::thread::sleep(Duration::from_secs(wait_secs.clamp(5, 120)));
                }
                Err((_, err)) => return Err(err),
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
        if let Some(hit) = self
            .cache
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(key)
        {
            return Ok(hit);
        }
        let mut vecs = self.fetch_embeddings(
            &[key.to_string()],
            Duration::from_millis(self.cfg.timeout_ms),
            false,
        )?;
        let vec = vecs
            .pop()
            .ok_or_else(|| CoreError::Validation("empty embedding response".into()))?;
        self.cache
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(key.to_string(), vec.clone());
        Ok(vec)
    }

    fn embed_batch(&self, texts: &[String]) -> Result<Vec<Vec<f32>>> {
        let timeout = Duration::from_millis(self.cfg.timeout_ms.max(MIN_BATCH_TIMEOUT_MS));
        self.fetch_embeddings(texts, timeout, true)
    }
}
