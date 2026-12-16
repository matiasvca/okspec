//! OpenAI-compatible `/chat/completions` adapter covering LM Studio (local), OpenRouter,
//! OpenAI, Groq, and DeepSeek (`REQ-007`, `NFR-002`, `NFR-003`, `ADR-002`).

use crate::config::{ResolvedByokProvider, SecretString, is_localhost_url};
use crate::error::ProxyError;
use crate::proxy::providers::{
    ChatMessage, ChatRequest, ChatResponse, build_http_client, parse_retry_after_secs,
    sanitize_error_detail, summarize_error_body,
};
use serde::{Deserialize, Serialize};
use std::time::Instant;

/// OpenAI `/chat/completions` HTTP adapter with redacted [`SecretString`] credentials.
#[derive(Debug, Clone)]
pub struct OpenAiCompatClient {
    http: reqwest::Client,
    provider_name: String,
    base_url: String,
    api_key: Option<SecretString>,
    api_key_env: Option<String>,
}

/// Serialized payload for `POST /chat/completions`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OpenAiChatRequest {
    pub model: String,
    pub messages: Vec<ChatMessage>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub temperature: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_tokens: Option<u32>,
    pub stream: bool,
}

#[derive(Debug, Clone, Deserialize)]
struct OpenAiChatResponse {
    #[serde(default)]
    model: Option<String>,
    #[serde(default)]
    choices: Vec<OpenAiChoice>,
    #[serde(default)]
    usage: Option<OpenAiUsage>,
}

#[derive(Debug, Clone, Deserialize)]
struct OpenAiChoice {
    message: OpenAiChoiceMessage,
    #[serde(default)]
    finish_reason: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
struct OpenAiChoiceMessage {
    #[serde(default)]
    content: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
struct OpenAiUsage {
    #[serde(default)]
    prompt_tokens: u64,
    #[serde(default)]
    completion_tokens: u64,
}

impl OpenAiCompatClient {
    /// Builds an [`OpenAiCompatClient`] from a resolved BYOK provider configuration.
    pub fn from_resolved(resolved: &ResolvedByokProvider) -> Result<Self, ProxyError> {
        Self::new(
            resolved.name.clone(),
            resolved.base_url.clone(),
            Some(resolved.api_key.clone()),
            Some(resolved.api_key_env.clone()),
            resolved.timeout_secs,
        )
    }

    /// Builds a local OpenAI-compatible client without an API key (e.g. LM Studio on `127.0.0.1:1234/v1`).
    pub fn new_local(
        provider_name: impl Into<String>,
        base_url: impl Into<String>,
        timeout_secs: u64,
    ) -> Result<Self, ProxyError> {
        Self::new(provider_name, base_url, None, None, timeout_secs)
    }

    /// General constructor for OpenAI-compatible endpoints.
    pub fn new(
        provider_name: impl Into<String>,
        base_url: impl Into<String>,
        api_key: Option<SecretString>,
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

    /// Returns `true` when the configured endpoint targets loopback (`127.0.0.1`, `localhost`, `[::1]`).
    pub fn is_local(&self) -> bool {
        is_localhost_url(&self.base_url)
    }

    /// Builds the `/chat/completions` JSON payload from a normalized [`ChatRequest`].
    pub fn build_chat_payload(&self, req: &ChatRequest) -> OpenAiChatRequest {
        OpenAiChatRequest {
            model: req.model.clone(),
            messages: req.messages.clone(),
            temperature: req.temperature,
            max_tokens: req.max_tokens,
            stream: false,
        }
    }

    /// Executes `POST {base_url}/chat/completions`.
    pub async fn complete(&self, req: &ChatRequest) -> Result<ChatResponse, ProxyError> {
        let url = format!("{}/chat/completions", self.base_url);
        let payload = self.build_chat_payload(req);
        let started = Instant::now();

        let mut request_builder = self.http.post(&url).json(&payload);
        if let Some(ref secret) = self.api_key {
            request_builder = request_builder.bearer_auth(secret.expose_secret());
        }
        if self.base_url.contains("openrouter.ai") {
            request_builder = request_builder.header("X-Title", "okspec");
        }

        let response = request_builder.send().await.map_err(|err| ProxyError::Http {
            provider: self.provider_name.clone(),
            status: None,
            detail: sanitize_error_detail(&err.to_string(), self.api_key.as_ref()),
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
            detail: format!("Error reading HTTP response: {err}"),
        })?;

        if !(200..300).contains(&status) {
            return Err(self.map_http_status(status, retry_after.as_deref(), &body));
        }

        let latency_ms = started.elapsed().as_millis() as u64;
        self.parse_chat_response(&body, &req.model, latency_ms)
    }

    /// Maps non-2xx HTTP status codes (`401`, `403`, `404`, `429`, `5xx`) without leaking secrets.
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
                detail: sanitize_error_detail(&summarize_error_body(body), self.api_key.as_ref()),
            },
        }
    }

    /// Parses an OpenAI-compatible `/chat/completions` JSON response into [`ChatResponse`].
    pub fn parse_chat_response(
        &self,
        body: &str,
        requested_model: &str,
        latency_ms: u64,
    ) -> Result<ChatResponse, ProxyError> {
        let parsed: OpenAiChatResponse =
            serde_json::from_str(body).map_err(|err| ProxyError::InvalidResponse {
                provider: self.provider_name.clone(),
                detail: format!("Invalid JSON from /chat/completions: {err}"),
            })?;

        let choice = parsed
            .choices
            .into_iter()
            .next()
            .ok_or_else(|| ProxyError::InvalidResponse {
                provider: self.provider_name.clone(),
                detail: "Response contains no items in `choices`".to_string(),
            })?;

        let content = choice
            .message
            .content
            .ok_or_else(|| ProxyError::InvalidResponse {
                provider: self.provider_name.clone(),
                detail: "Field `choices[0].message.content` is empty or null".to_string(),
            })?;

        let usage = parsed.usage.unwrap_or(OpenAiUsage {
            prompt_tokens: 0,
            completion_tokens: 0,
        });

        Ok(ChatResponse {
            content,
            model: parsed
                .model
                .filter(|m| !m.trim().is_empty())
                .unwrap_or_else(|| requested_model.to_string()),
            provider: self.provider_name.clone(),
            prompt_tokens: usage.prompt_tokens,
            completion_tokens: usage.completion_tokens,
            latency_ms,
            finish_reason: choice.finish_reason,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::proxy::providers::ChatMessage;

    #[test]
    fn providers_openai_compat_serializes_payload_and_parses_response() {
        let client = OpenAiCompatClient::new_local("lm_studio", "http://127.0.0.1:1234/v1/", 60)
            .expect("build local client");
        assert!(client.is_local());
        assert_eq!(client.base_url(), "http://127.0.0.1:1234/v1");

        let mut req = ChatRequest::new(
            "qwen2.5-7b-instruct",
            vec![ChatMessage::user("Genera G1 Spec")],
        );
        req.max_tokens = Some(1024);

        let payload = client.build_chat_payload(&req);
        let value = serde_json::to_value(&payload).expect("serialize");
        assert_eq!(value["model"], "qwen2.5-7b-instruct");
        assert_eq!(value["stream"], false);
        assert_eq!(value["max_tokens"], 1024);

        let raw_ok = r##"{
            "id": "chatcmpl-123",
            "model": "qwen2.5-7b-instruct",
            "choices": [
                {
                    "index": 0,
                    "message": { "role": "assistant", "content": "# G1 Spec\nOK" },
                    "finish_reason": "stop"
                }
            ],
            "usage": { "prompt_tokens": 500, "completion_tokens": 220, "total_tokens": 720 }
        }"##;

        let resp = client
            .parse_chat_response(raw_ok, "qwen2.5-7b-instruct", 350)
            .expect("parse openai response");
        assert_eq!(resp.provider, "lm_studio");
        assert_eq!(resp.prompt_tokens, 500);
        assert_eq!(resp.completion_tokens, 220);
        assert_eq!(resp.finish_reason.as_deref(), Some("stop"));
    }

    #[test]
    fn providers_openai_compat_maps_401_404_429_and_rejects_empty_choices() {
        let client = OpenAiCompatClient::new(
            "openrouter",
            "https://openrouter.ai/api/v1",
            Some(SecretString::new("sk-secret-never-appear")),
            Some("OPENROUTER_API_KEY".to_string()),
            60,
        )
        .expect("build byok client");
        assert!(!client.is_local());

        let err_401 = client.map_http_status(401, None, "invalid api key");
        assert!(matches!(
            err_401,
            ProxyError::AuthenticationFailed {
                status: 401,
                ref env_var,
                ..
            } if env_var.as_deref() == Some("OPENROUTER_API_KEY")
        ));
        assert!(err_401.to_string().contains("OPENROUTER_API_KEY"));
        assert!(!err_401.to_string().contains("sk-secret-never-appear"));

        let err_404 = client.map_http_status(404, None, r#"{"error":"model not found"}"#);
        assert!(matches!(
            err_404,
            ProxyError::Http {
                status: Some(404),
                ..
            }
        ));

        let err_429 = client.map_http_status(429, Some("30"), "rate limited");
        assert!(matches!(
            err_429,
            ProxyError::RateLimited {
                retry_after_secs: Some(30),
                ..
            }
        ));

        let empty_choices = r#"{"choices": []}"#;
        assert!(matches!(
            client.parse_chat_response(empty_choices, "m", 10),
            Err(ProxyError::InvalidResponse { .. })
        ));
    }
}
