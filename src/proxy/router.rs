//! Hybrid Local-First Proxy Router, VRAM tier affinity (`ADR-004`), `routing_decisions`
//! persistence, and telemetry / savings aggregation (`REQ-009`, `NFR-001`, `NFR-003`).
//!
//! Deterministic 4-rule routing order (`ADR-004` / `02-architecture.md` §3.2):
//! 1. **VRAM Tier Affinity (`AutoRepair`):** If `LocalStrong` is already resident in GPU VRAM
//!    during the current phase/repair loop, keep `LocalStrong` to avoid evicting `7B` for `3B`.
//! 2. **High KB Similarity or Simple/Mechanical Task (`LocalFast`):** If `kb_top_similarity >=
//!    threshold` (default `0.78`) or task is lightweight (`Clarification`, `Summary`, standalone
//!    `AutoRepair`) within `local_context_token_limit`, select `LocalFast`.
//! 3. **Complex / Context-Overflow Escalation (`CloudByok` gated by `CostPrivacyGuard`):** If
//!    `estimated_prompt_tokens > local_context_token_limit` (default `8,000`) or `force_complex`
//!    with low KB similarity:
//!    - Under `local_only`: strictly force `LocalStrong` (0 cloud candidates).
//!    - Otherwise: propose `CloudByok` with automatic degradation to `LocalStrong` if budget is
//!      exhausted, the user denies `ask_before_cloud`, or BYOK fails.
//! 4. **Default Local-First Workhorse (`LocalStrong`):** All standard `G0..G3` tasks within local
//!    context limits run on `LocalStrong` (`qwen2.5:7b`).

use crate::config::{Config, PrivacyMode};
use crate::error::{OkspecError, ProxyError, Result};
use crate::proxy::guard::{
    CloudApprovalPrompt, CostPrivacyGuard, FallbackAttempt, FallbackExecutor, GuardContext,
    ProviderCandidate,
};
use crate::proxy::providers::{
    ChatMessage, ChatRequest, ChatResponse, OllamaClient, OpenAiCompatClient, ProviderClient,
};
use crate::storage::{RoutingDecisionRecord, RoutingTier, StateStore};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use std::env;
use std::fmt;
use std::sync::{Arc, Mutex};
use uuid::Uuid;

/// Default cloud reference input pricing ($3.00 / 1M tokens) used to calculate savings vs all-cloud.
pub const DEFAULT_BASELINE_INPUT_COST_PER_1M_USD: f64 = 3.00;
/// Default cloud reference output pricing ($15.00 / 1M tokens) used to calculate savings vs all-cloud.
pub const DEFAULT_BASELINE_OUTPUT_COST_PER_1M_USD: f64 = 15.00;

/// Calibrated offline token estimator (`02-architecture.md` §7.2): `chars / 3.8` with +15% safety margin.
pub fn estimate_tokens(text: &str) -> usize {
    let chars = text.chars().count();
    if chars == 0 {
        return 0;
    }
    (((chars as f64) / 3.8) * 1.15).ceil() as usize
}

/// Estimates total prompt tokens for a slice of chat messages including per-turn framing overhead.
pub fn estimate_messages_tokens(messages: &[ChatMessage]) -> usize {
    messages
        .iter()
        .map(|m| estimate_tokens(&m.content).saturating_add(4))
        .sum()
}

/// Logical task category evaluated by [`HybridRouter::plan_route`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskKind {
    /// Short interactive clarification questions (e.g. `G0` discovery).
    Clarification,
    /// Lightweight summary / triage.
    Summary,
    /// Primary SDD artifact generation, `--feedback` refinement, or `--refresh` reconciliation.
    DraftGeneration,
    /// Targeted Spec Linter auto-repair retry (`<= 2` attempts).
    AutoRepair,
}

impl TaskKind {
    pub fn default_estimated_completion_tokens(self) -> usize {
        match self {
            Self::Clarification => 384,
            Self::Summary => 512,
            Self::AutoRepair => 1_536,
            Self::DraftGeneration => 2_048,
        }
    }
}

impl fmt::Display for TaskKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Clarification => f.write_str("clarification"),
            Self::Summary => f.write_str("summary"),
            Self::DraftGeneration => f.write_str("generation"),
            Self::AutoRepair => f.write_str("auto-repair"),
        }
    }
}

/// Policy thresholds governing [`HybridRouter`] decisions (`ADR-004`, `REQ-009`).
#[derive(Debug, Clone, PartialEq)]
pub struct RoutingPolicy {
    pub kb_similarity_threshold: f32,
    pub local_context_token_limit: usize,
    pub privacy_mode: PrivacyMode,
    pub monthly_budget_usd: f64,
}

impl RoutingPolicy {
    /// Builds a [`RoutingPolicy`] from global [`Config`] with an optional CLI `PrivacyMode` override.
    pub fn from_config(config: &Config, privacy_override: Option<PrivacyMode>) -> Self {
        Self {
            kb_similarity_threshold: config.defaults.kb_similarity_threshold,
            local_context_token_limit: config.defaults.local_context_token_limit,
            privacy_mode: privacy_override.unwrap_or(config.defaults.privacy_mode),
            monthly_budget_usd: config.defaults.monthly_budget_usd,
        }
    }
}

impl Default for RoutingPolicy {
    fn default() -> Self {
        Self {
            kb_similarity_threshold: 0.78,
            local_context_token_limit: 8_000,
            privacy_mode: PrivacyMode::AskBeforeCloud,
            monthly_budget_usd: 5.0,
        }
    }
}

/// Pre-built candidate pools grouped by execution tier (`LocalFast`, `LocalStrong`, `CloudByok`).
#[derive(Debug, Clone, Default)]
pub struct RouterPool {
    pub local_fast: Vec<ProviderCandidate>,
    pub local_strong: Vec<ProviderCandidate>,
    pub cloud_byok: Vec<ProviderCandidate>,
}

impl RouterPool {
    /// Constructs a [`RouterPool`] directly from explicit candidate vectors (ideal for offline tests).
    pub fn new(
        local_fast: Vec<ProviderCandidate>,
        local_strong: Vec<ProviderCandidate>,
        cloud_byok: Vec<ProviderCandidate>,
    ) -> Self {
        Self {
            local_fast,
            local_strong,
            cloud_byok,
        }
    }

    /// Builds a [`RouterPool`] from [`Config`], reading BYOK keys from the process environment.
    pub fn from_config(config: &Config) -> std::result::Result<Self, ProxyError> {
        Self::from_config_with_env(config, |k| env::var(k))
    }

    /// Race-free variant of [`Self::from_config`] with an injected env lookup for offline tests.
    pub fn from_config_with_env<F>(
        config: &Config,
        env_lookup: F,
    ) -> std::result::Result<Self, ProxyError>
    where
        F: Fn(&str) -> std::result::Result<String, env::VarError> + Copy,
    {
        let ollama_client = ProviderClient::Ollama(OllamaClient::from_config(&config.local.ollama)?);
        let keep_alive = Some(config.local.ollama.keep_alive.clone());

        let mut local_fast = vec![ProviderCandidate::local(
            ollama_client.clone(),
            config.local.ollama.fast_model.clone(),
            keep_alive.clone(),
        )];
        let mut local_strong = vec![ProviderCandidate::local(
            ollama_client,
            config.local.ollama.strong_model.clone(),
            keep_alive,
        )];

        if let Some(lm) = &config.local.lm_studio {
            let lm_client = ProviderClient::OpenAiCompat(OpenAiCompatClient::new_local(
                "lm_studio",
                &lm.base_url,
                lm.request_timeout_secs,
            )?);
            local_fast.push(ProviderCandidate::local(
                lm_client.clone(),
                lm.fast_model.clone(),
                None,
            ));
            local_strong.push(ProviderCandidate::local(
                lm_client,
                lm.strong_model.clone(),
                None,
            ));
        }

        let mut cloud_byok = Vec::new();
        for (name, byok_cfg) in &config.byok {
            if !byok_cfg.enabled {
                continue;
            }
            cloud_byok.push(ProviderCandidate::from_byok_config_with_env(
                name, byok_cfg, None, env_lookup,
            ));
        }

        Ok(Self {
            local_fast,
            local_strong,
            cloud_byok,
        })
    }

    fn find_by_name(&self, name: &str) -> Option<(RoutingTier, ProviderCandidate)> {
        if let Some(c) = self
            .local_strong
            .iter()
            .find(|c| c.name().eq_ignore_ascii_case(name))
        {
            return Some((RoutingTier::LocalStrong, c.clone()));
        }
        if let Some(c) = self
            .local_fast
            .iter()
            .find(|c| c.name().eq_ignore_ascii_case(name))
        {
            return Some((RoutingTier::LocalFast, c.clone()));
        }
        if let Some(c) = self
            .cloud_byok
            .iter()
            .find(|c| c.name().eq_ignore_ascii_case(name))
        {
            return Some((RoutingTier::CloudByok, c.clone()));
        }
        None
    }
}

/// Inputs evaluated by [`HybridRouter::plan_route`] for a single LLM invocation.
#[derive(Debug, Clone)]
pub struct RouteInput {
    pub phase: String,
    pub task_kind: TaskKind,
    pub estimated_prompt_tokens: usize,
    pub estimated_completion_tokens: usize,
    pub kb_top_similarity: f32,
    /// Optional explicit VRAM affinity override; if `None`, router reads its tracked session tier.
    pub active_local_tier: Option<RoutingTier>,
    /// Optional explicit `--provider` CLI flag.
    pub explicit_provider: Option<String>,
    /// Optional explicit `--model` CLI flag.
    pub explicit_model: Option<String>,
    /// Marks high architectural complexity eligible for BYOK escalation when KB similarity is low.
    pub force_complex: bool,
}

impl RouteInput {
    /// Creates a standard [`RouteInput`] for `phase` and `task_kind`.
    pub fn new(phase: impl Into<String>, task_kind: TaskKind, estimated_prompt_tokens: usize) -> Self {
        Self {
            phase: phase.into(),
            task_kind,
            estimated_prompt_tokens,
            estimated_completion_tokens: task_kind.default_estimated_completion_tokens(),
            kb_top_similarity: 0.0,
            active_local_tier: None,
            explicit_provider: None,
            explicit_model: None,
            force_complex: false,
        }
    }
}

/// Candidate entry paired with the [`RoutingTier`] it represents in a [`RoutingPlan`].
#[derive(Debug, Clone)]
pub struct TieredCandidate {
    pub tier: RoutingTier,
    pub candidate: ProviderCandidate,
}

/// Deterministic pre-execution plan produced by [`HybridRouter::plan_route`].
#[derive(Debug, Clone)]
pub struct RoutingPlan {
    pub proposed_tier: RoutingTier,
    pub reason: String,
    pub candidates: Vec<TieredCandidate>,
}

/// Complete execution result returned by [`HybridRouter::execute_and_record`].
#[derive(Debug, Clone)]
pub struct RoutedExecutionResult {
    pub response: ChatResponse,
    pub decision: RoutingDecisionRecord,
    pub proposed_tier: RoutingTier,
    pub failed_attempts: Vec<FallbackAttempt>,
    pub retries_performed: u8,
}

/// Hybrid KB-aware, VRAM-aware, privacy-gated LLM proxy router (`REQ-009`, `ADR-004`).
#[derive(Debug, Clone)]
pub struct HybridRouter {
    policy: RoutingPolicy,
    pool: RouterPool,
    executor: FallbackExecutor,
    active_local_tier: Arc<Mutex<Option<RoutingTier>>>,
}

impl HybridRouter {
    /// Constructs a [`HybridRouter`] from [`Config`] with an optional `PrivacyMode` override.
    pub fn from_config(
        config: &Config,
        privacy_override: Option<PrivacyMode>,
    ) -> std::result::Result<Self, ProxyError> {
        let policy = RoutingPolicy::from_config(config, privacy_override);
        let pool = RouterPool::from_config(config)?;
        Ok(Self::new(policy, pool, FallbackExecutor::new()))
    }

    /// Constructs a [`HybridRouter`] with explicit policy, candidate pool, and executor.
    pub fn new(policy: RoutingPolicy, pool: RouterPool, executor: FallbackExecutor) -> Self {
        Self {
            policy,
            pool,
            executor,
            active_local_tier: Arc::new(Mutex::new(None)),
        }
    }

    pub fn policy(&self) -> &RoutingPolicy {
        &self.policy
    }

    pub fn pool(&self) -> &RouterPool {
        &self.pool
    }

    pub fn executor(&self) -> &FallbackExecutor {
        &self.executor
    }

    /// Returns the local tier currently tracked as resident in GPU VRAM for anti-thrashing.
    pub fn active_local_tier(&self) -> Option<RoutingTier> {
        *self
            .active_local_tier
            .lock()
            .expect("active_local_tier mutex poisoned")
    }

    /// Explicitly sets or clears the tracked GPU VRAM tier affinity.
    pub fn set_active_local_tier(&self, tier: Option<RoutingTier>) {
        *self
            .active_local_tier
            .lock()
            .expect("active_local_tier mutex poisoned") = tier;
    }

    /// Deterministically evaluates the 4-rule routing policy (`ADR-004`, `REQ-009`) and builds
    /// the ordered fallback chain for `input`.
    pub fn plan_route(&self, input: &RouteInput) -> RoutingPlan {
        let resident_tier = input
            .active_local_tier
            .or_else(|| self.active_local_tier());

        // Rule 0: Explicit `--provider` override.
        if let Some(explicit_name) = input
            .explicit_provider
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            return self.plan_explicit_provider(explicit_name, input);
        }

        let within_local_context =
            input.estimated_prompt_tokens <= self.policy.local_context_token_limit;
        let high_kb_hit = input.kb_top_similarity >= self.policy.kb_similarity_threshold;

        // Rule 1: VRAM Tier Affinity during auto-repair (`ADR-004` anti-thrashing).
        // If `LocalStrong` is already resident in GPU VRAM for the active phase, keep it
        // instead of swapping to `3B` and evicting `7B` from a 6 GB VRAM budget.
        if input.task_kind == TaskKind::AutoRepair
            && resident_tier == Some(RoutingTier::LocalStrong)
            && within_local_context
        {
            let candidates = self.build_local_chain(
                RoutingTier::LocalStrong,
                input.explicit_model.as_deref(),
            );
            return RoutingPlan {
                proposed_tier: RoutingTier::LocalStrong,
                reason: "VRAM affinity: keeping LocalStrong resident during auto-repair (ADR-004 anti-thrashing)".to_string(),
                candidates,
            };
        }

        // Rule 2: High KB similarity hit (>= threshold) OR lightweight/mechanical task -> `LocalFast`.
        if high_kb_hit && within_local_context {
            let candidates =
                self.build_local_chain(RoutingTier::LocalFast, input.explicit_model.as_deref());
            return RoutingPlan {
                proposed_tier: RoutingTier::LocalFast,
                reason: format!(
                    "high Vector KB hit (similarity {:.2} >= {:.2}) -> LocalFast",
                    input.kb_top_similarity, self.policy.kb_similarity_threshold
                ),
                candidates,
            };
        }

        if matches!(
            input.task_kind,
            TaskKind::Clarification | TaskKind::Summary | TaskKind::AutoRepair
        ) && within_local_context
        {
            let candidates =
                self.build_local_chain(RoutingTier::LocalFast, input.explicit_model.as_deref());
            return RoutingPlan {
                proposed_tier: RoutingTier::LocalFast,
                reason: format!(
                    "lightweight/mechanical task ({}) within local limit ({} <= {} tokens) -> LocalFast",
                    input.task_kind,
                    input.estimated_prompt_tokens,
                    self.policy.local_context_token_limit
                ),
                candidates,
            };
        }

        // Rule 3: Context overflow (> local_context_token_limit) or explicit high complexity with low KB hit.
        let needs_cloud_escalation =
            !within_local_context || (input.force_complex && !high_kb_hit);

        if needs_cloud_escalation {
            let trigger = if !within_local_context {
                format!(
                    "context exceeds local limit ({} > {} tokens)",
                    input.estimated_prompt_tokens, self.policy.local_context_token_limit
                )
            } else {
                format!(
                    "complex phase ({}) with low KB similarity ({:.2} < {:.2})",
                    input.phase, input.kb_top_similarity, self.policy.kb_similarity_threshold
                )
            };

            if self.policy.privacy_mode == PrivacyMode::LocalOnly {
                let candidates = self.build_local_chain(
                    RoutingTier::LocalStrong,
                    input.explicit_model.as_deref(),
                );
                return RoutingPlan {
                    proposed_tier: RoutingTier::LocalStrong,
                    reason: format!(
                        "{trigger}, but `local_only` policy blocks BYOK -> forced LocalStrong"
                    ),
                    candidates,
                };
            }

            if self.pool.cloud_byok.is_empty() {
                let candidates = self.build_local_chain(
                    RoutingTier::LocalStrong,
                    input.explicit_model.as_deref(),
                );
                return RoutingPlan {
                    proposed_tier: RoutingTier::LocalStrong,
                    reason: format!(
                        "{trigger}, no enabled BYOK providers -> LocalStrong"
                    ),
                    candidates,
                };
            }

            let mut candidates = Vec::new();
            for c in &self.pool.cloud_byok {
                candidates.push(TieredCandidate {
                    tier: RoutingTier::CloudByok,
                    candidate: apply_model_override(c, input.explicit_model.as_deref()),
                });
            }
            for c in &self.pool.local_strong {
                candidates.push(TieredCandidate {
                    tier: RoutingTier::LocalStrong,
                    candidate: c.clone(),
                });
            }

            return RoutingPlan {
                proposed_tier: RoutingTier::CloudByok,
                reason: format!("{trigger} -> proposed CloudByok (subject to Cost & Privacy Gate)"),
                candidates,
            };
        }

        // Rule 4: Default Local-First workhorse (`LocalStrong`).
        let candidates =
            self.build_local_chain(RoutingTier::LocalStrong, input.explicit_model.as_deref());
        RoutingPlan {
            proposed_tier: RoutingTier::LocalStrong,
            reason: format!(
                "default Local-First policy for phase `{}` ({} tokens, KB {:.2}) -> LocalStrong",
                input.phase, input.estimated_prompt_tokens, input.kb_top_similarity
            ),
            candidates,
        }
    }

    fn plan_explicit_provider(&self, explicit_name: &str, input: &RouteInput) -> RoutingPlan {
        // Explicit local provider (`ollama` or `lm_studio`): choose fast vs strong pool based on task/KB.
        if explicit_name.eq_ignore_ascii_case("ollama")
            || explicit_name.eq_ignore_ascii_case("lm_studio")
        {
            let prefer_fast = matches!(input.task_kind, TaskKind::Clarification | TaskKind::Summary)
                || (input.kb_top_similarity >= self.policy.kb_similarity_threshold
                    && input.explicit_model.is_none());
            let (tier, pool_slice) = if prefer_fast {
                (RoutingTier::LocalFast, &self.pool.local_fast)
            } else {
                (RoutingTier::LocalStrong, &self.pool.local_strong)
            };

            let mut candidates = Vec::new();
            if let Some(matched) = pool_slice
                .iter()
                .find(|c| c.name().eq_ignore_ascii_case(explicit_name))
            {
                candidates.push(TieredCandidate {
                    tier,
                    candidate: apply_model_override(matched, input.explicit_model.as_deref()),
                });
            }
            // Append remaining local fallbacks in the same tier.
            for other in pool_slice {
                if !other.name().eq_ignore_ascii_case(explicit_name) {
                    candidates.push(TieredCandidate {
                        tier,
                        candidate: other.clone(),
                    });
                }
            }
            return RoutingPlan {
                proposed_tier: tier,
                reason: format!("explicit selection `--provider {explicit_name}` -> {tier}"),
                candidates,
            };
        }

        // Explicit named provider (typically BYOK).
        let mut candidates = Vec::new();
        if let Some((tier, matched)) = self.pool.find_by_name(explicit_name) {
            candidates.push(TieredCandidate {
                tier,
                candidate: apply_model_override(&matched, input.explicit_model.as_deref()),
            });

            // Only attach LocalStrong degradation when NOT explicitly blocked by LocalOnly
            // (so `--provider gemini --local-only` surfaces `PrivacyBlocked` clearly).
            if tier == RoutingTier::CloudByok && self.policy.privacy_mode != PrivacyMode::LocalOnly {
                for local in &self.pool.local_strong {
                    candidates.push(TieredCandidate {
                        tier: RoutingTier::LocalStrong,
                        candidate: local.clone(),
                    });
                }
            }

            return RoutingPlan {
                proposed_tier: tier,
                reason: format!("explicit selection `--provider {explicit_name}`"),
                candidates,
            };
        }

        RoutingPlan {
            proposed_tier: RoutingTier::CloudByok,
            reason: format!("unknown explicit provider `{explicit_name}`"),
            candidates,
        }
    }

    fn build_local_chain(
        &self,
        primary_tier: RoutingTier,
        model_override: Option<&str>,
    ) -> Vec<TieredCandidate> {
        let mut candidates = Vec::new();

        match primary_tier {
            RoutingTier::LocalFast => {
                for c in &self.pool.local_fast {
                    candidates.push(TieredCandidate {
                        tier: RoutingTier::LocalFast,
                        candidate: apply_model_override(c, model_override),
                    });
                }
                for c in &self.pool.local_strong {
                    candidates.push(TieredCandidate {
                        tier: RoutingTier::LocalStrong,
                        candidate: c.clone(),
                    });
                }
            }
            RoutingTier::LocalStrong | RoutingTier::CloudByok => {
                for c in &self.pool.local_strong {
                    candidates.push(TieredCandidate {
                        tier: RoutingTier::LocalStrong,
                        candidate: apply_model_override(c, model_override),
                    });
                }
            }
        }

        // Per `01-spec.md` §3: if Ollama is unreachable and policy allows BYOK, allow Cost-Gated fallback.
        // Strictly ZERO cloud candidates when `privacy_mode == LocalOnly` (`NFR-003`).
        if self.policy.privacy_mode != PrivacyMode::LocalOnly {
            for c in &self.pool.cloud_byok {
                candidates.push(TieredCandidate {
                    tier: RoutingTier::CloudByok,
                    candidate: c.clone(),
                });
            }
        }

        candidates
    }

    /// Plans, executes (through `CostPrivacyGuard` + `CircuitBreakerRegistry` + fallback), updates
    /// VRAM affinity, and persists the resulting [`RoutingDecisionRecord`] in `.okspec/state.db`.
    pub async fn execute_and_record<F>(
        &self,
        base_req: &ChatRequest,
        input: &RouteInput,
        store: Option<&StateStore>,
        run_id: Option<&str>,
        approve_cloud: F,
    ) -> Result<RoutedExecutionResult>
    where
        F: FnMut(&CloudApprovalPrompt) -> bool,
    {
        let plan = self.plan_route(input);
        if plan.candidates.is_empty() {
            return Err(ProxyError::NoAvailableProvider {
                reason: format!(
                    "No providers available for routing decision `{}` ({})",
                    plan.proposed_tier, plan.reason
                ),
            }
            .into());
        }

        let spent_this_month_usd = match store {
            Some(s) => s.current_month_cloud_spend_usd()?,
            None => 0.0,
        };

        let guard_ctx = GuardContext {
            privacy_mode: self.policy.privacy_mode,
            monthly_budget_usd: self.policy.monthly_budget_usd,
            spent_this_month_usd,
            escalation_reason: plan.reason.clone(),
            estimated_prompt_tokens: input.estimated_prompt_tokens as u64,
            estimated_completion_tokens: input.estimated_completion_tokens as u64,
        };

        let raw_candidates: Vec<ProviderCandidate> =
            plan.candidates.iter().map(|tc| tc.candidate.clone()).collect();

        let exec = self
            .executor
            .execute_with_approval(&raw_candidates, base_req, &guard_ctx, approve_cloud)
            .await?;

        // Identify the exact tier that served the winning response.
        let winning_index = exec.failed_attempts.len();
        let executed_tier = plan
            .candidates
            .get(winning_index)
            .map(|tc| tc.tier)
            .unwrap_or(plan.proposed_tier);

        if executed_tier.is_local() {
            self.set_active_local_tier(Some(executed_tier));
        }

        let effective_reason = if executed_tier != plan.proposed_tier {
            let via = exec
                .fallback_from
                .as_deref()
                .map(|p| format!(" desde `{p}`"))
                .unwrap_or_default();
            let guard_note = exec
                .failed_attempts
                .first()
                .map(|a| format!(" ({})", a.error))
                .unwrap_or_default();
            format!(
                "{}; degraded to `{executed_tier}`{via}{guard_note}",
                plan.reason
            )
        } else if let Some(ref failed) = exec.fallback_from {
            format!("{}; fallback ejecutado desde `{failed}`", plan.reason)
        } else {
            plan.reason.clone()
        };

        let record = RoutingDecisionRecord {
            id: Uuid::new_v4().to_string(),
            run_id: run_id.unwrap_or("ephemeral").to_string(),
            phase: input.phase.clone(),
            tier: executed_tier,
            provider: exec.response.provider.clone(),
            model: exec.response.model.clone(),
            kb_top_similarity: f64::from(input.kb_top_similarity),
            prompt_tokens: exec.response.prompt_tokens,
            completion_tokens: exec.response.completion_tokens,
            estimated_cost_usd: exec.estimated_cost_usd,
            latency_ms: exec.response.latency_ms,
            reason: effective_reason,
            fallback_from: exec.fallback_from,
            created_at: Utc::now().to_rfc3339(),
        };

        if let (Some(s), Some(_)) = (store, run_id) {
            s.insert_routing_decision(&record)?;
        }

        Ok(RoutedExecutionResult {
            response: exec.response,
            decision: record,
            proposed_tier: plan.proposed_tier,
            failed_attempts: exec.failed_attempts,
            retries_performed: exec.retries_performed,
        })
    }

    /// Convenience non-interactive wrapper denying `ask_before_cloud` confirmations.
    pub async fn execute_and_record_non_interactive(
        &self,
        base_req: &ChatRequest,
        input: &RouteInput,
        store: Option<&StateStore>,
        run_id: Option<&str>,
    ) -> Result<RoutedExecutionResult> {
        self.execute_and_record(base_req, input, store, run_id, |_| false)
            .await
    }
}

fn apply_model_override(
    candidate: &ProviderCandidate,
    model_override: Option<&str>,
) -> ProviderCandidate {
    let mut cloned = candidate.clone();
    if let Some(m) = model_override.map(str::trim).filter(|s| !s.is_empty()) {
        cloned.model = m.to_string();
    }
    cloned
}

// =============================================================================
// Telemetry & Cost Savings Aggregation (`REQ-009`, `okspec metrics`, M3 `/api/metrics`)
// =============================================================================

/// Cloud reference pricing used to compute estimated savings vs running 100% on cloud APIs.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct CloudCostBaseline {
    pub input_cost_per_1m_usd: f64,
    pub output_cost_per_1m_usd: f64,
}

impl Default for CloudCostBaseline {
    fn default() -> Self {
        Self {
            input_cost_per_1m_usd: DEFAULT_BASELINE_INPUT_COST_PER_1M_USD,
            output_cost_per_1m_usd: DEFAULT_BASELINE_OUTPUT_COST_PER_1M_USD,
        }
    }
}

impl CloudCostBaseline {
    /// Derives a reference cloud baseline from enabled BYOK config (preferring `anthropic` /
    /// `openrouter`, falling back to the standard `$3.00 / $15.00` per 1M tokens).
    pub fn from_config(config: &Config) -> Self {
        for preferred in ["anthropic", "openrouter", "gemini"] {
            if let Some(cfg) = config.byok.get(preferred)
                && cfg.enabled
            {
                return Self {
                    input_cost_per_1m_usd: cfg
                        .input_cost_per_1m_usd
                        .unwrap_or(DEFAULT_BASELINE_INPUT_COST_PER_1M_USD),
                    output_cost_per_1m_usd: cfg
                        .output_cost_per_1m_usd
                        .unwrap_or(DEFAULT_BASELINE_OUTPUT_COST_PER_1M_USD),
                };
            }
        }
        Self::default()
    }
}

/// Aggregated proxy telemetry rendered by `okspec metrics` and M3 `/api/metrics` (`REQ-009`, `REQ-010`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProxyMetricsSummary {
    pub total_calls: usize,
    pub local_fast_calls: usize,
    pub local_strong_calls: usize,
    pub cloud_byok_calls: usize,
    pub local_calls: usize,
    pub local_percentage: f64,
    pub byok_percentage: f64,
    pub kb_similarity_threshold: f32,
    pub kb_hit_count: usize,
    pub kb_hit_rate_pct: f64,
    pub fallback_count: usize,
    pub local_fast_avg_latency_ms: Option<f64>,
    pub local_strong_avg_latency_ms: Option<f64>,
    pub cloud_byok_avg_latency_ms: Option<f64>,
    pub total_prompt_tokens: u64,
    pub total_completion_tokens: u64,
    pub actual_byok_cost_usd: f64,
    pub baseline_all_cloud_cost_usd: f64,
    pub estimated_savings_usd: f64,
    pub estimated_savings_pct: f64,
    pub monthly_spent_usd: f64,
    pub monthly_budget_usd: f64,
    pub baseline_input_cost_per_1m_usd: f64,
    pub baseline_output_cost_per_1m_usd: f64,
}

/// Computes an auditable [`ProxyMetricsSummary`] from persisted `routing_decisions` rows.
pub fn compute_metrics_summary(
    decisions: &[RoutingDecisionRecord],
    kb_similarity_threshold: f32,
    monthly_spent_usd: f64,
    monthly_budget_usd: f64,
    baseline: CloudCostBaseline,
) -> ProxyMetricsSummary {
    let total_calls = decisions.len();
    let mut local_fast_calls = 0usize;
    let mut local_strong_calls = 0usize;
    let mut cloud_byok_calls = 0usize;

    let mut local_fast_latency_sum = 0u128;
    let mut local_strong_latency_sum = 0u128;
    let mut cloud_byok_latency_sum = 0u128;

    let mut kb_hit_count = 0usize;
    let mut fallback_count = 0usize;
    let mut total_prompt_tokens = 0u64;
    let mut total_completion_tokens = 0u64;
    let mut actual_byok_cost_usd = 0.0f64;

    let threshold_f64 = f64::from(kb_similarity_threshold);

    for d in decisions {
        match d.tier {
            RoutingTier::LocalFast => {
                local_fast_calls += 1;
                local_fast_latency_sum += u128::from(d.latency_ms);
            }
            RoutingTier::LocalStrong => {
                local_strong_calls += 1;
                local_strong_latency_sum += u128::from(d.latency_ms);
            }
            RoutingTier::CloudByok => {
                cloud_byok_calls += 1;
                cloud_byok_latency_sum += u128::from(d.latency_ms);
            }
        }

        if d.kb_top_similarity >= threshold_f64 {
            kb_hit_count += 1;
        }
        if d.fallback_from.is_some() {
            fallback_count += 1;
        }

        total_prompt_tokens = total_prompt_tokens.saturating_add(d.prompt_tokens);
        total_completion_tokens = total_completion_tokens.saturating_add(d.completion_tokens);
        actual_byok_cost_usd += d.estimated_cost_usd.max(0.0);
    }

    let local_calls = local_fast_calls + local_strong_calls;
    let (local_percentage, byok_percentage, kb_hit_rate_pct) = if total_calls > 0 {
        let total_f = total_calls as f64;
        (
            (local_calls as f64 / total_f) * 100.0,
            (cloud_byok_calls as f64 / total_f) * 100.0,
            (kb_hit_count as f64 / total_f) * 100.0,
        )
    } else {
        (0.0, 0.0, 0.0)
    };

    let baseline_all_cloud_cost_usd = CostPrivacyGuard::estimate_cost_usd(
        total_prompt_tokens,
        total_completion_tokens,
        baseline.input_cost_per_1m_usd,
        baseline.output_cost_per_1m_usd,
    );
    let estimated_savings_usd = (baseline_all_cloud_cost_usd - actual_byok_cost_usd).max(0.0);
    let estimated_savings_pct = if baseline_all_cloud_cost_usd > 0.0 {
        (estimated_savings_usd / baseline_all_cloud_cost_usd) * 100.0
    } else {
        0.0
    };

    ProxyMetricsSummary {
        total_calls,
        local_fast_calls,
        local_strong_calls,
        cloud_byok_calls,
        local_calls,
        local_percentage,
        byok_percentage,
        kb_similarity_threshold,
        kb_hit_count,
        kb_hit_rate_pct,
        fallback_count,
        local_fast_avg_latency_ms: avg_ms(local_fast_latency_sum, local_fast_calls),
        local_strong_avg_latency_ms: avg_ms(local_strong_latency_sum, local_strong_calls),
        cloud_byok_avg_latency_ms: avg_ms(cloud_byok_latency_sum, cloud_byok_calls),
        total_prompt_tokens,
        total_completion_tokens,
        actual_byok_cost_usd,
        baseline_all_cloud_cost_usd,
        estimated_savings_usd,
        estimated_savings_pct,
        monthly_spent_usd,
        monthly_budget_usd,
        baseline_input_cost_per_1m_usd: baseline.input_cost_per_1m_usd,
        baseline_output_cost_per_1m_usd: baseline.output_cost_per_1m_usd,
    }
}

/// Loads telemetry directly from a [`StateStore`] and computes [`ProxyMetricsSummary`].
pub fn load_metrics_summary(
    store: &StateStore,
    config: &Config,
    run_id: Option<&str>,
) -> std::result::Result<ProxyMetricsSummary, OkspecError> {
    let decisions = store.list_routing_decisions(run_id)?;
    let monthly_spent = store.current_month_cloud_spend_usd()?;
    let baseline = CloudCostBaseline::from_config(config);
    Ok(compute_metrics_summary(
        &decisions,
        config.defaults.kb_similarity_threshold,
        monthly_spent,
        config.defaults.monthly_budget_usd,
        baseline,
    ))
}

fn avg_ms(sum: u128, count: usize) -> Option<f64> {
    if count == 0 {
        None
    } else {
        Some(sum as f64 / count as f64)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::proxy::providers::MockClient;

    fn test_pool() -> RouterPool {
        let fast = ProviderCandidate::local(
            ProviderClient::Mock(MockClient::from_texts("ollama", ["fast"]).with_is_local(true)),
            "qwen2.5:3b",
            Some("5m".to_string()),
        );
        let strong = ProviderCandidate::local(
            ProviderClient::Mock(MockClient::from_texts("ollama", ["strong"]).with_is_local(true)),
            "qwen2.5:7b",
            Some("5m".to_string()),
        );
        let cloud = ProviderCandidate::byok(
            ProviderClient::Mock(MockClient::from_texts("gemini", ["cloud"]).with_is_local(false)),
            "gemini-2.5-pro",
            1.25,
            10.0,
        );
        RouterPool::new(vec![fast], vec![strong], vec![cloud])
    }

    #[test]
    fn router_token_estimator_applies_3_8_chars_ratio_with_15_pct_margin() {
        assert_eq!(estimate_tokens(""), 0);
        // 380 chars / 3.8 = 100 * 1.15 = 115
        let sample = "a".repeat(380);
        assert_eq!(estimate_tokens(&sample), 115);

        let msgs = vec![ChatMessage::system(&sample), ChatMessage::user(&sample)];
        assert_eq!(estimate_messages_tokens(&msgs), (115 + 4) * 2);
    }

    #[test]
    fn router_plan_respects_kb_threshold_vram_affinity_and_local_only() {
        let router = HybridRouter::new(
            RoutingPolicy::default(),
            test_pool(),
            FallbackExecutor::new(),
        );

        // 1) High KB similarity (>= 0.78) -> LocalFast
        let mut high_kb = RouteInput::new("g2_arch", TaskKind::DraftGeneration, 2_000);
        high_kb.kb_top_similarity = 0.82;
        let plan_kb = router.plan_route(&high_kb);
        assert_eq!(plan_kb.proposed_tier, RoutingTier::LocalFast);
        assert_eq!(plan_kb.candidates[0].candidate.model, "qwen2.5:3b");

        // 2) AutoRepair with LocalStrong resident in VRAM -> keeps LocalStrong (anti-thrashing)
        router.set_active_local_tier(Some(RoutingTier::LocalStrong));
        let repair_affinity = RouteInput::new("g1_spec", TaskKind::AutoRepair, 1_500);
        let plan_affinity = router.plan_route(&repair_affinity);
        assert_eq!(plan_affinity.proposed_tier, RoutingTier::LocalStrong);
        assert!(plan_affinity.reason.contains("VRAM affinity"));

        // 3) Standalone AutoRepair without LocalStrong resident -> LocalFast
        router.set_active_local_tier(None);
        let repair_fresh = RouteInput::new("g1_spec", TaskKind::AutoRepair, 1_500);
        let plan_fresh = router.plan_route(&repair_fresh);
        assert_eq!(plan_fresh.proposed_tier, RoutingTier::LocalFast);

        // 4) Context > 8000 tokens with AskBeforeCloud -> proposes CloudByok with LocalStrong fallback
        let big_ctx = RouteInput::new("g2_arch", TaskKind::DraftGeneration, 9_500);
        let plan_cloud = router.plan_route(&big_ctx);
        assert_eq!(plan_cloud.proposed_tier, RoutingTier::CloudByok);
        assert_eq!(plan_cloud.candidates[0].tier, RoutingTier::CloudByok);
        assert_eq!(plan_cloud.candidates[1].tier, RoutingTier::LocalStrong);

        // 5) Same context under LocalOnly -> strictly LocalStrong with ZERO cloud candidates
        let local_only_router = HybridRouter::new(
            RoutingPolicy {
                privacy_mode: PrivacyMode::LocalOnly,
                ..RoutingPolicy::default()
            },
            test_pool(),
            FallbackExecutor::new(),
        );
        let plan_local_only = local_only_router.plan_route(&big_ctx);
        assert_eq!(plan_local_only.proposed_tier, RoutingTier::LocalStrong);
        assert!(plan_local_only.candidates.iter().all(|c| c.tier.is_local()));
    }
}
