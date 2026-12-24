//! Local Ollama provider adapter (`/api/chat` with `keep_alive` and HTTP `404` -> `ollama pull`)
//! (`REQ-007`, `NFR-001`, `ADR-002`, `ADR-004`).

use crate::config::{OllamaConfig, is_localhost_url};
use crate::error::ProxyError;
use crate::proxy::providers::{
    ChatMessage, ChatRequest, ChatResponse, build_http_client, summarize_error_body,
};
use serde::{Deserialize, Serialize};
use std::time::Instant;

/// Ollama HTTP client wrapping `reqwest` (`rustls-tls`) for local inference.
#[derive(Debug, Clone)]
pub struct OllamaClient {
    http: reqwest::Client,
    base_url: String,
    default_keep_alive: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OllamaOptions {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub temperature: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub num_predict: Option<u32>,
}

/// Serialized payload for `POST /api/chat`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OllamaChatRequest {
    pub model: String,
    pub messages: Vec<ChatMessage>,
    pub stream: bool,
    pub keep_alive: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub options: Option<OllamaOptions>,
}

#[derive(Debug, Clone, Deserialize)]
struct OllamaChatMessageResponse {
    content: String,
}

#[derive(Debug, Clone, Deserialize)]
struct OllamaChatResponse {
    #[serde(default)]
    model: String,
    message: OllamaChatMessageResponse,
    #[serde(default)]
    done_reason: Option<String>,
    #[serde(default)]
    prompt_eval_count: Option<u64>,
    #[serde(default)]
    eval_count: Option<u64>,
}

/// Ollama options passed to `POST /api/embeddings` (`ADR-004`: `num_gpu = 0` keeps embeddings on CPU/RAM).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct OllamaEmbedOptions {
    pub num_gpu: u32,
}

/// Serialized payload for `POST /api/embeddings`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OllamaEmbedRequest {
    pub model: String,
    pub prompt: String,
    pub keep_alive: String,
    pub options: OllamaEmbedOptions,
}

#[derive(Debug, Clone, Deserialize)]
struct OllamaEmbedResponse {
    #[serde(default)]
    embedding: Vec<f32>,
}

#[derive(Debug, Clone, Deserialize)]
struct OllamaTagEntry {
    name: String,
}

#[derive(Debug, Clone, Deserialize)]
struct OllamaTagsResponse {
    #[serde(default)]
    models: Vec<OllamaTagEntry>,
}

impl OllamaClient {
    /// Builds an [`OllamaClient`] from [`OllamaConfig`].
    pub fn from_config(cfg: &OllamaConfig) -> Result<Self, ProxyError> {
        Self::new(&cfg.base_url, &cfg.keep_alive, cfg.request_timeout_secs)
    }

    /// Creates an [`OllamaClient`] targeting `base_url` with a default `keep_alive` duration.
    pub fn new(
        base_url: impl Into<String>,
        default_keep_alive: impl Into<String>,
        timeout_secs: u64,
    ) -> Result<Self, ProxyError> {
        let http = build_http_client("ollama", timeout_secs)?;
        Ok(Self {
            http,
            base_url: base_url.into().trim_end_matches('/').to_string(),
            default_keep_alive: default_keep_alive.into(),
        })
    }

    pub fn base_url(&self) -> &str {
        &self.base_url
    }

    /// Returns `true` when Ollama targets loopback (`127.0.0.1`, `localhost`, `[::1]`).
    pub fn is_local(&self) -> bool {
        is_localhost_url(&self.base_url)
    }

    /// Builds the `/api/chat` JSON payload from a normalized [`ChatRequest`].
    pub fn build_chat_payload(&self, req: &ChatRequest) -> OllamaChatRequest {
        let options = if req.temperature.is_some() || req.max_tokens.is_some() {
            Some(OllamaOptions {
                temperature: req.temperature,
                num_predict: req.max_tokens,
            })
        } else {
            None
        };

        OllamaChatRequest {
            model: req.model.clone(),
            messages: req.messages.clone(),
            stream: false,
            keep_alive: req
                .keep_alive
                .clone()
                .unwrap_or_else(|| self.default_keep_alive.clone()),
            options,
        }
    }

    /// Executes `POST {base_url}/api/chat` against the local Ollama server.
    pub async fn complete(&self, req: &ChatRequest) -> Result<ChatResponse, ProxyError> {
        let url = format!("{}/api/chat", self.base_url);
        let payload = self.build_chat_payload(req);
        let started = Instant::now();

        let response = self
            .http
            .post(&url)
            .json(&payload)
            .send()
            .await
            .map_err(|err| {
                if err.is_connect() || err.is_timeout() {
                    ProxyError::OllamaUnreachable {
                        base_url: self.base_url.clone(),
                        detail: err.to_string(),
                    }
                } else {
                    ProxyError::Http {
                        provider: "ollama".to_string(),
                        status: None,
                        detail: err.to_string(),
                    }
                }
            })?;

        let status = response.status().as_u16();
        let body = response.text().await.map_err(|err| ProxyError::Http {
            provider: "ollama".to_string(),
            status: Some(status),
            detail: format!("Error reading response body: {err}"),
        })?;

        if !(200..300).contains(&status) {
            return Err(Self::map_http_status(status, &body, &req.model));
        }

        let latency_ms = started.elapsed().as_millis() as u64;
        Self::parse_chat_response(&body, &req.model, latency_ms)
    }

    /// Builds the `/api/embeddings` JSON payload enforcing `options.num_gpu` (`ADR-004`).
    pub fn build_embed_payload(
        &self,
        model: &str,
        prompt: &str,
        num_gpu: u32,
    ) -> OllamaEmbedRequest {
        OllamaEmbedRequest {
            model: model.to_string(),
            prompt: prompt.to_string(),
            keep_alive: self.default_keep_alive.clone(),
            options: OllamaEmbedOptions { num_gpu },
        }
    }

    /// Executes `POST {base_url}/api/embeddings` (default `nomic-embed-text` with `options.num_gpu = 0`
    /// so embeddings stay on CPU/RAM and never evict `qwen2.5:7b` from 6 GB VRAM, `ADR-004`).
    pub async fn embed(
        &self,
        model: &str,
        prompt: &str,
        num_gpu: u32,
    ) -> Result<Vec<f32>, ProxyError> {
        let url = format!("{}/api/embeddings", self.base_url);
        let payload = self.build_embed_payload(model, prompt, num_gpu);

        let response = self
            .http
            .post(&url)
            .json(&payload)
            .send()
            .await
            .map_err(|err| {
                if err.is_connect() || err.is_timeout() {
                    ProxyError::OllamaUnreachable {
                        base_url: self.base_url.clone(),
                        detail: err.to_string(),
                    }
                } else {
                    ProxyError::Http {
                        provider: "ollama".to_string(),
                        status: None,
                        detail: err.to_string(),
                    }
                }
            })?;

        let status = response.status().as_u16();
        let body = response.text().await.map_err(|err| ProxyError::Http {
            provider: "ollama".to_string(),
            status: Some(status),
            detail: format!("Error reading embeddings response: {err}"),
        })?;

        if !(200..300).contains(&status) {
            return Err(Self::map_http_status(status, &body, model));
        }

        Self::parse_embed_response(&body, model)
    }

    /// Queries `GET /api/tags` on the local Ollama server to discover installed model names.
    ///
    /// Uses a short 3-second timeout so interactive CLI menus stay snappy when Ollama is offline.
    pub async fn list_models(&self) -> Result<Vec<String>, ProxyError> {
        let endpoint = format!("{}/api/tags", self.base_url);
        let short_http = build_http_client("ollama", 3)?;
        let response = short_http
            .get(&endpoint)
            .send()
            .await
            .map_err(|err| ProxyError::OllamaUnreachable {
                base_url: self.base_url.clone(),
                detail: err.to_string(),
            })?;

        let status = response.status().as_u16();
        let body = response.text().await.map_err(|err| ProxyError::Http {
            provider: "ollama".to_string(),
            status: Some(status),
            detail: format!("Error reading /api/tags response: {err}"),
        })?;

        if !(200..300).contains(&status) {
            return Err(Self::map_http_status(status, &body, "tags"));
        }

        Self::parse_tags_response(&body)
    }

    /// Parses an Ollama `/api/tags` JSON response into a sorted, deduplicated list of model names.
    pub fn parse_tags_response(body: &str) -> Result<Vec<String>, ProxyError> {
        let parsed: OllamaTagsResponse =
            serde_json::from_str(body).map_err(|err| ProxyError::InvalidResponse {
                provider: "ollama".to_string(),
                detail: format!("Invalid JSON from Ollama /api/tags: {err}"),
            })?;

        let mut models: Vec<String> = parsed
            .models
            .into_iter()
            .map(|m| m.name.trim().to_string())
            .filter(|m| !m.is_empty())
            .collect();
        models.sort();
        models.dedup();
        Ok(models)
    }

    /// Parses an Ollama `/api/embeddings` JSON response into a non-empty `Vec<f32>`.
    pub fn parse_embed_response(body: &str, model: &str) -> Result<Vec<f32>, ProxyError> {
        let parsed: OllamaEmbedResponse =
            serde_json::from_str(body).map_err(|err| ProxyError::InvalidResponse {
                provider: "ollama".to_string(),
                detail: format!("Invalid JSON from Ollama /api/embeddings ({model}): {err}"),
            })?;

        if parsed.embedding.is_empty() {
            return Err(ProxyError::InvalidResponse {
                provider: "ollama".to_string(),
                detail: format!("Ollama /api/embeddings returned an empty vector for '{model}'"),
            });
        }

        Ok(parsed.embedding)
    }

    /// Maps non-2xx Ollama HTTP status codes to actionable domain [`ProxyError`]s.
    pub fn map_http_status(status: u16, body: &str, model: &str) -> ProxyError {
        match status {
            404 => ProxyError::OllamaModelNotFound {
                model: model.to_string(),
            },
            401 | 403 => ProxyError::AuthenticationFailed {
                provider: "ollama".to_string(),
                status,
                env_var: None,
            },
            429 => ProxyError::RateLimited {
                provider: "ollama".to_string(),
                retry_after_secs: None,
            },
            _ => ProxyError::Http {
                provider: "ollama".to_string(),
                status: Some(status),
                detail: summarize_error_body(body),
            },
        }
    }

    /// Parses an Ollama `/api/chat` JSON response into a normalized [`ChatResponse`].
    pub fn parse_chat_response(
        body: &str,
        requested_model: &str,
        latency_ms: u64,
    ) -> Result<ChatResponse, ProxyError> {
        let parsed: OllamaChatResponse =
            serde_json::from_str(body).map_err(|err| ProxyError::InvalidResponse {
                provider: "ollama".to_string(),
                detail: format!("Invalid JSON from Ollama /api/chat: {err}"),
            })?;

        let model = if parsed.model.trim().is_empty() {
            requested_model.to_string()
        } else {
            parsed.model
        };

        Ok(ChatResponse {
            content: parsed.message.content,
            model,
            provider: "ollama".to_string(),
            prompt_tokens: parsed.prompt_eval_count.unwrap_or(0),
            completion_tokens: parsed.eval_count.unwrap_or(0),
            latency_ms,
            finish_reason: parsed.done_reason,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::proxy::providers::ChatMessage;

    #[test]
    fn providers_ollama_serializes_payload_with_keep_alive_and_options() {
        let cfg = OllamaConfig::default();
        let client = OllamaClient::from_config(&cfg).expect("build ollama client");
        assert!(client.is_local());

        let mut req = ChatRequest::new(
            "qwen2.5:7b",
            vec![
                ChatMessage::system("Eres un arquitecto SDD"),
                ChatMessage::user("Genera G0"),
            ],
        );
        req.max_tokens = Some(2048);

        let payload = client.build_chat_payload(&req);
        let value = serde_json::to_value(&payload).expect("serialize");

        assert_eq!(value["model"], "qwen2.5:7b");
        assert_eq!(value["stream"], false);
        assert_eq!(value["keep_alive"], "5m");
        assert_eq!(value["options"]["num_predict"], 2048);
        assert_eq!(value["messages"][0]["role"], "system");
        assert_eq!(value["messages"][1]["role"], "user");
    }

    #[test]
    fn providers_ollama_parses_chat_response_and_maps_http_errors() {
        let raw_ok = r##"{
            "model": "qwen2.5:7b",
            "message": { "role": "assistant", "content": "# G0 Intent\nContenido" },
            "done": true,
            "done_reason": "stop",
            "prompt_eval_count": 312,
            "eval_count": 148
        }"##;

        let resp = OllamaClient::parse_chat_response(raw_ok, "qwen2.5:7b", 842)
            .expect("parse valid ollama response");
        assert_eq!(resp.provider, "ollama");
        assert_eq!(resp.model, "qwen2.5:7b");
        assert_eq!(resp.prompt_tokens, 312);
        assert_eq!(resp.completion_tokens, 148);
        assert_eq!(resp.latency_ms, 842);
        assert_eq!(resp.finish_reason.as_deref(), Some("stop"));
        assert!(resp.content.contains("G0 Intent"));

        // 404 -> actionable `ollama pull` error
        let err_404 = OllamaClient::map_http_status(404, r#"{"error":"model not found"}"#, "qwen2.5:7b");
        assert!(matches!(
            err_404,
            ProxyError::OllamaModelNotFound { ref model } if model == "qwen2.5:7b"
        ));
        assert!(err_404.to_string().contains("ollama pull qwen2.5:7b"));

        // 401 & 429
        assert!(matches!(
            OllamaClient::map_http_status(401, "unauthorized", "qwen2.5:7b"),
            ProxyError::AuthenticationFailed { status: 401, .. }
        ));
        assert!(matches!(
            OllamaClient::map_http_status(429, "slow down", "qwen2.5:7b"),
            ProxyError::RateLimited { .. }
        ));
    }

    #[test]
    fn providers_ollama_embed_payload_sets_num_gpu_zero_and_parses_vector() {
        let cfg = OllamaConfig::default();
        let client = OllamaClient::from_config(&cfg).expect("build client");

        let payload =
            client.build_embed_payload(&cfg.embed_model, "ADR-003 SQLite vector search", cfg.embed_num_gpu);
        let value = serde_json::to_value(&payload).expect("serialize embed payload");

        assert_eq!(value["model"], "nomic-embed-text");
        assert_eq!(value["prompt"], "ADR-003 SQLite vector search");
        assert_eq!(value["keep_alive"], "5m");
        assert_eq!(value["options"]["num_gpu"], 0);

        let vec = OllamaClient::parse_embed_response(
            r#"{"embedding": [0.25, -0.5, 0.75]}"#,
            "nomic-embed-text",
        )
        .expect("parse valid embedding");
        assert_eq!(vec, vec![0.25f32, -0.5, 0.75]);

        let err_empty = OllamaClient::parse_embed_response(r#"{"embedding": []}"#, "nomic-embed-text")
            .expect_err("empty embedding must fail");
        assert!(matches!(err_empty, ProxyError::InvalidResponse { .. }));
    }

    #[test]
    fn providers_ollama_parses_tags_response_sorted_and_deduped() {
        let json = r#"{
            "models": [
                {"name": "qwen2.5:7b"},
                {"name": "nomic-embed-text:latest"},
                {"name": "qwen2.5:3b"},
                {"name": "qwen2.5:7b"}
            ]
        }"#;
        let models = OllamaClient::parse_tags_response(json).expect("parse tags");
        assert_eq!(
            models,
            vec!["nomic-embed-text:latest", "qwen2.5:3b", "qwen2.5:7b"]
        );
    }
}
