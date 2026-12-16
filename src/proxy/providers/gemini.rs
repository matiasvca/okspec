//! Native Google Gemini REST API adapter (`generateContent`) (`REQ-007`, `NFR-002`, `NFR-003`,
//! `ADR-002`, `ADR-004`).
//!
//! Security guarantees:
//! - API keys are stored exclusively in [`SecretString`] (resolved from `api_key_env` in memory).
//! - Credentials are transmitted via the `x-goog-api-key` HTTP header rather than URL query
//!   parameters so transport errors or URL logs can never leak the secret.

use crate::config::{
    ByokKind, ByokProviderConfig, ResolvedByokProvider, SecretString, is_localhost_url,
};
use crate::error::ProxyError;
use crate::proxy::providers::{
    ChatRequest, ChatResponse, ChatRole, build_http_client, parse_retry_after_secs,
    resolve_byok_secret_with, sanitize_error_detail, summarize_error_body,
};
use serde::{Deserialize, Serialize};
use std::env;
use std::time::Instant;

/// Native Google Gemini REST client wrapping `reqwest` (`rustls-tls`).
#[derive(Debug, Clone)]
pub struct GeminiClient {
    http: reqwest::Client,
    provider_name: String,
    base_url: String,
    api_key: SecretString,
    api_key_env: Option<String>,
}

/// Text part within a Gemini content turn.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct GeminiPart {
    pub text: String,
}

/// System instruction container sent at top level (`systemInstruction`).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct GeminiSystemInstruction {
    pub parts: Vec<GeminiPart>,
}

/// Conversation turn sent in `contents`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct GeminiContent {
    pub role: String,
    pub parts: Vec<GeminiPart>,
}

/// Generation hyperparameters sent in `generationConfig`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct GeminiGenerationConfig {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub temperature: Option<f32>,
    #[serde(rename = "maxOutputTokens", skip_serializing_if = "Option::is_none")]
    pub max_output_tokens: Option<u32>,
}

/// Serialized payload for `POST {base_url}/models/{model}:generateContent`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct GeminiGenerateContentRequest {
    #[serde(rename = "systemInstruction", skip_serializing_if = "Option::is_none")]
    pub system_instruction: Option<GeminiSystemInstruction>,
    pub contents: Vec<GeminiContent>,
    #[serde(rename = "generationConfig", skip_serializing_if = "Option::is_none")]
    pub generation_config: Option<GeminiGenerationConfig>,
}

#[derive(Debug, Clone, Deserialize)]
struct GeminiGenerateContentResponse {
    #[serde(default)]
    candidates: Vec<GeminiCandidate>,
    #[serde(rename = "usageMetadata", default)]
    usage_metadata: Option<GeminiUsageMetadata>,
    #[serde(rename = "modelVersion", default)]
    model_version: Option<String>,
    #[serde(rename = "promptFeedback", default)]
    prompt_feedback: Option<GeminiPromptFeedback>,
}

#[derive(Debug, Clone, Deserialize)]
struct GeminiCandidate {
    #[serde(default)]
    content: Option<GeminiCandidateContent>,
    #[serde(rename = "finishReason", default)]
    finish_reason: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
struct GeminiCandidateContent {
    #[serde(default)]
    parts: Vec<GeminiResponsePart>,
}

#[derive(Debug, Clone, Deserialize)]
struct GeminiResponsePart {
    #[serde(default)]
    text: Option<String>,
    #[serde(default)]
    thought: Option<bool>,
}

#[derive(Debug, Clone, Deserialize)]
struct GeminiUsageMetadata {
    #[serde(rename = "promptTokenCount", default)]
    prompt_token_count: u64,
    #[serde(rename = "candidatesTokenCount", default)]
    candidates_token_count: u64,
}

#[derive(Debug, Clone, Deserialize)]
struct GeminiPromptFeedback {
    #[serde(rename = "blockReason", default)]
    block_reason: Option<String>,
}

impl GeminiClient {
    /// Builds a [`GeminiClient`] from an already-resolved BYOK provider configuration.
    pub fn from_resolved(resolved: &ResolvedByokProvider) -> Result<Self, ProxyError> {
        if resolved.kind != ByokKind::Gemini {
            return Err(ProxyError::NoAvailableProvider {
                reason: format!(
                    "El proveedor '{}' tiene kind `{}` y no puede construir un GeminiClient",
                    resolved.name, resolved.kind
                ),
            });
        }

        Self::new(
            resolved.name.clone(),
            resolved.base_url.clone(),
            resolved.api_key.clone(),
            Some(resolved.api_key_env.clone()),
            resolved.timeout_secs,
        )
    }

    /// Builds a [`GeminiClient`] directly from a [`ByokProviderConfig`], reading the secret
    /// strictly from the environment variable named in `cfg.api_key_env`.
    pub fn from_byok_config(
        provider_name: &str,
        cfg: &ByokProviderConfig,
    ) -> Result<Self, ProxyError> {
        Self::from_byok_config_with_env(provider_name, cfg, |k| env::var(k))
    }

    /// Race-free variant of [`Self::from_byok_config`] with an injected env lookup for offline tests.
    pub fn from_byok_config_with_env<F>(
        provider_name: &str,
        cfg: &ByokProviderConfig,
        env_lookup: F,
    ) -> Result<Self, ProxyError>
    where
        F: Fn(&str) -> Result<String, env::VarError>,
    {
        if cfg.kind != ByokKind::Gemini {
            return Err(ProxyError::NoAvailableProvider {
                reason: format!(
                    "El proveedor '{provider_name}' tiene kind `{}` y no es un proveedor Gemini",
                    cfg.kind
                ),
            });
        }

        let base_url = cfg
            .effective_base_url(provider_name)
            .map_err(|err| ProxyError::NoAvailableProvider {
                reason: err.to_string(),
            })?;
        let api_key = resolve_byok_secret_with(provider_name, cfg, env_lookup)?;

        Self::new(
            provider_name,
            base_url,
            api_key,
            Some(cfg.api_key_env.clone()),
            cfg.timeout_secs,
        )
    }

    /// General constructor for Google Gemini REST endpoints.
    pub fn new(
        provider_name: impl Into<String>,
        base_url: impl Into<String>,
        api_key: SecretString,
        api_key_env: Option<String>,
        timeout_secs: u64,
    ) -> Result<Self, ProxyError> {
        let name = provider_name.into();
        let http = build_http_client(&name, timeout_secs)?;
        Ok(Self {
            http,
            provider_name: name,
            base_url: base_url.into().trim_end_matches('/').to_string(),
            api_key,
            api_key_env,
        })
    }

    pub fn name(&self) -> &str {
        &self.provider_name
    }

    pub fn base_url(&self) -> &str {
        &self.base_url
    }

    pub fn api_key_env(&self) -> Option<&str> {
        self.api_key_env.as_deref()
    }

    /// Returns `true` only when the endpoint targets loopback (`127.0.0.1`, `localhost`, `[::1]`).
    pub fn is_local(&self) -> bool {
        is_localhost_url(&self.base_url)
    }

    /// Builds the `generateContent` endpoint URL without embedding any API key in the query string.
    pub fn endpoint_url(&self, model: &str) -> String {
        let clean_model = model.trim().strip_prefix("models/").unwrap_or(model.trim());
        format!("{}/models/{clean_model}:generateContent", self.base_url)
    }

    /// Translates a provider-agnostic [`ChatRequest`] into a Gemini `generateContent` payload.
    pub fn build_chat_payload(&self, req: &ChatRequest) -> GeminiGenerateContentRequest {
        let mut system_chunks = Vec::new();
        let mut contents = Vec::new();

        for msg in &req.messages {
            match msg.role {
                ChatRole::System => {
                    if !msg.content.trim().is_empty() {
                        system_chunks.push(msg.content.as_str());
                    }
                }
                ChatRole::User => {
                    contents.push(GeminiContent {
                        role: "user".to_string(),
                        parts: vec![GeminiPart {
                            text: msg.content.clone(),
                        }],
                    });
                }
                ChatRole::Assistant => {
                    contents.push(GeminiContent {
                        role: "model".to_string(),
                        parts: vec![GeminiPart {
                            text: msg.content.clone(),
                        }],
                    });
                }
            }
        }

        // Gemini requires at least one turn in `contents`.
        if contents.is_empty() {
            contents.push(GeminiContent {
                role: "user".to_string(),
                parts: vec![GeminiPart {
                    text: "Continue following the system instructions.".to_string(),
                }],
            });
        }

        let system_instruction = if system_chunks.is_empty() {
            None
        } else {
            Some(GeminiSystemInstruction {
                parts: vec![GeminiPart {
                    text: system_chunks.join("\n\n"),
                }],
            })
        };

        let generation_config = if req.temperature.is_some() || req.max_tokens.is_some() {
            Some(GeminiGenerationConfig {
                temperature: req.temperature,
                max_output_tokens: req.max_tokens,
            })
        } else {
            None
        };

        GeminiGenerateContentRequest {
            system_instruction,
            contents,
            generation_config,
        }
    }

    /// Executes `POST {base_url}/models/{model}:generateContent` authenticating via `x-goog-api-key`.
    pub async fn complete(&self, req: &ChatRequest) -> Result<ChatResponse, ProxyError> {
        let url = self.endpoint_url(&req.model);
        let payload = self.build_chat_payload(req);
        let started = Instant::now();

        let response = self
            .http
            .post(&url)
            .header("x-goog-api-key", self.api_key.expose_secret())
            .json(&payload)
            .send()
            .await
            .map_err(|err| ProxyError::Http {
                provider: self.provider_name.clone(),
                status: None,
                detail: sanitize_error_detail(&err.to_string(), Some(&self.api_key)),
            })?;

        let status = response.status().as_u16();
        let retry_after = response
            .headers()
            .get("retry-after")
            .and_then(|v| v.to_str().ok())
            .map(str::to_string);

        let body = response.text().await.map_err(|err| ProxyError::Http {
            provider: self.provider_name.clone(),
            status: Some(status),
            detail: sanitize_error_detail(
                &format!("Error reading HTTP response: {err}"),
                Some(&self.api_key),
            ),
        })?;

        if !(200..300).contains(&status) {
            return Err(self.map_http_status(status, retry_after.as_deref(), &body));
        }

        let latency_ms = started.elapsed().as_millis() as u64;
        self.parse_chat_response(&body, &req.model, latency_ms)
    }

    /// Maps non-2xx Gemini HTTP status codes to actionable [`ProxyError`]s without exposing secrets.
    pub fn map_http_status(
        &self,
        status: u16,
        retry_after_header: Option<&str>,
        body: &str,
    ) -> ProxyError {
        let lower_body = body.to_ascii_lowercase();
        let is_gemini_invalid_key_400 = status == 400
            && (lower_body.contains("api_key_invalid")
                || lower_body.contains("api key not valid")
                || lower_body.contains("invalid api key"));

        if matches!(status, 401 | 403) || is_gemini_invalid_key_400 {
            return ProxyError::AuthenticationFailed {
                provider: self.provider_name.clone(),
                status,
                env_var: self.api_key_env.clone(),
            };
        }

        match status {
            429 => ProxyError::RateLimited {
                provider: self.provider_name.clone(),
                retry_after_secs: parse_retry_after_secs(retry_after_header),
            },
            _ => ProxyError::Http {
                provider: self.provider_name.clone(),
                status: Some(status),
                detail: sanitize_error_detail(&summarize_error_body(body), Some(&self.api_key)),
            },
        }
    }

    /// Parses a Gemini `generateContent` JSON response into a normalized [`ChatResponse`].
    pub fn parse_chat_response(
        &self,
        body: &str,
        requested_model: &str,
        latency_ms: u64,
    ) -> Result<ChatResponse, ProxyError> {
        let parsed: GeminiGenerateContentResponse =
            serde_json::from_str(body).map_err(|err| ProxyError::InvalidResponse {
                provider: self.provider_name.clone(),
                detail: format!("Invalid JSON from Gemini generateContent: {err}"),
            })?;

        let candidate = parsed.candidates.into_iter().next().ok_or_else(|| {
            let block_detail = parsed
                .prompt_feedback
                .and_then(|fb| fb.block_reason)
                .map(|r| format!(" (prompt blocked: {r})"))
                .unwrap_or_default();
            ProxyError::InvalidResponse {
                provider: self.provider_name.clone(),
                detail: format!("Gemini response contains no `candidates`{block_detail}"),
            }
        })?;

        let parts = candidate
            .content
            .map(|c| c.parts)
            .unwrap_or_default();

        // Filter out Gemini 2.5 reasoning/thought parts so Markdown artifacts stay clean.
        let non_thought_texts: Vec<&str> = parts
            .iter()
            .filter(|p| p.thought != Some(true))
            .filter_map(|p| p.text.as_deref())
            .filter(|t| !t.is_empty())
            .collect();

        let content = if !non_thought_texts.is_empty() {
            non_thought_texts.join("")
        } else {
            parts
                .iter()
                .filter_map(|p| p.text.as_deref())
                .filter(|t| !t.is_empty())
                .collect::<Vec<_>>()
                .join("")
        };

        if content.trim().is_empty() {
            return Err(ProxyError::InvalidResponse {
                provider: self.provider_name.clone(),
                detail: "Gemini response contains no text in `candidates[0].content.parts`"
                    .to_string(),
            });
        }

        let usage = parsed.usage_metadata.unwrap_or(GeminiUsageMetadata {
            prompt_token_count: 0,
            candidates_token_count: 0,
        });

        let model = parsed
            .model_version
            .filter(|m| !m.trim().is_empty())
            .unwrap_or_else(|| requested_model.to_string());

        Ok(ChatResponse {
            content,
            model,
            provider: self.provider_name.clone(),
            prompt_tokens: usage.prompt_token_count,
            completion_tokens: usage.candidates_token_count,
            latency_ms,
            finish_reason: candidate.finish_reason,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::DEFAULT_GEMINI_BASE_URL;
    use crate::proxy::providers::ChatMessage;
    use std::collections::HashMap;

    fn sample_resolved_gemini(secret: &str) -> ResolvedByokProvider {
        ResolvedByokProvider {
            name: "gemini".to_string(),
            kind: ByokKind::Gemini,
            base_url: DEFAULT_GEMINI_BASE_URL.to_string(),
            model: "gemini-2.5-pro".to_string(),
            api_key_env: "GEMINI_API_KEY".to_string(),
            api_key: SecretString::new(secret),
            input_cost_per_1m_usd: 1.25,
            output_cost_per_1m_usd: 10.0,
            timeout_secs: 90,
        }
    }

    #[test]
    fn providers_gemini_serializes_payload_endpoint_without_key_and_parses_response() {
        let secret = "AIzaSyFakeSecretMustNeverLeakInUrlOrLogs999";
        let client = GeminiClient::from_resolved(&sample_resolved_gemini(secret))
            .expect("build gemini client");
        assert!(!client.is_local());
        assert_eq!(client.name(), "gemini");

        let url = client.endpoint_url("models/gemini-2.5-pro");
        assert_eq!(
            url,
            "https://generativelanguage.googleapis.com/v1beta/models/gemini-2.5-pro:generateContent"
        );
        assert!(!url.contains(secret));
        assert!(!url.contains("key="));

        let mut req = ChatRequest::new(
            "gemini-2.5-pro",
            vec![
                ChatMessage::system("Regla 1: Hexagonal."),
                ChatMessage::system("Regla 2: Local-first."),
                ChatMessage::user("Diseña G2"),
                ChatMessage::assistant("Borrador previo"),
                ChatMessage::user("Añade ADR-004"),
            ],
        );
        req.temperature = Some(0.15);
        req.max_tokens = Some(4096);

        let payload = client.build_chat_payload(&req);
        let value = serde_json::to_value(&payload).expect("serialize gemini payload");
        assert_eq!(
            value["systemInstruction"]["parts"][0]["text"],
            "Regla 1: Hexagonal.\n\nRegla 2: Local-first."
        );
        assert_eq!(value["contents"][0]["role"], "user");
        assert_eq!(value["contents"][1]["role"], "model");
        assert_eq!(value["contents"][2]["role"], "user");
        assert_eq!(value["generationConfig"]["maxOutputTokens"], 4096);

        // Response includes a Gemini 2.5 thought part that must be filtered from the artifact output.
        let raw_ok = r##"{
            "candidates": [
                {
                    "content": {
                        "role": "model",
                        "parts": [
                            { "text": "internal reasoning...", "thought": true },
                            { "text": "# G2 — Arquitectura\n" },
                            { "text": "Contenido aprobado." }
                        ]
                    },
                    "finishReason": "STOP"
                }
            ],
            "usageMetadata": {
                "promptTokenCount": 710,
                "candidatesTokenCount": 290,
                "totalTokenCount": 1000
            },
            "modelVersion": "gemini-2.5-pro"
        }"##;

        let resp = client
            .parse_chat_response(raw_ok, "gemini-2.5-pro", 640)
            .expect("parse gemini response");
        assert_eq!(resp.provider, "gemini");
        assert_eq!(resp.model, "gemini-2.5-pro");
        assert_eq!(resp.content, "# G2 — Arquitectura\nContenido aprobado.");
        assert_eq!(resp.prompt_tokens, 710);
        assert_eq!(resp.completion_tokens, 290);
        assert_eq!(resp.latency_ms, 640);
        assert_eq!(resp.finish_reason.as_deref(), Some("STOP"));
    }

    #[test]
    fn providers_gemini_maps_errors_and_redacts_api_key_everywhere() {
        let secret = "AIzaSyTopSecretGeminiKeyDoNotExpose123";
        let client = GeminiClient::from_resolved(&sample_resolved_gemini(secret))
            .expect("build gemini client");

        let debug_str = format!("{client:?}");
        assert!(debug_str.contains("[REDACTED]"));
        assert!(!debug_str.contains(secret));

        // 401/403 and Gemini's 400 API_KEY_INVALID -> AuthenticationFailed naming only env var
        for (status, body) in [
            (401, "unauthorized"),
            (403, "forbidden"),
            (
                400,
                r#"{"error":{"code":400,"message":"API key not valid","details":[{"reason":"API_KEY_INVALID"}]}}"#,
            ),
        ] {
            let err = client.map_http_status(status, None, body);
            assert!(matches!(
                err,
                ProxyError::AuthenticationFailed {
                    status: s,
                    ref env_var,
                    ..
                } if s == status && env_var.as_deref() == Some("GEMINI_API_KEY")
            ));
            let msg = err.to_string();
            assert!(msg.contains("GEMINI_API_KEY"));
            assert!(!msg.contains(secret));
        }

        // 429 rate limit
        let err_429 = client.map_http_status(429, Some("12"), "resource exhausted");
        assert!(matches!(
            err_429,
            ProxyError::RateLimited {
                retry_after_secs: Some(12),
                ..
            }
        ));

        // 500 body echoing secret must be sanitized
        let err_500 = client.map_http_status(500, None, &format!("upstream echoed {secret} in trace"));
        assert!(matches!(err_500, ProxyError::Http { status: Some(500), .. }));
        assert!(!err_500.to_string().contains(secret));
        assert!(err_500.to_string().contains("[REDACTED]"));

        // Missing env var fails cleanly via ByokProviderConfig
        let cfg = ByokProviderConfig {
            kind: ByokKind::Gemini,
            base_url: None,
            api_key_env: "GEMINI_API_KEY".to_string(),
            model: "gemini-2.5-pro".to_string(),
            enabled: true,
            input_cost_per_1m_usd: Some(1.25),
            output_cost_per_1m_usd: Some(10.0),
            timeout_secs: 60,
        };
        let empty_env: HashMap<&str, &str> = HashMap::new();
        let missing = GeminiClient::from_byok_config_with_env("gemini", &cfg, |k| {
            empty_env
                .get(k)
                .map(|v| (*v).to_string())
                .ok_or(env::VarError::NotPresent)
        })
        .expect_err("missing env var must error");
        assert!(matches!(
            missing,
            ProxyError::MissingApiKeyEnv {
                ref provider,
                ref env_var,
            } if provider == "gemini" && env_var == "GEMINI_API_KEY"
        ));

        // Empty candidates with safety blockReason
        let blocked = r#"{"candidates": [], "promptFeedback": {"blockReason": "SAFETY"}}"#;
        let err_blocked = client
            .parse_chat_response(blocked, "gemini-2.5-pro", 50)
            .expect_err("blocked response must fail");
        assert!(matches!(err_blocked, ProxyError::InvalidResponse { .. }));
        assert!(err_blocked.to_string().contains("SAFETY"));
    }
}
