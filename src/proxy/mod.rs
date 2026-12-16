//! Hybrid Local-First LLM Proxy (`REQ-007`, `REQ-009`, `ADR-002`, `ADR-004`).
//!
//! - [`providers`]: Closed enum-dispatched clients (`Ollama`, `OpenAiCompat`, `Gemini`,
//!   `Anthropic`, `Mock`) using `reqwest` + `rustls-tls`.
//! - [`guard`]: Per-provider circuit breaker (`3` failures -> `60s` cooldown -> `HalfOpen`),
//!   mandatory [`CostPrivacyGuard::check()`], and policy-compliant fallback execution.
//! - [`router`]: Deterministic KB-aware & VRAM-aware hybrid routing (`LocalFast`, `LocalStrong`,
//!   `CloudByok`), `routing_decisions` persistence, and `okspec metrics` savings aggregation.

pub mod guard;
pub mod providers;
pub mod router;

pub use guard::{
    CircuitBreakerConfig, CircuitBreakerRegistry, CircuitState, CloudApprovalPrompt,
    CloudCheckRequest, CostPrivacyGuard, FallbackAttempt, FallbackExecutor, GuardApproval,
    GuardContext, GuardedExecutionOutcome, ProviderCandidate,
};
pub use router::{
    CloudCostBaseline, HybridRouter, ProxyMetricsSummary, RouteInput, RoutedExecutionResult,
    RouterPool, RoutingPlan, RoutingPolicy, TaskKind, TieredCandidate, compute_metrics_summary,
    estimate_messages_tokens, estimate_tokens, load_metrics_summary,
};
