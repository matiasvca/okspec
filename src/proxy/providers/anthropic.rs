//! Native Anthropic Messages API adapter (`/v1/messages`) (`REQ-007`, `NFR-002`, `NFR-003`,
//! `ADR-002`, `ADR-004`).
//!
//! Security guarantees:
//! - API keys are stored exclusively in [`SecretString`] (resolved from `api_key_env` in memory).
//! - Credentials are sent strictly via the `x-api-key` HTTP header alongside `anthropic-version`
//!   and are sanitized/redacted from all error messages and `Debug` output.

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

/// Default Anthropic API protocol version header required by `/v1/messages`.
pub const DEFAULT_ANTHROPIC_VERSION: &str = "2023-06-01";
/// Default `max_tokens` when `ChatRequest::max_tokens` is `None` (required field in Anthropic API).
pub const DEFAULT_ANTHROPIC_MAX_TOKENS: u32 = 4096;

/// Native Anthropic Messages HTTP client wrapping `reqwest` (`rustls-tls`).
#[derive(Debug, Clone)]
pub struct AnthropicClient {
    http: reqwest::Client,
    provider_name: String,
    base_url: String,
    api_key: SecretString,
    api_key_env: Option<String>,
    anthropic_version: String,
}

/// Conversation message in Anthropic `/v1/messages` format (`user` / `assistant` only).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AnthropicMessage {
    pub role: String,
    pub content: String,
}

/// Serialized payload for `POST {base_url}/messages`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct AnthropicMessagesRequest {
    pub model: String,
    pub max_tokens: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub system: Option<String>,
    pub messages: Vec<AnthropicMessage>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub temperature: Option<f32>,
    pub stream: bool,
}

#[derive(Debug, Clone, Deserialize)]
struct AnthropicMessagesResponse {
    #[serde(default)]
    model: Option<String>,
    #[serde(default)]
    content: Vec<AnthropicContentBlock>,
    #[serde(default)]
    stop_reason: Option<String>,
    #[serde(default)]
    usage: Option<AnthropicUsage>,
}

#[derive(Debug, Clone, Deserialize)]
struct AnthropicContentBlock {
    #[serde(rename = "type", default)]
    block_type: String,
    #[serde(default)]
    text: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
struct AnthropicUsage {
    #[serde(default)]
    input_tokens: u64,
    #[serde(default)]
    output_tokens: u64,
}

impl AnthropicClient {
    /// Builds an [`AnthropicClient`] from an already-resolved BYOK provider configuration.
    pub fn from_resolved(resolved: &ResolvedByokProvider) -> Result<Self, ProxyError> {
        if resolved.kind != ByokKind::Anthropic {
            return Err(ProxyError::NoAvailableProvider {
                reason: format!(
                    "El proveedor '{}' tiene kind `{}` y no puede construir un AnthropicClient",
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

    /// Builds an [`AnthropicClient`] directly from a [`ByokProviderConfig`], reading the secret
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
        if cfg.kind != ByokKind::Anthropic {
            return Err(ProxyError::NoAvailableProvider {
                reason: format!(
                    "El proveedor '{provider_name}' tiene kind `{}` y no es un proveedor Anthropic",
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

    /// General constructor for Anthropic Messages API endpoints.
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
            anthropic_version: DEFAULT_ANTHROPIC_VERSION.to_string(),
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

    pub fn anthropic_version(&self) -> &str {
        &self.anthropic_version
    }

    /// Returns `true` only when the endpoint targets loopback (`127.0.0.1`, `localhost`, `[::1]`).
    pub fn is_local(&self) -> bool {
        is_localhost_url(&self.base_url)
    }

    /// Builds the `/messages` endpoint URL.
    pub fn endpoint_url(&self) -> String {
        format!("{}/messages", self.base_url)
    }

    /// Translates a provider-agnostic [`ChatRequest`] into an Anthropic `/v1/messages` payload.
    pub fn build_chat_payload(&self, req: &ChatRequest) -> AnthropicMessagesRequest {
        let mut system_chunks = Vec::new();
        let mut messages = Vec::new();

        for msg in &req.messages {
            match msg.role {
                ChatRole::System => {
                    if !msg.content.trim().is_empty() {
                        system_chunks.push(msg.content.as_str());
                    }
                }
                ChatRole::User => {
                    messages.push(AnthropicMessage {
                        role: "user".to_string(),
                        content: msg.content.clone(),
                    });
                }
                ChatRole::Assistant => {
                    messages.push(AnthropicMessage {
                        role: "assistant".to_string(),
                        content: msg.content.clone(),
                    });
                }
            }
        }

        // Anthropic requires a non-empty `messages` array starting with a `user` turn.
        if messages.is_empty() {
            messages.push(AnthropicMessage {
                role: "user".to_string(),
                content: "Continue following the system instructions.".to_string(),
            });
        }

        let system = if system_chunks.is_empty() {
            None
        } else {
            Some(system_chunks.join("\n\n"))
        };

        AnthropicMessagesRequest {
            model: req.model.clone(),
            max_tokens: req.max_tokens.unwrap_or(DEFAULT_ANTHROPIC_MAX_TOKENS),
            system,
            messages,
            temperature: req.temperature,
            stream: false,
        }
    }

    /// Executes `POST {base_url}/messages` sending `x-api-key` and `anthropic-version` headers.
    pub async fn complete(&self, req: &ChatRequest) -> Result<ChatResponse, ProxyError> {
        let url = self.endpoint_url();
        let payload = self.build_chat_payload(req);
        let started = Instant::now();

        let response = self
            .http
            .post(&url)
            .header("x-api-key", self.api_key.expose_secret())
            .header("anthropic-version", &self.anthropic_version)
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

    /// Maps non-2xx Anthropic HTTP status codes (`401`, `403`, `429`, `5xx`/`529`) safely.
    pub fn map_http_status(
        &self,
        status: u16,
        retry_after_header: Option<&str>,
        body: &str,
    ) -> ProxyError {
        match status {
            401 | 403 => ProxyError::AuthenticationFailed {
                provider: self.provider_name.clone(),
                status,
                env_var: self.api_key_env.clone(),
            },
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

    /// Parses an Anthropic `/v1/messages` JSON response into a normalized [`ChatResponse`].
    pub fn parse_chat_response(
        &self,
        body: &str,
        requested_model: &str,
        latency_ms: u64,
    ) -> Result<ChatResponse, ProxyError> {
        let parsed: AnthropicMessagesResponse =
            serde_json::from_str(body).map_err(|err| ProxyError::InvalidResponse {
                provider: self.provider_name.clone(),
                detail: format!("Invalid JSON from Anthropic /v1/messages: {err}"),
            })?;

        let content: String = parsed
            .content
            .iter()
            .filter(|block| block.block_type == "text")
            .filter_map(|block| block.text.as_deref())
            .collect::<Vec<_>>()
            .join("");

        if content.trim().is_empty() {
            return Err(ProxyError::InvalidResponse {
                provider: self.provider_name.clone(),
                detail: "Anthropic response contains no `text` blocks in `content`"
                    .to_string(),
            });
        }

        let usage = parsed.usage.unwrap_or(AnthropicUsage {
            input_tokens: 0,
            output_tokens: 0,
        });

        let model = parsed
            .model
            .filter(|m| !m.trim().is_empty())
            .unwrap_or_else(|| requested_model.to_string());

        Ok(ChatResponse {
            content,
            model,
            provider: self.provider_name.clone(),
            prompt_tokens: usage.input_tokens,
            completion_tokens: usage.output_tokens,
            latency_ms,
            finish_reason: parsed.stop_reason,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::DEFAULT_ANTHROPIC_BASE_URL;
    use crate::proxy::providers::ChatMessage;
    use std::collections::HashMap;

    fn sample_resolved_anthropic(secret: &str) -> ResolvedByokProvider {
        ResolvedByokProvider {
            name: "anthropic".to_string(),
            kind: ByokKind::Anthropic,
            base_url: DEFAULT_ANTHROPIC_BASE_URL.to_string(),
            model: "claude-sonnet-4-20250514".to_string(),
            api_key_env: "ANTHROPIC_API_KEY".to_string(),
            api_key: SecretString::new(secret),
            input_cost_per_1m_usd: 3.0,
            output_cost_per_1m_usd: 15.0,
            timeout_secs: 120,
        }
    }

    #[test]
    fn providers_anthropic_serializes_payload_with_default_max_tokens_and_parses_response() {
        let secret = "sk-ant-api03-fake-secret-must-not-leak";
        let client = AnthropicClient::from_resolved(&sample_resolved_anthropic(secret))
            .expect("build anthropic client");
        assert!(!client.is_local());
        assert_eq!(client.name(), "anthropic");
        assert_eq!(client.endpoint_url(), "https://api.anthropic.com/v1/messages");
        assert_eq!(client.anthropic_version(), DEFAULT_ANTHROPIC_VERSION);

        let req = ChatRequest::new(
            "claude-sonnet-4-20250514",
            vec![
                ChatMessage::system("Respeta ADR-001."),
                ChatMessage::user("Genera G3 Plan"),
                ChatMessage::assistant("Borrador v1"),
                ChatMessage::user("Incluye criterios Done"),
            ],
        );
        // `req.max_tokens` is None -> must populate DEFAULT_ANTHROPIC_MAX_TOKENS
        let payload = client.build_chat_payload(&req);
        let value = serde_json::to_value(&payload).expect("serialize anthropic payload");
        assert_eq!(value["model"], "claude-sonnet-4-20250514");
        assert_eq!(value["max_tokens"], DEFAULT_ANTHROPIC_MAX_TOKENS);
        assert_eq!(value["system"], "Respeta ADR-001.");
        assert_eq!(value["stream"], false);
        assert_eq!(value["messages"].as_array().map(Vec::len), Some(3));
        assert_eq!(value["messages"][0]["role"], "user");
        assert_eq!(value["messages"][1]["role"], "assistant");
        assert_eq!(value["messages"][2]["role"], "user");

        // Response includes a thinking block that must be skipped in favor of `text` blocks.
        let raw_ok = r##"{
            "id": "msg_01XYZ",
            "type": "message",
            "role": "assistant",
            "model": "claude-sonnet-4-20250514",
            "content": [
                { "type": "thinking", "text": "internal thought" },
                { "type": "text", "text": "# G3 — Plan\n" },
                { "type": "text", "text": "TASK-013 lista." }
            ],
            "stop_reason": "end_turn",
            "usage": {
                "input_tokens": 920,
                "output_tokens": 340
            }
        }"##;

        let resp = client
            .parse_chat_response(raw_ok, "claude-sonnet-4-20250514", 510)
            .expect("parse anthropic response");
        assert_eq!(resp.provider, "anthropic");
        assert_eq!(resp.model, "claude-sonnet-4-20250514");
        assert_eq!(resp.content, "# G3 — Plan\nTASK-013 lista.");
        assert_eq!(resp.prompt_tokens, 920);
        assert_eq!(resp.completion_tokens, 340);
        assert_eq!(resp.latency_ms, 510);
        assert_eq!(resp.finish_reason.as_deref(), Some("end_turn"));
    }

    #[test]
    fn providers_anthropic_maps_errors_and_redacts_api_key_everywhere() {
        let secret = "sk-ant-api03-super-secret-value-777";
        let client = AnthropicClient::from_resolved(&sample_resolved_anthropic(secret))
            .expect("build anthropic client");

        let debug_str = format!("{client:?}");
        assert!(debug_str.contains("[REDACTED]"));
        assert!(!debug_str.contains(secret));

        let err_401 = client.map_http_status(401, None, "invalid x-api-key");
        assert!(matches!(
            err_401,
            ProxyError::AuthenticationFailed {
                status: 401,
                ref env_var,
                ..
            } if env_var.as_deref() == Some("ANTHROPIC_API_KEY")
        ));
        assert!(err_401.to_string().contains("ANTHROPIC_API_KEY"));
        assert!(!err_401.to_string().contains(secret));

        let err_429 = client.map_http_status(429, Some("45"), "rate_limit_error");
        assert!(matches!(
            err_429,
            ProxyError::RateLimited {
                retry_after_secs: Some(45),
                ..
            }
        ));

        // 529 Anthropic overloaded error + secret echo redaction
        let err_529 = client.map_http_status(529, None, &format!("overloaded with {secret}"));
        assert!(matches!(err_529, ProxyError::Http { status: Some(529), .. }));
        assert!(!err_529.to_string().contains(secret));
        assert!(err_529.to_string().contains("[REDACTED]"));

        // Missing env var returns safe ProxyError::MissingApiKeyEnv
        let cfg = ByokProviderConfig {
            kind: ByokKind::Anthropic,
            base_url: None,
            api_key_env: "ANTHROPIC_API_KEY".to_string(),
            model: "claude-sonnet-4-20250514".to_string(),
            enabled: true,
            input_cost_per_1m_usd: Some(3.0),
            output_cost_per_1m_usd: Some(15.0),
            timeout_secs: 60,
        };
        let empty_env: HashMap<&str, &str> = HashMap::new();
        let missing = AnthropicClient::from_byok_config_with_env("anthropic", &cfg, |k| {
            empty_env
                .get(k)
                .map(|v| (*v).to_string())
                .ok_or(env::VarError::NotPresent)
        })
        .expect_err("missing env var must fail");
        assert!(matches!(
            missing,
            ProxyError::MissingApiKeyEnv {
                ref provider,
                ref env_var,
            } if provider == "anthropic" && env_var == "ANTHROPIC_API_KEY"
        ));

        // Empty text content rejected
        let no_text = r#"{"content": [{"type": "thinking", "text": "only thought"}]}"#;
        assert!(matches!(
            client.parse_chat_response(no_text, "claude-sonnet-4-20250514", 20),
            Err(ProxyError::InvalidResponse { .. })
        ));
    }
}
