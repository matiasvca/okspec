//! Closed Enum Dispatch over LLM providers (`ADR-002`, `REQ-007`, `NFR-002`, `NFR-005`).
//!
//! Uses `enum ProviderClient` instead of `async dyn Trait` (`async-trait`) and builds
//! HTTP clients strictly with `reqwest` + `rustls-tls` (no system OpenSSL).

pub mod anthropic;
pub mod gemini;
pub mod ollama;
pub mod openai_compat;

pub use anthropic::AnthropicClient;
pub use gemini::GeminiClient;
pub use ollama::OllamaClient;
pub use openai_compat::OpenAiCompatClient;

use crate::config::{ByokKind, ByokProviderConfig, ResolvedByokProvider, SecretString};
use crate::error::{ConfigError, OkspecError, ProxyError};
use serde::{Deserialize, Serialize};
use std::collections::VecDeque;
use std::env;
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// Chat message role shared across all provider adapters.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ChatRole {
    System,
    User,
    Assistant,
}

/// Normalized chat message sent to any LLM provider.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatMessage {
    pub role: ChatRole,
    pub content: String,
}

impl ChatMessage {
    pub fn system(content: impl Into<String>) -> Self {
        Self {
            role: ChatRole::System,
            content: content.into(),
        }
    }

    pub fn user(content: impl Into<String>) -> Self {
        Self {
            role: ChatRole::User,
            content: content.into(),
        }
    }

    pub fn assistant(content: impl Into<String>) -> Self {
        Self {
            role: ChatRole::Assistant,
            content: content.into(),
        }
    }
}

/// Provider-agnostic chat completion request.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ChatRequest {
    pub model: String,
    pub messages: Vec<ChatMessage>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub temperature: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_tokens: Option<u32>,
    /// Ollama-specific residency control (`ADR-004`, e.g. `"5m"`). Ignored by non-Ollama adapters.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub keep_alive: Option<String>,
}

impl ChatRequest {
    /// Creates a basic chat request with default optional parameters.
    pub fn new(model: impl Into<String>, messages: Vec<ChatMessage>) -> Self {
        Self {
            model: model.into(),
            messages,
            temperature: Some(0.2),
            max_tokens: None,
            keep_alive: None,
        }
    }
}

/// Normalized response returned by every [`ProviderClient`] variant.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatResponse {
    pub content: String,
    pub model: String,
    pub provider: String,
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
    pub latency_ms: u64,
    pub finish_reason: Option<String>,
}

/// Deterministic offline mock provider for unit and integration tests (`NFR-005`).
#[derive(Debug, Clone)]
pub struct MockClient {
    provider_name: String,
    is_local: bool,
    scripted: Arc<Mutex<VecDeque<Result<ChatResponse, ProxyError>>>>,
    recorded: Arc<Mutex<Vec<ChatRequest>>>,
}

impl MockClient {
    /// Builds a local mock client that replays `responses` in FIFO order.
    pub fn from_results(
        provider_name: impl Into<String>,
        responses: Vec<Result<ChatResponse, ProxyError>>,
    ) -> Self {
        Self {
            provider_name: provider_name.into(),
            is_local: true,
            scripted: Arc::new(Mutex::new(VecDeque::from(responses))),
            recorded: Arc::new(Mutex::new(Vec::new())),
        }
    }

    /// Marks whether this mock simulates a local loopback endpoint (`true`) or a cloud BYOK API (`false`).
    pub fn with_is_local(mut self, is_local: bool) -> Self {
        self.is_local = is_local;
        self
    }

    /// Returns `true` if this mock represents a local provider, `false` if it simulates a cloud BYOK provider.
    pub fn is_local(&self) -> bool {
        self.is_local
    }

    /// Convenience constructor returning a sequence of successful text responses.
    pub fn from_texts<I, S>(provider_name: impl Into<String>, texts: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        let name = provider_name.into();
        let responses = texts
            .into_iter()
            .map(|text| {
                let content = text.into();
                Ok(ChatResponse {
                    completion_tokens: (content.chars().count() as u64 / 4).max(1),
                    prompt_tokens: 64,
                    content,
                    model: "mock-model".to_string(),
                    provider: name.clone(),
                    latency_ms: 1,
                    finish_reason: Some("stop".to_string()),
                })
            })
            .collect();
        Self::from_results(name, responses)
    }

    /// Convenience constructor returning a single successful response.
    pub fn single_ok(content: impl Into<String>) -> Self {
        Self::from_texts("mock", [content])
    }

    /// Returns a snapshot of every [`ChatRequest`] sent to this mock client.
    pub fn recorded_requests(&self) -> Vec<ChatRequest> {
        self.recorded
            .lock()
            .expect("mock recorded mutex poisoned")
            .clone()
    }

    pub fn name(&self) -> &str {
        &self.provider_name
    }

    pub async fn complete(&self, req: &ChatRequest) -> Result<ChatResponse, ProxyError> {
        self.recorded
            .lock()
            .expect("mock recorded mutex poisoned")
            .push(req.clone());

        let next = self
            .scripted
            .lock()
            .expect("mock scripted mutex poisoned")
            .pop_front();

        match next {
            Some(result) => result,
            None => Err(ProxyError::NoAvailableProvider {
                reason: format!(
                    "MockClient '{}' ran out of scripted responses",
                    self.provider_name
                ),
            }),
        }
    }
}

/// Closed Enum Dispatch across all supported LLM providers (`ADR-002`).
#[derive(Debug, Clone)]
pub enum ProviderClient {
    Ollama(OllamaClient),
    OpenAiCompat(OpenAiCompatClient),
    Gemini(GeminiClient),
    Anthropic(AnthropicClient),
    Mock(MockClient),
}

impl ProviderClient {
    /// Constructs the matching [`ProviderClient`] variant from a resolved BYOK provider (`ADR-002`).
    pub fn from_resolved_byok(resolved: &ResolvedByokProvider) -> Result<Self, ProxyError> {
        match resolved.kind {
            ByokKind::OpenaiCompat => Ok(Self::OpenAiCompat(OpenAiCompatClient::from_resolved(
                resolved,
            )?)),
            ByokKind::Gemini => Ok(Self::Gemini(GeminiClient::from_resolved(resolved)?)),
            ByokKind::Anthropic => Ok(Self::Anthropic(AnthropicClient::from_resolved(resolved)?)),
        }
    }

    /// Resolves `cfg.api_key_env` from the process environment and constructs the matching BYOK client.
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
        if !cfg.enabled {
            return Err(ProxyError::NoAvailableProvider {
                reason: format!("BYOK provider '{provider_name}' is disabled (`enabled = false`)"),
            });
        }

        match cfg.kind {
            ByokKind::OpenaiCompat => {
                let base_url = cfg
                    .effective_base_url(provider_name)
                    .map_err(|err| ProxyError::NoAvailableProvider {
                        reason: err.to_string(),
                    })?;
                let api_key = resolve_byok_secret_with(provider_name, cfg, env_lookup)?;
                let client = OpenAiCompatClient::new(
                    provider_name,
                    base_url,
                    Some(api_key),
                    Some(cfg.api_key_env.clone()),
                    cfg.timeout_secs,
                )?;
                Ok(Self::OpenAiCompat(client))
            }
            ByokKind::Gemini => Ok(Self::Gemini(GeminiClient::from_byok_config_with_env(
                provider_name,
                cfg,
                env_lookup,
            )?)),
            ByokKind::Anthropic => Ok(Self::Anthropic(
                AnthropicClient::from_byok_config_with_env(provider_name, cfg, env_lookup)?,
            )),
        }
    }

    /// Logical provider name used in telemetry (`routing_decisions`) and error messages.
    pub fn name(&self) -> &str {
        match self {
            Self::Ollama(_) => "ollama",
            Self::OpenAiCompat(c) => c.name(),
            Self::Gemini(c) => c.name(),
            Self::Anthropic(c) => c.name(),
            Self::Mock(c) => c.name(),
        }
    }

    /// Returns `true` if this client strictly talks to loopback (`127.0.0.1`/`localhost`) or is a local mock.
    pub fn is_local(&self) -> bool {
        match self {
            Self::Ollama(c) => c.is_local(),
            Self::OpenAiCompat(c) => c.is_local(),
            Self::Gemini(c) => c.is_local(),
            Self::Anthropic(c) => c.is_local(),
            Self::Mock(c) => c.is_local(),
        }
    }

    /// Executes a normalized chat completion via zero-cost enum dispatch (`ADR-002`).
    pub async fn complete(&self, req: &ChatRequest) -> Result<ChatResponse, ProxyError> {
        match self {
            Self::Ollama(c) => c.complete(req).await,
            Self::OpenAiCompat(c) => c.complete(req).await,
            Self::Gemini(c) => c.complete(req).await,
            Self::Anthropic(c) => c.complete(req).await,
            Self::Mock(c) => c.complete(req).await,
        }
    }
}

/// Builds a shared `reqwest::Client` compiled with `rustls-tls` (`ADR-002`, `NFR-002`).
pub(crate) fn build_http_client(
    provider: &str,
    timeout_secs: u64,
) -> Result<reqwest::Client, ProxyError> {
    reqwest::Client::builder()
        .timeout(Duration::from_secs(timeout_secs.max(1)))
        .user_agent(concat!("okspec/", env!("CARGO_PKG_VERSION")))
        .build()
        .map_err(|err| ProxyError::Http {
            provider: provider.to_string(),
            status: None,
            detail: format!("No se pudo inicializar cliente HTTP rustls: {err}"),
        })
}

/// Truncates a provider HTTP error body safely to keep diagnostics readable.
pub(crate) fn summarize_error_body(body: &str) -> String {
    let trimmed = body.trim();
    if trimmed.is_empty() {
        return "empty response".to_string();
    }
    let single_line: String = trimmed.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut preview: String = single_line.chars().take(240).collect();
    if single_line.chars().count() > 240 {
        preview.push_str("...");
    }
    preview
}

/// Parses an integer `Retry-After` header value in seconds, if present.
pub(crate) fn parse_retry_after_secs(header: Option<&str>) -> Option<u64> {
    header.and_then(|v| v.trim().parse::<u64>().ok())
}

/// Scrubs any accidental echo of an API secret from transport or upstream error strings (`NFR-003`).
pub(crate) fn sanitize_error_detail(detail: &str, secret: Option<&SecretString>) -> String {
    match secret {
        Some(s) if !s.is_empty() => detail.replace(s.expose_secret(), "[REDACTED]"),
        _ => detail.to_string(),
    }
}

/// Resolves a BYOK provider API key strictly from its configured `api_key_env` and maps missing
/// or empty credentials into [`ProxyError::MissingApiKeyEnv`] without ever echoing secret values.
pub(crate) fn resolve_byok_secret_with<F>(
    provider_name: &str,
    cfg: &ByokProviderConfig,
    env_lookup: F,
) -> Result<SecretString, ProxyError>
where
    F: Fn(&str) -> Result<String, env::VarError>,
{
    cfg.resolve_api_key_with(provider_name, env_lookup)
        .map_err(|err| match err {
            OkspecError::Config(
                ConfigError::MissingApiKeyEnv { provider, env_var }
                | ConfigError::EmptyApiKeyEnv { provider, env_var },
            ) => ProxyError::MissingApiKeyEnv { provider, env_var },
            other => ProxyError::NoAvailableProvider {
                reason: other.to_string(),
            },
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{ByokKind, ResolvedByokProvider, SecretString};

    #[tokio::test]
    async fn providers_mock_client_dispatches_via_enum_and_records_requests() {
        let mock = MockClient::from_results(
            "mock-local",
            vec![
                Ok(ChatResponse {
                    content: "respuesta 1".to_string(),
                    model: "qwen2.5:7b".to_string(),
                    provider: "mock-local".to_string(),
                    prompt_tokens: 100,
                    completion_tokens: 25,
                    latency_ms: 12,
                    finish_reason: Some("stop".to_string()),
                }),
                Err(ProxyError::RateLimited {
                    provider: "mock-local".to_string(),
                    retry_after_secs: Some(5),
                }),
            ],
        );

        let client = ProviderClient::Mock(mock.clone());
        assert_eq!(client.name(), "mock-local");
        assert!(client.is_local());

        let req = ChatRequest::new("qwen2.5:7b", vec![ChatMessage::user("hola")]);
        let first = client.complete(&req).await.expect("first ok");
        assert_eq!(first.content, "respuesta 1");
        assert_eq!(first.prompt_tokens, 100);

        let second = client.complete(&req).await.expect_err("second rate limited");
        assert!(matches!(
            second,
            ProxyError::RateLimited {
                retry_after_secs: Some(5),
                ..
            }
        ));

        let third = client.complete(&req).await.expect_err("exhausted queue");
        assert!(matches!(third, ProxyError::NoAvailableProvider { .. }));
        assert_eq!(mock.recorded_requests().len(), 3);
    }

    #[test]
    fn providers_openai_compat_client_hides_secret_in_debug() {
        let secret_val = "sk-or-v1-do-not-leak-secret-xyz";
        let resolved = ResolvedByokProvider {
            name: "openrouter".to_string(),
            kind: ByokKind::OpenaiCompat,
            base_url: "https://openrouter.ai/api/v1".to_string(),
            model: "anthropic/claude-3.7-sonnet".to_string(),
            api_key_env: "OPENROUTER_API_KEY".to_string(),
            api_key: SecretString::new(secret_val),
            input_cost_per_1m_usd: 3.0,
            output_cost_per_1m_usd: 15.0,
            timeout_secs: 60,
        };

        let client = OpenAiCompatClient::from_resolved(&resolved).expect("build client");
        let wrapped = ProviderClient::OpenAiCompat(client);
        assert_eq!(wrapped.name(), "openrouter");
        assert!(!wrapped.is_local());

        let debug_str = format!("{wrapped:?}");
        assert!(debug_str.contains("[REDACTED]"));
        assert!(!debug_str.contains(secret_val));
    }

    #[test]
    fn providers_enum_dispatch_builds_and_redacts_gemini_and_anthropic() {
        let gemini_secret = "AIzaSyFakeEnumDispatchGeminiSecret";
        let resolved_gemini = ResolvedByokProvider {
            name: "gemini".to_string(),
            kind: ByokKind::Gemini,
            base_url: crate::config::DEFAULT_GEMINI_BASE_URL.to_string(),
            model: "gemini-2.5-pro".to_string(),
            api_key_env: "GEMINI_API_KEY".to_string(),
            api_key: SecretString::new(gemini_secret),
            input_cost_per_1m_usd: 1.25,
            output_cost_per_1m_usd: 10.0,
            timeout_secs: 60,
        };
        let gemini_client =
            ProviderClient::from_resolved_byok(&resolved_gemini).expect("build gemini enum");
        assert!(matches!(gemini_client, ProviderClient::Gemini(_)));
        assert_eq!(gemini_client.name(), "gemini");
        assert!(!gemini_client.is_local());
        let gemini_dbg = format!("{gemini_client:?}");
        assert!(gemini_dbg.contains("[REDACTED]"));
        assert!(!gemini_dbg.contains(gemini_secret));

        let anthropic_secret = "sk-ant-api03-fake-enum-dispatch-secret";
        let resolved_anthropic = ResolvedByokProvider {
            name: "anthropic".to_string(),
            kind: ByokKind::Anthropic,
            base_url: crate::config::DEFAULT_ANTHROPIC_BASE_URL.to_string(),
            model: "claude-sonnet-4-20250514".to_string(),
            api_key_env: "ANTHROPIC_API_KEY".to_string(),
            api_key: SecretString::new(anthropic_secret),
            input_cost_per_1m_usd: 3.0,
            output_cost_per_1m_usd: 15.0,
            timeout_secs: 60,
        };
        let anthropic_client =
            ProviderClient::from_resolved_byok(&resolved_anthropic).expect("build anthropic enum");
        assert!(matches!(anthropic_client, ProviderClient::Anthropic(_)));
        assert_eq!(anthropic_client.name(), "anthropic");
        assert!(!anthropic_client.is_local());
        let anthropic_dbg = format!("{anthropic_client:?}");
        assert!(anthropic_dbg.contains("[REDACTED]"));
        assert!(!anthropic_dbg.contains(anthropic_secret));
    }
}
