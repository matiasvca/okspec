//! Circuit breaker, Cost & Privacy Guard (`ADR-004`), and policy-compliant fallback execution
//! (`REQ-007`, `REQ-009`, `NFR-003`).
//!
//! Architectural invariants:
//! - Pure domain/proxy logic: never calls `println!` or `inquire` directly (`ADR-001`).
//!   Interactive cloud confirmations are delegated through a boundary callback.
//! - Every BYOK cloud invocation passes strictly through [`CostPrivacyGuard::check()`]
//!   enforcing [`PrivacyMode`] and monthly budget limits (`ADR-004`).
//! - Per-provider circuit breaker transitions `Closed -> Open` after `3` consecutive transient
//!   failures (`network`/`timeout`/`429`/`5xx`), stays `Open` for `60s`, then allows `1`
//!   `HalfOpen` probe attempt (`02-architecture.md` §3.2).

use crate::config::{ByokProviderConfig, PrivacyMode, ResolvedByokProvider};
use crate::error::ProxyError;
use crate::proxy::providers::{ChatRequest, ChatResponse, ProviderClient};
use std::collections::HashMap;
use std::env;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Consecutive transient failures required to open a provider's circuit breaker (`REQ-007`).
pub const DEFAULT_CIRCUIT_FAILURE_THRESHOLD: u32 = 3;
/// Cooldown duration a circuit breaker stays `Open` before transitioning to `HalfOpen` (`REQ-007`).
pub const DEFAULT_CIRCUIT_COOLDOWN_SECS: u64 = 60;
/// Maximum short backoff retries on transient `429`/timeout before falling back (`01-spec.md` §3).
pub const DEFAULT_MAX_TRANSIENT_RETRIES: u8 = 1;
/// Base short backoff delay before a single transient retry.
pub const DEFAULT_RETRY_BASE_BACKOFF_MS: u64 = 250;

// =============================================================================
// Per-provider Circuit Breaker
// =============================================================================

/// Tuning parameters for [`CircuitBreakerRegistry`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CircuitBreakerConfig {
    pub failure_threshold: u32,
    pub cooldown: Duration,
}

impl Default for CircuitBreakerConfig {
    fn default() -> Self {
        Self {
            failure_threshold: DEFAULT_CIRCUIT_FAILURE_THRESHOLD,
            cooldown: Duration::from_secs(DEFAULT_CIRCUIT_COOLDOWN_SECS),
        }
    }
}

/// Observable state of a provider's circuit breaker (`02-architecture.md` §3.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CircuitState {
    Closed,
    Open,
    HalfOpen,
}

#[derive(Debug, Clone, Copy)]
enum CircuitMode {
    Closed,
    Open { opened_at: Instant },
    HalfOpen { probe_in_flight: bool },
}

#[derive(Debug, Clone)]
struct ProviderCircuitEntry {
    consecutive_failures: u32,
    mode: CircuitMode,
}

impl Default for ProviderCircuitEntry {
    fn default() -> Self {
        Self {
            consecutive_failures: 0,
            mode: CircuitMode::Closed,
        }
    }
}

/// In-memory per-provider circuit breaker registry (`Closed -> Open (60s) -> HalfOpen`).
#[derive(Debug, Clone)]
pub struct CircuitBreakerRegistry {
    config: CircuitBreakerConfig,
    entries: HashMap<String, ProviderCircuitEntry>,
}

impl Default for CircuitBreakerRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl CircuitBreakerRegistry {
    /// Creates a registry with the standard `3` failures / `60s` cooldown policy.
    pub fn new() -> Self {
        Self::with_config(CircuitBreakerConfig::default())
    }

    /// Creates a registry with custom threshold and cooldown settings.
    pub fn with_config(config: CircuitBreakerConfig) -> Self {
        let safe_threshold = config.failure_threshold.max(1);
        Self {
            config: CircuitBreakerConfig {
                failure_threshold: safe_threshold,
                cooldown: config.cooldown,
            },
            entries: HashMap::new(),
        }
    }

    pub fn config(&self) -> CircuitBreakerConfig {
        self.config
    }

    /// Returns the logical circuit state of `provider` right now.
    pub fn state(&self, provider: &str) -> CircuitState {
        self.state_at(provider, Instant::now())
    }

    /// Deterministic variant of [`Self::state`] evaluated at `now`.
    pub fn state_at(&self, provider: &str, now: Instant) -> CircuitState {
        let Some(entry) = self.entries.get(provider) else {
            return CircuitState::Closed;
        };

        match entry.mode {
            CircuitMode::Closed => CircuitState::Closed,
            CircuitMode::Open { opened_at } => {
                if now.saturating_duration_since(opened_at) >= self.config.cooldown {
                    CircuitState::HalfOpen
                } else {
                    CircuitState::Open
                }
            }
            CircuitMode::HalfOpen { .. } => CircuitState::HalfOpen,
        }
    }

    /// Returns the number of consecutive transient failures currently recorded for `provider`.
    pub fn consecutive_failures(&self, provider: &str) -> u32 {
        self.entries
            .get(provider)
            .map(|e| e.consecutive_failures)
            .unwrap_or(0)
    }

    /// Non-mutating check returning `Some(retry_after_secs)` if `provider` is blocked right now.
    pub fn blocked_retry_after_at(&self, provider: &str, now: Instant) -> Option<u64> {
        let entry = self.entries.get(provider)?;
        match entry.mode {
            CircuitMode::Closed => None,
            CircuitMode::Open { opened_at } => {
                let elapsed = now.saturating_duration_since(opened_at);
                if elapsed >= self.config.cooldown {
                    None
                } else {
                    let remaining = self.config.cooldown.saturating_sub(elapsed);
                    Some(remaining.as_secs().max(1))
                }
            }
            CircuitMode::HalfOpen { probe_in_flight } => {
                if probe_in_flight {
                    Some(1)
                } else {
                    None
                }
            }
        }
    }

    /// Checks whether a request to `provider` is allowed, transitioning expired `Open` entries
    /// to `HalfOpen` and reserving the single probe slot.
    pub fn check_allow(&mut self, provider: &str) -> Result<(), ProxyError> {
        self.check_allow_at(provider, Instant::now())
    }

    /// Deterministic variant of [`Self::check_allow`] evaluated at `now`.
    pub fn check_allow_at(&mut self, provider: &str, now: Instant) -> Result<(), ProxyError> {
        let entry = self.entries.entry(provider.to_string()).or_default();

        match entry.mode {
            CircuitMode::Closed => Ok(()),
            CircuitMode::Open { opened_at } => {
                let elapsed = now.saturating_duration_since(opened_at);
                if elapsed >= self.config.cooldown {
                    entry.mode = CircuitMode::HalfOpen {
                        probe_in_flight: true,
                    };
                    tracing::info!(
                        provider = provider,
                        "Circuit breaker transitioned to HalfOpen: running 1 probe attempt"
                    );
                    Ok(())
                } else {
                    let remaining = self.config.cooldown.saturating_sub(elapsed);
                    Err(ProxyError::CircuitBreakerOpen {
                        provider: provider.to_string(),
                        retry_after_secs: remaining.as_secs().max(1),
                    })
                }
            }
            CircuitMode::HalfOpen { probe_in_flight } => {
                if probe_in_flight {
                    Err(ProxyError::CircuitBreakerOpen {
                        provider: provider.to_string(),
                        retry_after_secs: 1,
                    })
                } else {
                    entry.mode = CircuitMode::HalfOpen {
                        probe_in_flight: true,
                    };
                    Ok(())
                }
            }
        }
    }

    /// Records a successful call to `provider`, closing the circuit and resetting failures to `0`.
    pub fn record_success(&mut self, provider: &str) {
        self.record_success_at(provider, Instant::now());
    }

    /// Deterministic variant of [`Self::record_success`] evaluated at `now`.
    pub fn record_success_at(&mut self, provider: &str, _now: Instant) {
        let entry = self.entries.entry(provider.to_string()).or_default();
        if !matches!(entry.mode, CircuitMode::Closed) {
            tracing::info!(
                provider = provider,
                "Circuit breaker recuperado -> Closed tras respuesta exitosa"
            );
        }
        entry.consecutive_failures = 0;
        entry.mode = CircuitMode::Closed;
    }

    /// Records a transient failure (`network`/`timeout`/`429`/`5xx`) for `provider`.
    pub fn record_failure(&mut self, provider: &str) {
        self.record_failure_at(provider, Instant::now());
    }

    /// Deterministic variant of [`Self::record_failure`] evaluated at `now`.
    pub fn record_failure_at(&mut self, provider: &str, now: Instant) {
        let entry = self.entries.entry(provider.to_string()).or_default();
        entry.consecutive_failures = entry.consecutive_failures.saturating_add(1);

        match entry.mode {
            CircuitMode::Closed => {
                if entry.consecutive_failures >= self.config.failure_threshold {
                    entry.mode = CircuitMode::Open { opened_at: now };
                    tracing::warn!(
                        provider = provider,
                        failures = entry.consecutive_failures,
                        cooldown_secs = self.config.cooldown.as_secs(),
                        "Circuit breaker abierto tras fallos consecutivos"
                    );
                }
            }
            CircuitMode::HalfOpen { .. } | CircuitMode::Open { .. } => {
                entry.mode = CircuitMode::Open { opened_at: now };
                tracing::warn!(
                    provider = provider,
                    cooldown_secs = self.config.cooldown.as_secs(),
                    "HalfOpen probe failed; circuit breaker reopened"
                );
            }
        }
    }

    /// Releases an in-flight `HalfOpen` probe when a call fails for a non-circuit-breaker reason
    /// (e.g. `401` auth error) so the breaker never deadlocks waiting on a finished probe.
    pub fn release_half_open_probe(&mut self, provider: &str) {
        if let Some(entry) = self.entries.get_mut(provider)
            && matches!(entry.mode, CircuitMode::HalfOpen { probe_in_flight: true })
        {
            entry.mode = CircuitMode::HalfOpen {
                probe_in_flight: false,
            };
        }
    }

    /// Resets `provider` back to a clean `Closed` state.
    pub fn reset(&mut self, provider: &str) {
        self.entries.remove(provider);
    }
}

/// Returns `true` for transient infrastructure/rate-limit errors that trip the circuit breaker
/// (`network` / `timeout` / HTTP `429` / HTTP `5xx`, including Anthropic `529`).
pub fn is_circuit_breaker_failure(err: &ProxyError) -> bool {
    match err {
        ProxyError::OllamaUnreachable { .. } | ProxyError::RateLimited { .. } => true,
        ProxyError::Http { status: None, .. } => true,
        ProxyError::Http { status: Some(s), .. } => *s >= 500,
        _ => false,
    }
}

/// Returns `true` for transient errors eligible for a single short backoff retry (`01-spec.md` §3).
pub fn is_short_retryable(err: &ProxyError) -> bool {
    match err {
        ProxyError::RateLimited {
            retry_after_secs, ..
        } => retry_after_secs.unwrap_or(0) <= 5,
        ProxyError::OllamaUnreachable { detail, .. }
        | ProxyError::Http {
            status: None,
            detail,
            ..
        } => {
            let lower = detail.to_ascii_lowercase();
            lower.contains("timeout") || lower.contains("timed out")
        }
        ProxyError::Http {
            status: Some(502 | 503 | 504 | 529),
            ..
        } => true,
        _ => false,
    }
}

/// Returns `true` when an error on one provider candidate should trigger fallback to the next
/// permitted candidate in the chain (`REQ-007`, `01-spec.md` §3).
pub fn should_fallback(err: &ProxyError) -> bool {
    match err {
        ProxyError::OllamaUnreachable { .. }
        | ProxyError::OllamaModelNotFound { .. }
        | ProxyError::MissingApiKeyEnv { .. }
        | ProxyError::AuthenticationFailed { .. }
        | ProxyError::RateLimited { .. }
        | ProxyError::CircuitBreakerOpen { .. }
        | ProxyError::PrivacyBlocked { .. }
        | ProxyError::BudgetExceeded { .. }
        | ProxyError::CloudEscalationRejected { .. } => true,
        ProxyError::Http { status: None, .. } => true,
        ProxyError::Http { status: Some(s), .. } => *s >= 500,
        ProxyError::NoAvailableProvider { .. } | ProxyError::InvalidResponse { .. } => false,
    }
}

// =============================================================================
// Cost & Privacy Guard (`ADR-004` Inviolable Rule)
// =============================================================================

/// Inputs evaluated by [`CostPrivacyGuard::check()`] prior to any BYOK cloud invocation.
#[derive(Debug, Clone)]
pub struct CloudCheckRequest {
    pub provider: String,
    pub is_local: bool,
    pub model: String,
    pub reason: String,
    pub estimated_cost_usd: f64,
    pub spent_this_month_usd: f64,
    pub monthly_budget_usd: f64,
    pub privacy_mode: PrivacyMode,
    /// `None` if not yet asked, `Some(true)` if approved, `Some(false)` if explicitly rejected.
    pub user_approved: Option<bool>,
}

/// Details presented to the user at the CLI boundary when `privacy_mode == ask_before_cloud`.
#[derive(Debug, Clone, PartialEq)]
pub struct CloudApprovalPrompt {
    pub provider: String,
    pub model: String,
    pub reason: String,
    pub estimated_cost_usd: f64,
    pub spent_this_month_usd: f64,
    pub monthly_budget_usd: f64,
}

/// Non-error outcome returned by [`CostPrivacyGuard::check()`].
#[derive(Debug, Clone, PartialEq)]
pub enum GuardApproval {
    /// Permitted immediately (local endpoint, `auto_with_budget` within cap, or user-approved cloud).
    Allowed,
    /// Cloud BYOK call under `ask_before_cloud` that requires explicit human confirmation.
    NeedsConfirmation(CloudApprovalPrompt),
}

/// Mandatory Cost & Privacy Gate enforced before every BYOK call (`ADR-004`, `NFR-003`).
pub struct CostPrivacyGuard;

impl CostPrivacyGuard {
    /// Estimates request USD cost from token counts and per-1M token pricing.
    pub fn estimate_cost_usd(
        prompt_tokens: u64,
        completion_tokens: u64,
        input_cost_per_1m_usd: f64,
        output_cost_per_1m_usd: f64,
    ) -> f64 {
        let input = (prompt_tokens as f64) * input_cost_per_1m_usd.max(0.0);
        let output = (completion_tokens as f64) * output_cost_per_1m_usd.max(0.0);
        let total = (input + output) / 1_000_000.0;
        if total.is_finite() { total } else { 0.0 }
    }

    /// Evaluates [`PrivacyMode`] and monthly budget constraints before calling any provider (`ADR-004`).
    ///
    /// - Local loopback providers (`is_local == true`) always pass immediately.
    /// - Non-local providers are strictly blocked in [`PrivacyMode::LocalOnly`] (`PrivacyBlocked`).
    /// - Non-local providers exceeding `monthly_budget_usd` are strictly blocked (`BudgetExceeded`).
    /// - Under [`PrivacyMode::AskBeforeCloud`], returns [`GuardApproval::NeedsConfirmation`] until
    ///   `user_approved` is `Some(true)` (or rejects with [`ProxyError::CloudEscalationRejected`]
    ///   when `Some(false)`).
    /// - Under [`PrivacyMode::AutoWithBudget`], allows automatically while within budget.
    pub fn check(req: &CloudCheckRequest) -> Result<GuardApproval, ProxyError> {
        if req.is_local {
            return Ok(GuardApproval::Allowed);
        }

        if req.privacy_mode == PrivacyMode::LocalOnly {
            return Err(ProxyError::PrivacyBlocked {
                provider: req.provider.clone(),
                privacy_mode: req.privacy_mode.to_string(),
            });
        }

        let spent = if req.spent_this_month_usd.is_finite() && req.spent_this_month_usd >= 0.0 {
            req.spent_this_month_usd
        } else {
            0.0
        };
        let estimated = if req.estimated_cost_usd.is_finite() && req.estimated_cost_usd >= 0.0 {
            req.estimated_cost_usd
        } else {
            f64::INFINITY
        };
        let budget = if req.monthly_budget_usd.is_finite() && req.monthly_budget_usd >= 0.0 {
            req.monthly_budget_usd
        } else {
            0.0
        };

        // Enforce monthly spend cap across ALL cloud modes (`REQ-009`, `02-architecture.md` §3.2).
        const BUDGET_EPSILON: f64 = 1e-9;
        if spent + estimated > budget + BUDGET_EPSILON {
            return Err(ProxyError::BudgetExceeded {
                spent_usd: spent,
                estimated_usd: estimated,
                monthly_budget_usd: budget,
            });
        }

        match req.privacy_mode {
            PrivacyMode::AutoWithBudget => Ok(GuardApproval::Allowed),
            PrivacyMode::AskBeforeCloud => match req.user_approved {
                Some(true) => Ok(GuardApproval::Allowed),
                Some(false) => Err(ProxyError::CloudEscalationRejected {
                    provider: req.provider.clone(),
                }),
                None => Ok(GuardApproval::NeedsConfirmation(CloudApprovalPrompt {
                    provider: req.provider.clone(),
                    model: req.model.clone(),
                    reason: req.reason.clone(),
                    estimated_cost_usd: estimated,
                    spent_this_month_usd: spent,
                    monthly_budget_usd: budget,
                })),
            },
            PrivacyMode::LocalOnly => unreachable!("handled above"),
        }
    }
}

// =============================================================================
// Policy-Compliant Fallback Chain Executor
// =============================================================================

/// Concrete or pre-flight-unavailable provider entry in a fallback chain.
#[derive(Debug, Clone)]
pub enum CandidateTarget {
    /// Ready-to-invoke enum-dispatched provider client.
    Ready(ProviderClient),
    /// Provider that could not be instantiated pre-flight (e.g. missing `api_key_env`),
    /// preserved so fallback chains can degrade safely without losing diagnostics.
    Unavailable {
        provider_name: String,
        is_local: bool,
        error_kind: UnavailableReason,
    },
}

/// Safe, secret-free reason why a candidate is unavailable pre-flight.
#[derive(Debug, Clone)]
pub enum UnavailableReason {
    MissingApiKeyEnv { env_var: String },
    Disabled,
    ConfigError(String),
}

impl UnavailableReason {
    fn to_proxy_error(&self, provider_name: &str) -> ProxyError {
        match self {
            Self::MissingApiKeyEnv { env_var } => ProxyError::MissingApiKeyEnv {
                provider: provider_name.to_string(),
                env_var: env_var.clone(),
            },
            Self::Disabled => ProxyError::NoAvailableProvider {
                reason: format!("Provider '{provider_name}' is disabled (`enabled = false`)"),
            },
            Self::ConfigError(msg) => ProxyError::NoAvailableProvider {
                reason: msg.clone(),
            },
        }
    }
}

/// One ordered candidate in a proxy fallback chain.
#[derive(Debug, Clone)]
pub struct ProviderCandidate {
    pub target: CandidateTarget,
    pub model: String,
    pub keep_alive: Option<String>,
    pub input_cost_per_1m_usd: f64,
    pub output_cost_per_1m_usd: f64,
}

impl ProviderCandidate {
    /// Creates a local candidate (`0.0` USD cost).
    pub fn local(
        client: ProviderClient,
        model: impl Into<String>,
        keep_alive: Option<String>,
    ) -> Self {
        Self {
            target: CandidateTarget::Ready(client),
            model: model.into(),
            keep_alive,
            input_cost_per_1m_usd: 0.0,
            output_cost_per_1m_usd: 0.0,
        }
    }

    /// Creates a BYOK candidate with explicit pricing per 1M input/output tokens.
    pub fn byok(
        client: ProviderClient,
        model: impl Into<String>,
        input_cost_per_1m_usd: f64,
        output_cost_per_1m_usd: f64,
    ) -> Self {
        Self {
            target: CandidateTarget::Ready(client),
            model: model.into(),
            keep_alive: None,
            input_cost_per_1m_usd,
            output_cost_per_1m_usd,
        }
    }

    /// Creates a ready BYOK candidate from a [`ResolvedByokProvider`].
    pub fn from_resolved_byok(
        resolved: &ResolvedByokProvider,
        model_override: Option<&str>,
    ) -> Result<Self, ProxyError> {
        let client = ProviderClient::from_resolved_byok(resolved)?;
        Ok(Self::byok(
            client,
            model_override.unwrap_or(&resolved.model).to_string(),
            resolved.input_cost_per_1m_usd,
            resolved.output_cost_per_1m_usd,
        ))
    }

    /// Resolves a BYOK candidate directly from `cfg` using the process environment.
    /// If `api_key_env` is absent/empty, produces a safe [`CandidateTarget::Unavailable`] entry
    /// so fallback chains can degrade cleanly to local providers without exposing secrets.
    pub fn from_byok_config(
        provider_name: &str,
        cfg: &ByokProviderConfig,
        model_override: Option<&str>,
    ) -> Self {
        Self::from_byok_config_with_env(provider_name, cfg, model_override, |k| env::var(k))
    }

    /// Race-free variant of [`Self::from_byok_config`] with an injected env lookup for offline tests.
    pub fn from_byok_config_with_env<F>(
        provider_name: &str,
        cfg: &ByokProviderConfig,
        model_override: Option<&str>,
        env_lookup: F,
    ) -> Self
    where
        F: Fn(&str) -> Result<String, env::VarError>,
    {
        let model = model_override.unwrap_or(&cfg.model).to_string();
        let input_cost = cfg.input_cost_per_1m_usd.unwrap_or(3.0);
        let output_cost = cfg.output_cost_per_1m_usd.unwrap_or(15.0);

        let is_local = cfg
            .effective_base_url(provider_name)
            .map(|url| crate::config::is_localhost_url(&url))
            .unwrap_or(false);

        if !cfg.enabled {
            return Self {
                target: CandidateTarget::Unavailable {
                    provider_name: provider_name.to_string(),
                    is_local,
                    error_kind: UnavailableReason::Disabled,
                },
                model,
                keep_alive: None,
                input_cost_per_1m_usd: input_cost,
                output_cost_per_1m_usd: output_cost,
            };
        }

        match ProviderClient::from_byok_config_with_env(provider_name, cfg, env_lookup) {
            Ok(client) => Self::byok(client, model, input_cost, output_cost),
            Err(ProxyError::MissingApiKeyEnv { env_var, .. }) => Self {
                target: CandidateTarget::Unavailable {
                    provider_name: provider_name.to_string(),
                    is_local,
                    error_kind: UnavailableReason::MissingApiKeyEnv { env_var },
                },
                model,
                keep_alive: None,
                input_cost_per_1m_usd: input_cost,
                output_cost_per_1m_usd: output_cost,
            },
            Err(other) => Self {
                target: CandidateTarget::Unavailable {
                    provider_name: provider_name.to_string(),
                    is_local,
                    error_kind: UnavailableReason::ConfigError(other.to_string()),
                },
                model,
                keep_alive: None,
                input_cost_per_1m_usd: input_cost,
                output_cost_per_1m_usd: output_cost,
            },
        }
    }

    /// Logical provider name used for telemetry and circuit breaker tracking.
    pub fn name(&self) -> &str {
        match &self.target {
            CandidateTarget::Ready(client) => client.name(),
            CandidateTarget::Unavailable { provider_name, .. } => provider_name,
        }
    }

    /// Returns `true` if this candidate strictly targets loopback (`127.0.0.1` / `localhost`).
    pub fn is_local(&self) -> bool {
        match &self.target {
            CandidateTarget::Ready(client) => client.is_local(),
            CandidateTarget::Unavailable { is_local, .. } => *is_local,
        }
    }
}

/// Governance & cost context evaluated across every candidate in a fallback execution.
#[derive(Debug, Clone)]
pub struct GuardContext {
    pub privacy_mode: PrivacyMode,
    pub monthly_budget_usd: f64,
    pub spent_this_month_usd: f64,
    pub escalation_reason: String,
    pub estimated_prompt_tokens: u64,
    pub estimated_completion_tokens: u64,
}

impl Default for GuardContext {
    fn default() -> Self {
        Self {
            privacy_mode: PrivacyMode::AskBeforeCloud,
            monthly_budget_usd: 5.0,
            spent_this_month_usd: 0.0,
            escalation_reason: "execution requested by proxy".to_string(),
            estimated_prompt_tokens: 1_000,
            estimated_completion_tokens: 1_000,
        }
    }
}

/// Secret-free diagnostic record of a skipped or failed candidate during fallback execution.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FallbackAttempt {
    pub provider: String,
    pub model: String,
    pub is_local: bool,
    pub error: String,
    pub skipped_by_circuit_breaker: bool,
    pub blocked_by_guard: bool,
}

/// Result of a guarded proxy execution including `fallback_from` telemetry (`REQ-007`).
#[derive(Debug, Clone)]
pub struct GuardedExecutionOutcome {
    pub response: ChatResponse,
    /// Name of the primary provider that failed/skipped when a fallback candidate served the request.
    pub fallback_from: Option<String>,
    /// Actual USD cost estimated from response usage (`0.0` for local providers).
    pub estimated_cost_usd: f64,
    /// Ordered list of failed or policy-blocked attempts prior to success.
    pub failed_attempts: Vec<FallbackAttempt>,
    /// Number of short transient retries performed across attempts.
    pub retries_performed: u8,
}

/// Executes ordered [`ProviderCandidate`] chains enforcing [`CostPrivacyGuard`], per-provider
/// [`CircuitBreakerRegistry`], bounded short retry, and `fallback_from` tracking.
#[derive(Debug, Clone)]
pub struct FallbackExecutor {
    breaker: Arc<Mutex<CircuitBreakerRegistry>>,
    max_transient_retries: u8,
    retry_base_backoff: Duration,
}

impl Default for FallbackExecutor {
    fn default() -> Self {
        Self::new()
    }
}

impl FallbackExecutor {
    /// Creates an executor with standard settings (`3` failures, `60s` cooldown, `1` short retry).
    pub fn new() -> Self {
        Self::with_config(
            CircuitBreakerConfig::default(),
            DEFAULT_MAX_TRANSIENT_RETRIES,
            Duration::from_millis(DEFAULT_RETRY_BASE_BACKOFF_MS),
        )
    }

    /// Creates an executor with explicit breaker and retry timings (ideal for fast offline tests).
    pub fn with_config(
        breaker_config: CircuitBreakerConfig,
        max_transient_retries: u8,
        retry_base_backoff: Duration,
    ) -> Self {
        Self {
            breaker: Arc::new(Mutex::new(CircuitBreakerRegistry::with_config(
                breaker_config,
            ))),
            max_transient_retries,
            retry_base_backoff,
        }
    }

    /// Shared handle to the underlying per-provider circuit breaker registry.
    pub fn breaker(&self) -> &Arc<Mutex<CircuitBreakerRegistry>> {
        &self.breaker
    }

    /// Returns the current [`CircuitState`] for `provider`.
    pub fn circuit_state(&self, provider: &str) -> CircuitState {
        self.breaker
            .lock()
            .expect("circuit breaker mutex poisoned")
            .state(provider)
    }

    /// Executes `candidates` non-interactively (denying `ask_before_cloud` confirmations).
    pub async fn execute(
        &self,
        candidates: &[ProviderCandidate],
        base_req: &ChatRequest,
        ctx: &GuardContext,
    ) -> Result<GuardedExecutionOutcome, ProxyError> {
        self.execute_with_approval(candidates, base_req, ctx, |_| false)
            .await
    }

    /// Executes `candidates` in order, invoking `approve_cloud` only when a cloud candidate passes
    /// non-interactive policy/budget/key/breaker checks under [`PrivacyMode::AskBeforeCloud`].
    pub async fn execute_with_approval<F>(
        &self,
        candidates: &[ProviderCandidate],
        base_req: &ChatRequest,
        ctx: &GuardContext,
        mut approve_cloud: F,
    ) -> Result<GuardedExecutionOutcome, ProxyError>
    where
        F: FnMut(&CloudApprovalPrompt) -> bool,
    {
        if candidates.is_empty() {
            return Err(ProxyError::NoAvailableProvider {
                reason: "No se proporcionaron proveedores candidatos para ejecutar la solicitud"
                    .to_string(),
            });
        }

        let mut first_failed_provider: Option<String> = None;
        let mut failed_attempts: Vec<FallbackAttempt> = Vec::new();
        let mut collected_errors: Vec<ProxyError> = Vec::new();
        let mut total_retries: u8 = 0;

        for candidate in candidates {
            let provider_name = candidate.name().to_string();
            let is_local = candidate.is_local();
            let preflight_cost_usd = if is_local {
                0.0
            } else {
                CostPrivacyGuard::estimate_cost_usd(
                    ctx.estimated_prompt_tokens,
                    ctx.estimated_completion_tokens,
                    candidate.input_cost_per_1m_usd,
                    candidate.output_cost_per_1m_usd,
                )
            };

            // 1. Mandatory pre-flight Cost & Privacy Gate check (`ADR-004`).
            let check_req = CloudCheckRequest {
                provider: provider_name.clone(),
                is_local,
                model: candidate.model.clone(),
                reason: ctx.escalation_reason.clone(),
                estimated_cost_usd: preflight_cost_usd,
                spent_this_month_usd: ctx.spent_this_month_usd,
                monthly_budget_usd: ctx.monthly_budget_usd,
                privacy_mode: ctx.privacy_mode,
                user_approved: None,
            };

            let approval = match CostPrivacyGuard::check(&check_req) {
                Ok(verdict) => verdict,
                Err(guard_err) => {
                    record_attempt(
                        &mut first_failed_provider,
                        &mut failed_attempts,
                        &mut collected_errors,
                        candidate,
                        guard_err,
                        false,
                        true,
                    );
                    continue;
                }
            };

            // 2. Check pre-flight availability (e.g. missing `api_key_env`) before prompting user.
            let client = match &candidate.target {
                CandidateTarget::Ready(c) => c,
                CandidateTarget::Unavailable { error_kind, .. } => {
                    let err = error_kind.to_proxy_error(&provider_name);
                    record_attempt(
                        &mut first_failed_provider,
                        &mut failed_attempts,
                        &mut collected_errors,
                        candidate,
                        err,
                        false,
                        false,
                    );
                    continue;
                }
            };

            // 3. Peek circuit breaker before asking for interactive confirmation.
            let currently_blocked_secs = {
                let guard = self.breaker.lock().expect("circuit breaker mutex poisoned");
                guard.blocked_retry_after_at(&provider_name, Instant::now())
            };
            if let Some(retry_after_secs) = currently_blocked_secs {
                let cb_err = ProxyError::CircuitBreakerOpen {
                    provider: provider_name.clone(),
                    retry_after_secs,
                };
                record_attempt(
                    &mut first_failed_provider,
                    &mut failed_attempts,
                    &mut collected_errors,
                    candidate,
                    cb_err,
                    true,
                    false,
                );
                continue;
            }

            // 4. If `ask_before_cloud`, obtain explicit approval and validate via `CostPrivacyGuard::check()`.
            if let GuardApproval::NeedsConfirmation(prompt) = approval {
                let user_said_yes = approve_cloud(&prompt);
                let final_check = CloudCheckRequest {
                    user_approved: Some(user_said_yes),
                    ..check_req
                };
                if let Err(rejected_err) = CostPrivacyGuard::check(&final_check) {
                    record_attempt(
                        &mut first_failed_provider,
                        &mut failed_attempts,
                        &mut collected_errors,
                        candidate,
                        rejected_err,
                        false,
                        true,
                    );
                    continue;
                }
            }

            // 5. Reserve circuit breaker slot (`Closed` or expired `Open -> HalfOpen` single probe).
            let allow_result = {
                let mut guard = self.breaker.lock().expect("circuit breaker mutex poisoned");
                guard.check_allow(&provider_name)
            };
            if let Err(cb_err) = allow_result {
                record_attempt(
                    &mut first_failed_provider,
                    &mut failed_attempts,
                    &mut collected_errors,
                    candidate,
                    cb_err,
                    true,
                    false,
                );
                continue;
            }

            // 6. Execute candidate with bounded short backoff retry on transient `429`/timeout.
            let mut candidate_req = base_req.clone();
            candidate_req.model = candidate.model.clone();
            if candidate.keep_alive.is_some() {
                candidate_req.keep_alive = candidate.keep_alive.clone();
            }

            let mut attempt_retry: u8 = 0;
            let call_result = loop {
                match client.complete(&candidate_req).await {
                    Ok(resp) => break Ok(resp),
                    Err(err)
                        if attempt_retry < self.max_transient_retries
                            && is_short_retryable(&err) =>
                    {
                        attempt_retry = attempt_retry.saturating_add(1);
                        total_retries = total_retries.saturating_add(1);
                        let multiplier = 1u32 << (attempt_retry.saturating_sub(1).min(4));
                        let delay = self.retry_base_backoff.saturating_mul(multiplier);
                        tracing::warn!(
                            provider = provider_name.as_str(),
                            retry = attempt_retry,
                            delay_ms = delay.as_millis() as u64,
                            error = %err,
                            "Error transitorio; ejecutando reintento corto antes de fallback"
                        );
                        if !delay.is_zero() {
                            tokio::time::sleep(delay).await;
                        }
                    }
                    Err(err) => break Err(err),
                }
            };

            match call_result {
                Ok(response) => {
                    {
                        let mut guard = self.breaker.lock().expect("circuit breaker mutex poisoned");
                        guard.record_success(&provider_name);
                    }

                    let actual_cost_usd = if is_local {
                        0.0
                    } else {
                        CostPrivacyGuard::estimate_cost_usd(
                            response.prompt_tokens,
                            response.completion_tokens,
                            candidate.input_cost_per_1m_usd,
                            candidate.output_cost_per_1m_usd,
                        )
                    };

                    return Ok(GuardedExecutionOutcome {
                        response,
                        fallback_from: first_failed_provider,
                        estimated_cost_usd: actual_cost_usd,
                        failed_attempts,
                        retries_performed: total_retries,
                    });
                }
                Err(err) => {
                    {
                        let mut guard = self.breaker.lock().expect("circuit breaker mutex poisoned");
                        if is_circuit_breaker_failure(&err) {
                            guard.record_failure(&provider_name);
                        } else {
                            guard.release_half_open_probe(&provider_name);
                        }
                    }

                    let can_fallback = should_fallback(&err);
                    record_attempt(
                        &mut first_failed_provider,
                        &mut failed_attempts,
                        &mut collected_errors,
                        candidate,
                        err,
                        false,
                        false,
                    );

                    if !can_fallback {
                        break;
                    }
                }
            }
        }

        Err(select_terminal_error(collected_errors, &failed_attempts))
    }
}

fn record_attempt(
    first_failed_provider: &mut Option<String>,
    failed_attempts: &mut Vec<FallbackAttempt>,
    collected_errors: &mut Vec<ProxyError>,
    candidate: &ProviderCandidate,
    err: ProxyError,
    skipped_by_circuit_breaker: bool,
    blocked_by_guard: bool,
) {
    let provider = candidate.name().to_string();
    if first_failed_provider.is_none() {
        *first_failed_provider = Some(provider.clone());
    }
    failed_attempts.push(FallbackAttempt {
        provider,
        model: candidate.model.clone(),
        is_local: candidate.is_local(),
        error: err.to_string(),
        skipped_by_circuit_breaker,
        blocked_by_guard,
    });
    collected_errors.push(err);
}

fn select_terminal_error(
    mut errors: Vec<ProxyError>,
    attempts: &[FallbackAttempt],
) -> ProxyError {
    if errors.len() == 1 {
        return errors.remove(0);
    }

    if !errors.is_empty() {
        if errors
            .iter()
            .all(|e| matches!(e, ProxyError::PrivacyBlocked { .. }))
        {
            return errors.remove(0);
        }
        if errors
            .iter()
            .all(|e| matches!(e, ProxyError::BudgetExceeded { .. }))
        {
            return errors.remove(0);
        }
        if errors
            .iter()
            .all(|e| matches!(e, ProxyError::CloudEscalationRejected { .. }))
        {
            return errors.remove(0);
        }
        if errors
            .iter()
            .all(|e| matches!(e, ProxyError::CircuitBreakerOpen { .. }))
        {
            return errors.remove(0);
        }
    }

    let summary = attempts
        .iter()
        .map(|a| format!("[{}] {}", a.provider, a.error))
        .collect::<Vec<_>>()
        .join(" | ");

    ProxyError::NoAvailableProvider { reason: summary }
}

// =============================================================================
// Unit tests (`cargo test guard`)
// =============================================================================

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{ByokKind, DEFAULT_GEMINI_BASE_URL, SecretString};
    use crate::proxy::providers::{AnthropicClient, ChatMessage, GeminiClient, MockClient};
    use std::collections::HashMap;

    fn sample_chat_request() -> ChatRequest {
        ChatRequest::new(
            "default-model",
            vec![
                ChatMessage::system("Eres arquitecto SDD"),
                ChatMessage::user("Diseña arquitectura local-first"),
            ],
        )
    }

    fn mock_ok_response(provider: &str, model: &str, content: &str) -> ChatResponse {
        ChatResponse {
            content: content.to_string(),
            model: model.to_string(),
            provider: provider.to_string(),
            prompt_tokens: 1_000,
            completion_tokens: 500,
            latency_ms: 15,
            finish_reason: Some("stop".to_string()),
        }
    }

    #[test]
    fn guard_circuit_breaker_opens_after_3_failures_and_recovers_via_half_open_after_60s() {
        let mut cb = CircuitBreakerRegistry::new();
        let t0 = Instant::now();

        assert_eq!(cb.state_at("gemini", t0), CircuitState::Closed);
        assert!(cb.check_allow_at("gemini", t0).is_ok());

        // 1st and 2nd failure keep circuit Closed
        cb.record_failure_at("gemini", t0);
        assert_eq!(cb.consecutive_failures("gemini"), 1);
        assert_eq!(cb.state_at("gemini", t0), CircuitState::Closed);

        cb.record_failure_at("gemini", t0 + Duration::from_secs(1));
        assert_eq!(cb.consecutive_failures("gemini"), 2);
        assert_eq!(cb.state_at("gemini", t0 + Duration::from_secs(1)), CircuitState::Closed);

        // 3rd consecutive failure opens circuit for 60s
        let t_open = t0 + Duration::from_secs(2);
        cb.record_failure_at("gemini", t_open);
        assert_eq!(cb.state_at("gemini", t_open), CircuitState::Open);

        // Blocked during cooldown (e.g. +30s -> ~30s remaining)
        let err_open = cb
            .check_allow_at("gemini", t_open + Duration::from_secs(30))
            .expect_err("circuit must reject while Open");
        assert!(matches!(
            err_open,
            ProxyError::CircuitBreakerOpen {
                ref provider,
                retry_after_secs,
            } if provider == "gemini" && (29..=30).contains(&retry_after_secs)
        ));

        // After 60s -> transitions to HalfOpen and permits EXACTLY 1 probe
        let t_half = t_open + Duration::from_secs(60);
        assert_eq!(cb.state_at("gemini", t_half), CircuitState::HalfOpen);
        assert!(cb.check_allow_at("gemini", t_half).is_ok());

        // Concurrent 2nd request while probe is in flight is blocked
        let concurrent_err = cb
            .check_allow_at("gemini", t_half + Duration::from_millis(10))
            .expect_err("only 1 HalfOpen probe allowed at a time");
        assert!(matches!(
            concurrent_err,
            ProxyError::CircuitBreakerOpen { .. }
        ));

        // If probe fails -> immediately re-opens for another 60s
        let t_reopen = t_half + Duration::from_millis(50);
        cb.record_failure_at("gemini", t_reopen);
        assert_eq!(cb.state_at("gemini", t_reopen), CircuitState::Open);
        assert!(cb
            .check_allow_at("gemini", t_reopen + Duration::from_secs(59))
            .is_err());

        // After second 60s cooldown -> probe succeeds -> Closed with failure counter reset!
        let t_recover = t_reopen + Duration::from_secs(60);
        assert!(cb.check_allow_at("gemini", t_recover).is_ok());
        cb.record_success_at("gemini", t_recover + Duration::from_millis(20));
        assert_eq!(cb.state_at("gemini", t_recover + Duration::from_millis(20)), CircuitState::Closed);
        assert_eq!(cb.consecutive_failures("gemini"), 0);
    }

    #[tokio::test]
    async fn guard_fallback_records_fallback_from_and_skips_open_circuit_breaker() {
        // Primary `gemini` fails with 429/500 3 times across 3 invocations -> opens breaker;
        // 4th invocation skips `gemini` with 0 calls and routes directly to `anthropic` fallback.
        let gemini_mock = MockClient::from_results(
            "gemini",
            vec![
                Err(ProxyError::RateLimited {
                    provider: "gemini".to_string(),
                    retry_after_secs: Some(30), // > 5s => no short retry, fast fallback
                }),
                Err(ProxyError::Http {
                    provider: "gemini".to_string(),
                    status: Some(500),
                    detail: "internal error".to_string(),
                }),
                Err(ProxyError::Http {
                    provider: "gemini".to_string(),
                    status: Some(503),
                    detail: "service unavailable".to_string(),
                }),
            ],
        )
        .with_is_local(false);

        let anthropic_mock = MockClient::from_results(
            "anthropic",
            vec![
                Ok(mock_ok_response("anthropic", "claude-sonnet-4", "ok-1")),
                Ok(mock_ok_response("anthropic", "claude-sonnet-4", "ok-2")),
                Ok(mock_ok_response("anthropic", "claude-sonnet-4", "ok-3")),
                Ok(mock_ok_response("anthropic", "claude-sonnet-4", "ok-4-skipped-open")),
            ],
        )
        .with_is_local(false);

        let executor = FallbackExecutor::with_config(
            CircuitBreakerConfig {
                failure_threshold: 3,
                cooldown: Duration::from_secs(60),
            },
            0, // disable transient retry so each call = 1 attempt
            Duration::ZERO,
        );

        let candidates = vec![
            ProviderCandidate::byok(
                ProviderClient::Mock(gemini_mock.clone()),
                "gemini-2.5-pro",
                1.25,
                10.0,
            ),
            ProviderCandidate::byok(
                ProviderClient::Mock(anthropic_mock.clone()),
                "claude-sonnet-4",
                3.0,
                15.0,
            ),
        ];

        let ctx = GuardContext {
            privacy_mode: PrivacyMode::AutoWithBudget,
            monthly_budget_usd: 5.0,
            spent_this_month_usd: 0.0,
            escalation_reason: "G2 arquitectura compleja".to_string(),
            estimated_prompt_tokens: 1_000,
            estimated_completion_tokens: 500,
        };
        let req = sample_chat_request();

        // Calls 1..=3 fail on gemini -> fallback to anthropic, recording `fallback_from = Some("gemini")`
        for expected_text in ["ok-1", "ok-2", "ok-3"] {
            let outcome = executor
                .execute(&candidates, &req, &ctx)
                .await
                .expect("fallback to anthropic must succeed");
            assert_eq!(outcome.response.provider, "anthropic");
            assert_eq!(outcome.response.content, expected_text);
            assert_eq!(outcome.fallback_from.as_deref(), Some("gemini"));
            assert_eq!(outcome.failed_attempts.len(), 1);
            assert!(!outcome.failed_attempts[0].skipped_by_circuit_breaker);
            // Cost math for 1000 input @ $3/1M + 500 output @ $15/1M = $0.003 + $0.0075 = $0.0105
            assert!((outcome.estimated_cost_usd - 0.0105).abs() < 1e-9);
        }

        // After 3 consecutive failures, gemini's circuit breaker MUST be Open!
        assert_eq!(executor.circuit_state("gemini"), CircuitState::Open);
        assert_eq!(gemini_mock.recorded_requests().len(), 3);

        // Call 4 must skip gemini immediately without invoking it, recording `skipped_by_circuit_breaker = true`
        let fourth = executor
            .execute(&candidates, &req, &ctx)
            .await
            .expect("call 4 must bypass open gemini to anthropic");
        assert_eq!(fourth.response.content, "ok-4-skipped-open");
        assert_eq!(fourth.fallback_from.as_deref(), Some("gemini"));
        assert!(fourth.failed_attempts[0].skipped_by_circuit_breaker);
        // Gemini received NO 4th request while Open!
        assert_eq!(gemini_mock.recorded_requests().len(), 3);
        assert_eq!(anthropic_mock.recorded_requests().len(), 4);
    }

    #[tokio::test]
    async fn guard_short_retries_rate_limit_once_before_succeeding_or_falling_back() {
        let primary_mock = MockClient::from_results(
            "gemini",
            vec![
                Err(ProxyError::RateLimited {
                    provider: "gemini".to_string(),
                    retry_after_secs: Some(1),
                }),
                Ok(mock_ok_response("gemini", "gemini-2.5-pro", "recovered-on-retry")),
            ],
        )
        .with_is_local(false);

        let executor = FallbackExecutor::with_config(
            CircuitBreakerConfig::default(),
            1,
            Duration::ZERO,
        );

        let candidates = vec![ProviderCandidate::byok(
            ProviderClient::Mock(primary_mock.clone()),
            "gemini-2.5-pro",
            1.25,
            10.0,
        )];
        let ctx = GuardContext {
            privacy_mode: PrivacyMode::AutoWithBudget,
            ..GuardContext::default()
        };

        let outcome = executor
            .execute(&candidates, &sample_chat_request(), &ctx)
            .await
            .expect("should succeed on short retry");

        assert_eq!(outcome.response.content, "recovered-on-retry");
        assert_eq!(outcome.fallback_from, None);
        assert_eq!(outcome.retries_performed, 1);
        assert_eq!(primary_mock.recorded_requests().len(), 2);
        assert_eq!(executor.circuit_state("gemini"), CircuitState::Closed);
    }

    #[tokio::test]
    async fn guard_local_only_never_invokes_cloud_byok_even_on_local_fallback() {
        let local_mock = MockClient::from_results(
            "ollama",
            vec![Err(ProxyError::OllamaUnreachable {
                base_url: "http://127.0.0.1:11434".to_string(),
                detail: "connection refused".to_string(),
            })],
        )
        .with_is_local(true);

        let cloud_mock = MockClient::from_results(
            "gemini",
            vec![Ok(mock_ok_response("gemini", "gemini-2.5-pro", "SHOULD-NEVER-RUN"))],
        )
        .with_is_local(false);

        let executor = FallbackExecutor::with_config(
            CircuitBreakerConfig::default(),
            0,
            Duration::ZERO,
        );

        let candidates = vec![
            ProviderCandidate::local(
                ProviderClient::Mock(local_mock.clone()),
                "qwen2.5:7b",
                Some("5m".to_string()),
            ),
            ProviderCandidate::byok(
                ProviderClient::Mock(cloud_mock.clone()),
                "gemini-2.5-pro",
                1.25,
                10.0,
            ),
        ];

        let ctx = GuardContext {
            privacy_mode: PrivacyMode::LocalOnly,
            ..GuardContext::default()
        };

        let err = executor
            .execute(&candidates, &sample_chat_request(), &ctx)
            .await
            .expect_err("LocalOnly must never fall back to cloud BYOK");

        // Zero requests hit cloud_mock!
        assert_eq!(cloud_mock.recorded_requests().len(), 0);
        assert_eq!(local_mock.recorded_requests().len(), 1);
        assert!(err.to_string().contains("local_only"));

        // Direct cloud-only chain returns `PrivacyBlocked` directly
        let cloud_only_err = executor
            .execute(&candidates[1..], &sample_chat_request(), &ctx)
            .await
            .expect_err("cloud-only under LocalOnly must fail with PrivacyBlocked");
        assert!(matches!(
            cloud_only_err,
            ProxyError::PrivacyBlocked {
                ref provider,
                ref privacy_mode,
            } if provider == "gemini" && privacy_mode == "local_only"
        ));
        assert_eq!(cloud_mock.recorded_requests().len(), 0);
    }

    #[tokio::test]
    async fn guard_ask_before_cloud_rejection_and_budget_exhaustion_degrade_to_local_strong() {
        let cloud_mock = MockClient::from_results(
            "anthropic",
            vec![Ok(mock_ok_response("anthropic", "claude-sonnet-4", "cloud-answer"))],
        )
        .with_is_local(false);

        let local_mock = MockClient::from_results(
            "ollama",
            vec![
                Ok(mock_ok_response("ollama", "qwen2.5:7b", "local-after-deny")),
                Ok(mock_ok_response("ollama", "qwen2.5:7b", "local-after-budget")),
            ],
        )
        .with_is_local(true);

        let executor = FallbackExecutor::with_config(
            CircuitBreakerConfig::default(),
            0,
            Duration::ZERO,
        );

        let candidates = vec![
            ProviderCandidate::byok(
                ProviderClient::Mock(cloud_mock.clone()),
                "claude-sonnet-4",
                3.0,
                15.0,
            ),
            ProviderCandidate::local(
                ProviderClient::Mock(local_mock.clone()),
                "qwen2.5:7b",
                Some("5m".to_string()),
            ),
        ];

        // 1) User rejects cloud escalation in `ask_before_cloud` -> degrades to local ollama
        let ask_ctx = GuardContext {
            privacy_mode: PrivacyMode::AskBeforeCloud,
            monthly_budget_usd: 5.0,
            spent_this_month_usd: 0.25,
            escalation_reason: "contexto > 8000 tokens".to_string(),
            estimated_prompt_tokens: 10_000,
            estimated_completion_tokens: 2_000,
        };

        let mut seen_prompts = Vec::new();
        let outcome_deny = executor
            .execute_with_approval(&candidates, &sample_chat_request(), &ask_ctx, |prompt| {
                seen_prompts.push(prompt.clone());
                false
            })
            .await
            .expect("must degrade cleanly to local_strong on user deny");

        assert_eq!(seen_prompts.len(), 1);
        assert_eq!(seen_prompts[0].provider, "anthropic");
        assert!(seen_prompts[0].estimated_cost_usd > 0.0);
        assert_eq!(outcome_deny.response.provider, "ollama");
        assert_eq!(outcome_deny.response.content, "local-after-deny");
        assert_eq!(outcome_deny.fallback_from.as_deref(), Some("anthropic"));
        assert!(outcome_deny.failed_attempts[0].blocked_by_guard);
        assert_eq!(cloud_mock.recorded_requests().len(), 0);

        // 2) Monthly budget already exhausted -> blocks cloud WITHOUT prompting user and degrades to local
        let over_budget_ctx = GuardContext {
            privacy_mode: PrivacyMode::AskBeforeCloud,
            monthly_budget_usd: 5.0,
            spent_this_month_usd: 4.99,
            escalation_reason: "G2 arquitectura".to_string(),
            estimated_prompt_tokens: 10_000,
            estimated_completion_tokens: 2_000, // ~$0.06 > $0.01 remaining
        };

        let mut prompt_called_when_over_budget = false;
        let outcome_budget = executor
            .execute_with_approval(
                &candidates,
                &sample_chat_request(),
                &over_budget_ctx,
                |_| {
                    prompt_called_when_over_budget = true;
                    true
                },
            )
            .await
            .expect("must degrade cleanly to local_strong when budget exhausted");

        assert!(!prompt_called_when_over_budget);
        assert_eq!(outcome_budget.response.provider, "ollama");
        assert_eq!(outcome_budget.response.content, "local-after-budget");
        assert_eq!(outcome_budget.fallback_from.as_deref(), Some("anthropic"));
        assert_eq!(cloud_mock.recorded_requests().len(), 0);
        // Circuit breaker must NOT be tripped by guard/budget rejections
        assert_eq!(executor.circuit_state("anthropic"), CircuitState::Closed);

        // Cloud-only chain when budget exceeded returns `BudgetExceeded` directly
        let budget_err = executor
            .execute(&candidates[..1], &sample_chat_request(), &over_budget_ctx)
            .await
            .expect_err("cloud-only over budget must fail with BudgetExceeded");
        assert!(matches!(budget_err, ProxyError::BudgetExceeded { .. }));
    }

    #[tokio::test]
    async fn guard_rejects_missing_api_key_and_401_safely_without_exposing_secrets() {
        let secret_gemini = "AIzaSySecretKeyNeverLeak987654321";
        let secret_anthropic = "sk-ant-api03-SecretNeverLeak123456";

        // Verify native clients redact secrets in Debug & error output
        let gemini_client = GeminiClient::new(
            "gemini",
            DEFAULT_GEMINI_BASE_URL,
            SecretString::new(secret_gemini),
            Some("GEMINI_API_KEY".to_string()),
            60,
        )
        .expect("build gemini");
        let anthropic_client = AnthropicClient::new(
            "anthropic",
            crate::config::DEFAULT_ANTHROPIC_BASE_URL,
            SecretString::new(secret_anthropic),
            Some("ANTHROPIC_API_KEY".to_string()),
            60,
        )
        .expect("build anthropic");
        assert!(!format!("{gemini_client:?}").contains(secret_gemini));
        assert!(!format!("{anthropic_client:?}").contains(secret_anthropic));

        // 1) Missing `GEMINI_API_KEY` env var builds an Unavailable candidate that safely falls back
        //    to local Ollama and NEVER leaks any secret or prompts the user needlessly.
        let gemini_cfg = ByokProviderConfig {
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
        let missing_gemini = ProviderCandidate::from_byok_config_with_env(
            "gemini",
            &gemini_cfg,
            None,
            |k| {
                empty_env
                    .get(k)
                    .map(|v| (*v).to_string())
                    .ok_or(env::VarError::NotPresent)
            },
        );

        let local_fallback = MockClient::from_results(
            "ollama",
            vec![Ok(mock_ok_response(
                "ollama",
                "qwen2.5:7b",
                "safe-local-fallback",
            ))],
        )
        .with_is_local(true);

        let executor = FallbackExecutor::with_config(
            CircuitBreakerConfig::default(),
            0,
            Duration::ZERO,
        );
        let ctx = GuardContext {
            privacy_mode: PrivacyMode::AutoWithBudget,
            ..GuardContext::default()
        };

        // Without fallback: returns exact `MissingApiKeyEnv` mentioning only the variable name.
        let missing_err = executor
            .execute(std::slice::from_ref(&missing_gemini), &sample_chat_request(), &ctx)
            .await
            .expect_err("missing env var without fallback must fail");
        assert!(matches!(
            missing_err,
            ProxyError::MissingApiKeyEnv {
                ref provider,
                ref env_var,
            } if provider == "gemini" && env_var == "GEMINI_API_KEY"
        ));

        // With local fallback: degrades cleanly and records `fallback_from = Some("gemini")`.
        let recovered = executor
            .execute(
                &[
                    missing_gemini,
                    ProviderCandidate::local(
                        ProviderClient::Mock(local_fallback),
                        "qwen2.5:7b",
                        Some("5m".to_string()),
                    ),
                ],
                &sample_chat_request(),
                &ctx,
            )
            .await
            .expect("missing key should fall back to local ollama");
        assert_eq!(recovered.response.provider, "ollama");
        assert_eq!(recovered.fallback_from.as_deref(), Some("gemini"));
        assert!(recovered.failed_attempts[0].error.contains("GEMINI_API_KEY"));

        // 2) HTTP 401 from Anthropic falls back without tripping the circuit breaker or leaking key
        let auth_err = anthropic_client.map_http_status(401, None, "invalid api key");
        let auth_fail_mock = MockClient::from_results("anthropic", vec![Err(auth_err)])
            .with_is_local(false);
        let local_after_401 = MockClient::from_results(
            "ollama",
            vec![Ok(mock_ok_response("ollama", "qwen2.5:7b", "after-401"))],
        )
        .with_is_local(true);

        let outcome_401 = executor
            .execute(
                &[
                    ProviderCandidate::byok(
                        ProviderClient::Mock(auth_fail_mock),
                        "claude-sonnet-4",
                        3.0,
                        15.0,
                    ),
                    ProviderCandidate::local(
                        ProviderClient::Mock(local_after_401),
                        "qwen2.5:7b",
                        None,
                    ),
                ],
                &sample_chat_request(),
                &ctx,
            )
            .await
            .expect("401 should fall back safely to local");
        assert_eq!(outcome_401.response.content, "after-401");
        assert_eq!(outcome_401.fallback_from.as_deref(), Some("anthropic"));
        assert!(outcome_401.failed_attempts[0].error.contains("ANTHROPIC_API_KEY"));
        assert!(!outcome_401.failed_attempts[0].error.contains(secret_anthropic));
        // Auth error (401) is NOT a transient network/5xx/429 failure -> circuit stays Closed
        assert_eq!(executor.circuit_state("anthropic"), CircuitState::Closed);
    }
}
