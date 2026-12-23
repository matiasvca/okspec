//! SDD generation workflow and bounded Spec Linter auto-repair loop (`<= 2` retries)
//! (`REQ-003`, `REQ-005`, `ADR-001`).

use crate::domain::artifact::{
    ArtifactDocument, ArtifactFrontmatter, ArtifactId, IdPrefix, extract_unique_ids,
};
use crate::domain::prompts::{
    PromptContext, build_g0_clarification_prompt, build_phase_prompt, build_repair_prompt,
    normalize_llm_artifact, parse_clarification_questions,
};
use crate::domain::state_machine::StateMachine;
use crate::error::{OkspecError, Result};
use crate::kb::{
    DEFAULT_RAG_MIN_SIMILARITY, EmbedderClient, KbSearchFilter, KbStore, RagQueryResult,
    retrieve_rag_context,
};
use crate::linter::{LintReport, SpecLinter, UpstreamContext};
use crate::proxy::guard::CloudApprovalPrompt;
use crate::proxy::providers::{ChatRequest, ProviderClient};
use crate::proxy::router::{HybridRouter, RouteInput, TaskKind, estimate_messages_tokens};
use crate::storage::{GateRecord, GateStatus, Phase, ProjectMode, RoutingTier};
use std::fs;
use std::path::{Path, PathBuf};

/// Default upper bound for automatic Spec Linter repair attempts (`REQ-005`).
pub const DEFAULT_MAX_REPAIR_RETRIES: u8 = 2;

/// Options controlling a single `okspec next` generation / refinement / refresh cycle.
#[derive(Debug, Clone)]
pub struct GenerateOptions {
    pub phase: Phase,
    pub model: String,
    pub keep_alive: Option<String>,
    pub feedback: Option<String>,
    pub refresh: bool,
    pub max_repair_retries: u8,
    pub repo_summary: Option<String>,
    pub clarification_qa: Vec<(String, String)>,
    pub rag_context: Option<String>,
    /// Highest vector KB similarity retrieved for this phase (passed to Proxy Router in M2).
    pub kb_top_similarity: f32,
    /// Number of vector KB chunks injected into the prompt.
    pub kb_hits_used: usize,
}

impl GenerateOptions {
    /// Creates sensible default options targeting `phase` with `model` and `<= 2` repair retries.
    pub fn new(phase: Phase, model: impl Into<String>) -> Self {
        Self {
            phase,
            model: model.into(),
            keep_alive: None,
            feedback: None,
            refresh: false,
            max_repair_retries: DEFAULT_MAX_REPAIR_RETRIES,
            repo_summary: None,
            clarification_qa: Vec::new(),
            rag_context: None,
            kb_top_similarity: 0.0,
            kb_hits_used: 0,
        }
    }

    /// Attaches a [`RagQueryResult`] to these generation options, injecting formatted snippets
    /// and forwarding `kb_top_similarity` to downstream proxy telemetry.
    pub fn apply_rag(&mut self, rag: &RagQueryResult) {
        self.rag_context = rag.formatted_context.clone();
        self.kb_top_similarity = rag.top_similarity;
        self.kb_hits_used = if rag.formatted_context.is_some() {
            rag.matches
                .iter()
                .filter(|m| m.similarity >= DEFAULT_RAG_MIN_SIMILARITY)
                .count()
        } else {
            0
        };
    }
}

/// Complete telemetry and verification outcome of [`WorkflowEngine::generate_phase`].
#[derive(Debug, Clone)]
pub struct GenerationOutcome {
    pub phase: Phase,
    pub artifact_path: PathBuf,
    pub gate: GateRecord,
    pub lint_report: LintReport,
    /// Number of auto-repair retries executed (`0..=max_repair_retries`).
    pub repair_attempts: u8,
    /// Total LLM calls made (`1 + repair_attempts`).
    pub calls_made: u8,
    pub total_prompt_tokens: u64,
    pub total_completion_tokens: u64,
    pub total_latency_ms: u64,
    pub provider: String,
    pub model: String,
    /// Top cosine similarity retrieved from the vector KB prior to generation (`REQ-008`).
    pub kb_top_similarity: f32,
    /// Count of KB chunks injected into the generation prompt.
    pub kb_hits_used: usize,
    /// Final execution tier selected by the Hybrid Proxy Router (`REQ-009`), if routed.
    pub routing_tier: Option<RoutingTier>,
    /// Cumulative BYOK USD cost estimated across generation + auto-repair calls.
    pub total_estimated_cost_usd: f64,
    /// Number of `routing_decisions` telemetry rows persisted to `.okspec/state.db`.
    pub routing_decisions_recorded: usize,
    /// Original provider name if a fallback occurred on any call during this phase.
    pub fallback_from: Option<String>,
}

/// Inputs for [`WorkflowEngine::generate_g0_questions_routed`].
#[derive(Debug, Clone, Default)]
pub struct G0ClarifyRequest<'a> {
    pub initial_idea: &'a str,
    pub repo_summary: Option<&'a str>,
    pub keep_alive: Option<String>,
    pub explicit_provider: Option<&'a str>,
    pub explicit_model: Option<&'a str>,
}

/// Core SDD generation and bounded auto-repair orchestrator (decoupled from CLI/UI/MCP, `ADR-001`).
pub struct WorkflowEngine;

impl WorkflowEngine {
    /// Queries `kb` for Top-K relevant patterns/ADRs using the project's upstream context,
    /// repo summary, and optional user hint (`REQ-008`, `TASK-012`).
    pub async fn query_kb_for_phase(
        sm: &StateMachine,
        kb: &KbStore,
        embedder: &EmbedderClient,
        phase: Phase,
        hint: Option<&str>,
        repo_summary: Option<&str>,
        top_k: usize,
    ) -> Result<RagQueryResult> {
        let mut query_parts = Vec::new();

        if let Some(h) = hint.map(str::trim).filter(|s| !s.is_empty()) {
            query_parts.push(h.to_string());
        }

        if let Some(repo) = repo_summary.map(str::trim).filter(|s| !s.is_empty()) {
            let preview: String = repo.chars().take(1_200).collect();
            query_parts.push(preview);
        }

        let (_, upstream_artifacts, _) = collect_upstream_context(sm, phase)?;
        for (_, content) in upstream_artifacts {
            let preview: String = content.chars().take(1_200).collect();
            query_parts.push(preview);
        }

        if query_parts.is_empty() {
            query_parts.push(format!("{} {phase}", sm.lockfile().project));
        }

        let query_text = query_parts.join("\n\n");
        retrieve_rag_context(
            kb,
            embedder,
            &query_text,
            top_k,
            DEFAULT_RAG_MIN_SIMILARITY,
            &KbSearchFilter::default(),
        )
        .await
    }

    /// Requests 3–5 concise G0 clarification questions from `provider` (`REQ-003`).
    pub async fn generate_g0_questions(
        provider: &ProviderClient,
        model: impl Into<String>,
        keep_alive: Option<String>,
        project_name: &str,
        initial_idea: &str,
        mode: ProjectMode,
        repo_summary: Option<&str>,
    ) -> Result<Vec<String>> {
        let messages =
            build_g0_clarification_prompt(project_name, initial_idea, mode, repo_summary);
        let mut req = ChatRequest::new(model, messages);
        req.keep_alive = keep_alive;
        req.temperature = Some(0.3);

        let resp = provider.complete(&req).await?;
        Ok(parse_clarification_questions(&resp.content))
    }

    /// Routed variant of [`Self::generate_g0_questions`] using [`HybridRouter`] (`TaskKind::Clarification`)
    /// and persisting telemetry into `.okspec/state.db` (`REQ-003`, `REQ-009`).
    pub async fn generate_g0_questions_routed<F>(
        sm: &StateMachine,
        router: &HybridRouter,
        clarify: &G0ClarifyRequest<'_>,
        approve_cloud: F,
    ) -> Result<Vec<String>>
    where
        F: FnMut(&CloudApprovalPrompt) -> bool,
    {
        let messages = build_g0_clarification_prompt(
            &sm.lockfile().project,
            clarify.initial_idea,
            sm.mode(),
            clarify.repo_summary,
        );
        let prompt_tokens_est = estimate_messages_tokens(&messages);
        let mut req = ChatRequest::new("", messages);
        req.keep_alive = clarify.keep_alive.clone();
        req.temperature = Some(0.3);

        let mut input = RouteInput::new("g0_clarify", TaskKind::Clarification, prompt_tokens_est);
        input.explicit_provider = clarify.explicit_provider.map(str::to_string);
        input.explicit_model = clarify.explicit_model.map(str::to_string);

        let result = router
            .execute_and_record(&req, &input, Some(sm.store()), Some(sm.run_id()), approve_cloud)
            .await?;
        Ok(parse_clarification_questions(&result.response.content))
    }

    /// Generates (or refines/refreshes) the artifact for `opts.phase`, validates it with the
    /// deterministic Spec Linter, and runs up to `opts.max_repair_retries` (default `2`)
    /// targeted auto-repair retries before transitioning the gate to `ReadyForGate`.
    ///
    /// - If linting passes (on attempt 0 or after `<= max_repair_retries` repairs), the gate
    ///   transitions to `ReadyForGate` with `lint_passed = true` (ready for `approve_gate`).
    /// - If errors persist after exhausting all retries, the draft is still saved to disk and
    ///   moved to `ReadyForGate` with `lint_passed = false`, strictly blocking `approve_gate`
    ///   until corrected (`REQ-005`).
    pub async fn generate_phase(
        sm: &mut StateMachine,
        provider: &ProviderClient,
        opts: &GenerateOptions,
    ) -> Result<GenerationOutcome> {
        // 1. Validate state transition into Draft (enforces upstream approvals & Stale rules).
        if opts.refresh {
            sm.refresh_stale(opts.phase)?;
        } else {
            sm.begin_draft(opts.phase)?;
        }

        // 2. Gather upstream approved artifacts, UpstreamContext for linter, and immediate upstream hash.
        let (upstream_ctx, upstream_artifacts, upstream_hash) =
            collect_upstream_context(sm, opts.phase)?;

        let rel_path = opts.phase.artifact_rel_path();
        let artifact_path = sm.project_root().join(rel_path);

        let existing_draft = if (opts.feedback.is_some() || opts.refresh) && artifact_path.exists()
        {
            Some(
                fs::read_to_string(&artifact_path)
                    .map_err(|err| OkspecError::io_with_path(&artifact_path, err))?,
            )
        } else {
            None
        };

        let prompt_ctx = PromptContext {
            project_name: sm.lockfile().project.clone(),
            phase: opts.phase,
            profile: sm.profile(),
            mode: sm.mode(),
            upstream_hash,
            repo_summary: opts.repo_summary.clone(),
            upstream_artifacts,
            clarification_qa: opts.clarification_qa.clone(),
            existing_draft,
            feedback: opts.feedback.clone(),
            is_refresh: opts.refresh,
            rag_context: opts.rag_context.clone(),
        };

        // 3. Initial generation call (attempt 0) with bounded output tokens & low temperature
        // so small local models (e.g. `qwen2.5:3b`) stay focused and never enter runaway loops.
        let mut req = ChatRequest::new(opts.model.clone(), build_phase_prompt(&prompt_ctx));
        req.keep_alive = opts.keep_alive.clone();
        req.temperature = Some(0.2);
        req.max_tokens = Some(2_048);

        let initial_resp = provider.complete(&req).await?;
        let mut total_prompt_tokens = initial_resp.prompt_tokens;
        let mut total_completion_tokens = initial_resp.completion_tokens;
        let mut total_latency_ms = initial_resp.latency_ms;
        let mut last_model = initial_resp.model;
        let mut last_provider = initial_resp.provider;
        let mut calls_made: u8 = 1;
        let mut repair_attempts: u8 = 0;

        let mut current_markdown = normalize_llm_artifact(opts.phase, &initial_resp.content);
        write_artifact_file(&artifact_path, &current_markdown)?;

        // 4. Deterministic Spec Linter + bounded auto-repair loop (<= max_repair_retries).
        loop {
            let token = sm.begin_linting(opts.phase)?;
            let report = SpecLinter::lint_markdown(
                &current_markdown,
                rel_path,
                Some(opts.phase),
                &upstream_ctx,
            );

            if report.is_ok() {
                if opts.phase == Phase::G2Arch {
                    materialize_adrs_from_g2(sm.project_root(), &current_markdown, &upstream_ctx)?;
                }
                let gate = sm.complete_linting(token, true)?;
                return Ok(GenerationOutcome {
                    phase: opts.phase,
                    artifact_path,
                    gate,
                    lint_report: report,
                    repair_attempts,
                    calls_made,
                    total_prompt_tokens,
                    total_completion_tokens,
                    total_latency_ms,
                    provider: last_provider,
                    model: last_model,
                    kb_top_similarity: opts.kb_top_similarity,
                    kb_hits_used: opts.kb_hits_used,
                    routing_tier: None,
                    total_estimated_cost_usd: 0.0,
                    routing_decisions_recorded: 0,
                    fallback_from: None,
                });
            }

            if repair_attempts >= opts.max_repair_retries {
                // Exhausted retries: leave draft on disk, move to ReadyForGate with lint_passed=false
                // so `approve_gate` stays blocked while the human inspects diagnostics (`REQ-005`).
                let gate = sm.complete_linting(token, false)?;
                return Ok(GenerationOutcome {
                    phase: opts.phase,
                    artifact_path,
                    gate,
                    lint_report: report,
                    repair_attempts,
                    calls_made,
                    total_prompt_tokens,
                    total_completion_tokens,
                    total_latency_ms,
                    provider: last_provider,
                    model: last_model,
                    kb_top_similarity: opts.kb_top_similarity,
                    kb_hits_used: opts.kb_hits_used,
                    routing_tier: None,
                    total_estimated_cost_usd: 0.0,
                    routing_decisions_recorded: 0,
                    fallback_from: None,
                });
            }

            // Send exact diagnostics back to the LLM for bounded auto-repair.
            sm.fail_lint_for_repair(token)?;
            repair_attempts = repair_attempts.saturating_add(1);

            let repair_messages = build_repair_prompt(
                opts.phase,
                &current_markdown,
                &report,
                repair_attempts,
                opts.max_repair_retries,
            );
            let mut repair_req = ChatRequest::new(opts.model.clone(), repair_messages);
            repair_req.keep_alive = opts.keep_alive.clone();
            repair_req.temperature = Some(0.1);
            repair_req.max_tokens = Some(2_048);

            let repair_resp = provider.complete(&repair_req).await?;
            calls_made = calls_made.saturating_add(1);
            total_prompt_tokens += repair_resp.prompt_tokens;
            total_completion_tokens += repair_resp.completion_tokens;
            total_latency_ms += repair_resp.latency_ms;
            last_model = repair_resp.model;
            last_provider = repair_resp.provider;

            current_markdown = normalize_llm_artifact(opts.phase, &repair_resp.content);
            write_artifact_file(&artifact_path, &current_markdown)?;
        }
    }

    /// Hybrid-routed variant of [`Self::generate_phase`] that delegates model selection,
    /// Cost & Privacy Gate enforcement, VRAM affinity anti-thrashing (`ADR-004`), circuit breaker,
    /// fallback, and `routing_decisions` SQLite telemetry persistence to [`HybridRouter`] (`REQ-009`).
    pub async fn generate_phase_routed<F>(
        sm: &mut StateMachine,
        router: &HybridRouter,
        opts: &GenerateOptions,
        explicit_provider: Option<&str>,
        explicit_model: Option<&str>,
        mut approve_cloud: F,
    ) -> Result<GenerationOutcome>
    where
        F: FnMut(&CloudApprovalPrompt) -> bool,
    {
        if opts.refresh {
            sm.refresh_stale(opts.phase)?;
        } else {
            sm.begin_draft(opts.phase)?;
        }

        let (upstream_ctx, upstream_artifacts, upstream_hash) =
            collect_upstream_context(sm, opts.phase)?;

        let rel_path = opts.phase.artifact_rel_path();
        let artifact_path = sm.project_root().join(rel_path);

        let existing_draft = if (opts.feedback.is_some() || opts.refresh) && artifact_path.exists()
        {
            Some(
                fs::read_to_string(&artifact_path)
                    .map_err(|err| OkspecError::io_with_path(&artifact_path, err))?,
            )
        } else {
            None
        };

        let prompt_ctx = PromptContext {
            project_name: sm.lockfile().project.clone(),
            phase: opts.phase,
            profile: sm.profile(),
            mode: sm.mode(),
            upstream_hash,
            repo_summary: opts.repo_summary.clone(),
            upstream_artifacts,
            clarification_qa: opts.clarification_qa.clone(),
            existing_draft,
            feedback: opts.feedback.clone(),
            is_refresh: opts.refresh,
            rag_context: opts.rag_context.clone(),
        };

        let initial_messages = build_phase_prompt(&prompt_ctx);
        let initial_tokens_est = estimate_messages_tokens(&initial_messages);
        let mut req = ChatRequest::new(opts.model.clone(), initial_messages);
        req.keep_alive = opts.keep_alive.clone();
        req.temperature = Some(0.2);
        req.max_tokens = Some(2_048);

        let mut route_input = RouteInput::new(
            opts.phase.as_str(),
            TaskKind::DraftGeneration,
            initial_tokens_est,
        );
        route_input.kb_top_similarity = opts.kb_top_similarity;
        route_input.explicit_provider = explicit_provider.map(str::to_string);
        route_input.explicit_model = explicit_model.map(str::to_string);

        let initial_routed = router
            .execute_and_record(
                &req,
                &route_input,
                Some(sm.store()),
                Some(sm.run_id()),
                &mut approve_cloud,
            )
            .await?;

        let mut total_prompt_tokens = initial_routed.response.prompt_tokens;
        let mut total_completion_tokens = initial_routed.response.completion_tokens;
        let mut total_latency_ms = initial_routed.response.latency_ms;
        let mut total_estimated_cost_usd = initial_routed.decision.estimated_cost_usd;
        let mut last_model = initial_routed.response.model;
        let mut last_provider = initial_routed.response.provider;
        let mut last_tier = initial_routed.decision.tier;
        let mut fallback_from = initial_routed.decision.fallback_from;
        let mut routing_decisions_recorded: usize = 1;
        let mut calls_made: u8 = 1;
        let mut repair_attempts: u8 = 0;

        let mut current_markdown = normalize_llm_artifact(opts.phase, &initial_routed.response.content);
        write_artifact_file(&artifact_path, &current_markdown)?;

        loop {
            let token = sm.begin_linting(opts.phase)?;
            let report = SpecLinter::lint_markdown(
                &current_markdown,
                rel_path,
                Some(opts.phase),
                &upstream_ctx,
            );

            if report.is_ok() {
                if opts.phase == Phase::G2Arch {
                    materialize_adrs_from_g2(sm.project_root(), &current_markdown, &upstream_ctx)?;
                }
                let gate = sm.complete_linting(token, true)?;
                return Ok(GenerationOutcome {
                    phase: opts.phase,
                    artifact_path,
                    gate,
                    lint_report: report,
                    repair_attempts,
                    calls_made,
                    total_prompt_tokens,
                    total_completion_tokens,
                    total_latency_ms,
                    provider: last_provider,
                    model: last_model,
                    kb_top_similarity: opts.kb_top_similarity,
                    kb_hits_used: opts.kb_hits_used,
                    routing_tier: Some(last_tier),
                    total_estimated_cost_usd,
                    routing_decisions_recorded,
                    fallback_from,
                });
            }

            if repair_attempts >= opts.max_repair_retries {
                let gate = sm.complete_linting(token, false)?;
                return Ok(GenerationOutcome {
                    phase: opts.phase,
                    artifact_path,
                    gate,
                    lint_report: report,
                    repair_attempts,
                    calls_made,
                    total_prompt_tokens,
                    total_completion_tokens,
                    total_latency_ms,
                    provider: last_provider,
                    model: last_model,
                    kb_top_similarity: opts.kb_top_similarity,
                    kb_hits_used: opts.kb_hits_used,
                    routing_tier: Some(last_tier),
                    total_estimated_cost_usd,
                    routing_decisions_recorded,
                    fallback_from,
                });
            }

            sm.fail_lint_for_repair(token)?;
            repair_attempts = repair_attempts.saturating_add(1);

            let repair_messages = build_repair_prompt(
                opts.phase,
                &current_markdown,
                &report,
                repair_attempts,
                opts.max_repair_retries,
            );
            let repair_tokens_est = estimate_messages_tokens(&repair_messages);
            let mut repair_req = ChatRequest::new(opts.model.clone(), repair_messages);
            repair_req.keep_alive = opts.keep_alive.clone();
            repair_req.temperature = Some(0.1);
            repair_req.max_tokens = Some(2_048);

            let mut repair_input =
                RouteInput::new(opts.phase.as_str(), TaskKind::AutoRepair, repair_tokens_est);
            repair_input.kb_top_similarity = opts.kb_top_similarity;
            repair_input.explicit_provider = explicit_provider.map(str::to_string);
            repair_input.explicit_model = explicit_model.map(str::to_string);

            let repair_routed = router
                .execute_and_record(
                    &repair_req,
                    &repair_input,
                    Some(sm.store()),
                    Some(sm.run_id()),
                    &mut approve_cloud,
                )
                .await?;

            calls_made = calls_made.saturating_add(1);
            routing_decisions_recorded = routing_decisions_recorded.saturating_add(1);
            total_prompt_tokens += repair_routed.response.prompt_tokens;
            total_completion_tokens += repair_routed.response.completion_tokens;
            total_latency_ms += repair_routed.response.latency_ms;
            total_estimated_cost_usd += repair_routed.decision.estimated_cost_usd;
            last_model = repair_routed.response.model;
            last_provider = repair_routed.response.provider;
            last_tier = repair_routed.decision.tier;
            if fallback_from.is_none() {
                fallback_from = repair_routed.decision.fallback_from;
            }

            current_markdown = normalize_llm_artifact(opts.phase, &repair_routed.response.content);
            write_artifact_file(&artifact_path, &current_markdown)?;
        }
    }

    /// Re-lints an existing draft on disk (e.g. immediately after `okspec edit` closes `$EDITOR`)
    /// and updates the gate's `ReadyForGate` / `lint_passed` status accordingly (`REQ-003`).
    pub fn relint_existing_draft(sm: &mut StateMachine, phase: Phase) -> Result<LintReport> {
        let current = sm.gate(phase)?;
        if current.status != GateStatus::Draft {
            sm.begin_draft(phase)?;
        }

        let (upstream_ctx, _, _) = collect_upstream_context(sm, phase)?;
        let rel_path = phase.artifact_rel_path();
        let artifact_path = sm.project_root().join(rel_path);
        let content = fs::read_to_string(&artifact_path)
            .map_err(|err| OkspecError::io_with_path(&artifact_path, err))?;

        let token = sm.begin_linting(phase)?;
        let report = SpecLinter::lint_markdown(&content, rel_path, Some(phase), &upstream_ctx);
        sm.complete_linting(token, report.is_ok())?;
        Ok(report)
    }
}

/// Collects upstream declared IDs, upstream Markdown contents, and the immediate upstream hash.
pub fn collect_upstream_context(
    sm: &StateMachine,
    target_phase: Phase,
) -> Result<(UpstreamContext, Vec<(String, String)>, Option<String>)> {
    let mut upstream_ctx = UpstreamContext::new(sm.profile());
    let mut artifacts = Vec::new();
    let mut immediate_hash = None;

    for &phase in Phase::for_profile(sm.profile()) {
        if phase.order_index() >= target_phase.order_index() {
            break;
        }

        if let Ok(gate) = sm.gate(phase) {
            immediate_hash = gate.approved_hash;
        }

        let rel_path = phase.artifact_rel_path();
        let full_path = sm.project_root().join(rel_path);
        if full_path.exists() {
            let content = fs::read_to_string(&full_path)
                .map_err(|err| OkspecError::io_with_path(&full_path, err))?;
            if let Ok(doc) = ArtifactDocument::parse(&content, Some(full_path.clone())) {
                upstream_ctx.register_document(&doc);
            }
            artifacts.push((rel_path.to_string(), content));
        }

        if phase == Phase::G2Arch {
            let adrs_dir = sm.project_root().join("docs").join("sdd").join("adrs");
            if adrs_dir.exists() {
                let mut adr_paths = Vec::new();
                for entry in fs::read_dir(&adrs_dir)
                    .map_err(|err| OkspecError::io_with_path(&adrs_dir, err))?
                {
                    let entry = entry.map_err(|err| OkspecError::io_with_path(&adrs_dir, err))?;
                    let p = entry.path();
                    if p.is_file()
                        && p.extension().and_then(|e| e.to_str()) == Some("md")
                        && p.file_name()
                            .and_then(|n| n.to_str())
                            .is_some_and(|n| n.starts_with("ADR-"))
                    {
                        adr_paths.push(p);
                    }
                }
                adr_paths.sort();

                for adr_path in adr_paths {
                    let adr_rel = adr_path
                        .file_name()
                        .and_then(|n| n.to_str())
                        .map(|n| format!("docs/sdd/adrs/{n}"))
                        .unwrap_or_default();
                    let adr_content = fs::read_to_string(&adr_path)
                        .map_err(|err| OkspecError::io_with_path(&adr_path, err))?;
                    if let Ok(adr_doc) = ArtifactDocument::parse(&adr_content, Some(adr_path)) {
                        upstream_ctx.register_document(&adr_doc);
                    }
                    artifacts.push((adr_rel, adr_content));
                }
            }
        }
    }

    Ok((upstream_ctx, artifacts, immediate_hash))
}

fn write_artifact_file(path: &Path, markdown: &str) -> Result<()> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent).map_err(|err| OkspecError::io_with_path(parent, err))?;
    }

    let mut content = markdown.to_string();
    if !content.ends_with('\n') {
        content.push('\n');
    }
    fs::write(path, content.as_bytes()).map_err(|err| OkspecError::io_with_path(path, err))?;
    Ok(())
}

#[derive(Debug, Clone)]
struct ParsedInlineAdr {
    id: String,
    title: String,
    lines: Vec<String>,
}

/// Extracts `ADR-NNN` decision blocks from a valid `docs/sdd/02-architecture.md` document and
/// deterministically materializes individual `docs/sdd/adrs/ADR-NNN-<slug>.md` files so
/// `okspec ok g2_arch`, `okspec trace`, `okspec export` (`AGENTS.md`), `okspec ui`, Knowledge
/// Promotion, and `okspec mcp` all work out-of-the-box without extra LLM calls.
pub fn materialize_adrs_from_g2(
    project_root: &Path,
    g2_markdown: &str,
    upstream: &UpstreamContext,
) -> Result<Vec<PathBuf>> {
    let Ok(doc) = ArtifactDocument::parse(g2_markdown, None) else {
        return Ok(Vec::new());
    };
    if doc.frontmatter.phase != Phase::G2Arch {
        return Ok(Vec::new());
    }

    let parsed_adrs = extract_inline_adrs(&doc.body);
    if parsed_adrs.is_empty() {
        return Ok(Vec::new());
    }

    let adrs_dir = project_root.join("docs").join("sdd").join("adrs");
    fs::create_dir_all(&adrs_dir).map_err(|err| OkspecError::io_with_path(&adrs_dir, err))?;

    // Fallback `derived_from` from G2 frontmatter filtered to real upstream REQ/NFR IDs.
    let fallback_derived: Vec<String> = doc
        .frontmatter
        .derived_from
        .iter()
        .filter_map(|raw| ArtifactId::parse(raw.trim()))
        .filter(|id| is_valid_upstream_req_or_nfr(id, upstream))
        .map(|id| id.raw)
        .collect();

    let mut written = Vec::new();
    for adr in parsed_adrs {
        let block_text = adr.lines.join("\n");
        let mut derived: Vec<String> = extract_unique_ids(&block_text)
            .into_iter()
            .filter(|id| is_valid_upstream_req_or_nfr(id, upstream))
            .map(|id| id.raw)
            .collect();
        if derived.is_empty() {
            derived = fallback_derived.clone();
        }

        let decision = extract_labeled_field(&adr.lines, &["decision", "decisión"]);
        let rationale = extract_labeled_field(
            &adr.lines,
            &["rationale", "justificación", "justificacion", "context"],
        );
        let inviolable_rule = extract_labeled_field(
            &adr.lines,
            &["inviolable rule", "regla inviolable", "rule", "constraint"],
        );

        let fallback_body = adr
            .lines
            .iter()
            .filter(|l| {
                let lower = l.trim().to_ascii_lowercase();
                !lower.starts_with("- **status") && !lower.starts_with("**status")
            })
            .cloned()
            .collect::<Vec<_>>()
            .join("\n");
        let decision_text = decision
            .clone()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| {
                let trimmed = fallback_body.trim();
                if trimmed.is_empty() {
                    adr.title.clone()
                } else {
                    trimmed.to_string()
                }
            });
        let rule_text = inviolable_rule
            .filter(|s| !s.is_empty())
            .or(decision)
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| adr.title.clone());

        let mut body = format!(
            "# {}: {}\n\n## Decision\n{}\n",
            adr.id, adr.title, decision_text
        );
        if let Some(rat) = rationale.filter(|s| !s.is_empty()) {
            body.push_str(&format!("\n## Rationale\n{rat}\n"));
        }
        body.push_str(&format!("\n## Inviolable Rule\n{rule_text}\n"));

        let adr_doc = ArtifactDocument {
            path: None,
            frontmatter: ArtifactFrontmatter {
                id: adr.id.clone(),
                project: doc.frontmatter.project.clone(),
                phase: Phase::G2Arch,
                profile: doc.frontmatter.profile,
                mode: doc.frontmatter.mode,
                status: GateStatus::Draft,
                derived_from: derived,
                upstream_hash: doc.frontmatter.upstream_hash.clone(),
                version: doc.frontmatter.version.or(Some(1)),
                created_at: doc.frontmatter.created_at.clone(),
                approved_at: None,
            },
            body,
            body_line_offset: 0,
            sha256: String::new(),
        };
        let rendered = adr_doc.render_markdown()?;

        let slug = slugify_adr_title(&adr.title);
        let file_name = if slug.is_empty() {
            format!("{}.md", adr.id)
        } else {
            format!("{}-{slug}.md", adr.id)
        };
        let target_path = adrs_dir.join(&file_name);

        // Remove any previous materialized file for the same ADR ID if the slug changed.
        if let Ok(entries) = fs::read_dir(&adrs_dir) {
            let id_prefix = format!("{}-", adr.id);
            let exact_name = format!("{}.md", adr.id);
            for entry in entries.flatten() {
                let path = entry.path();
                if path != target_path
                    && path.is_file()
                    && let Some(name) = path.file_name().and_then(|n| n.to_str())
                    && (name.starts_with(&id_prefix) || name == exact_name)
                {
                    let _ = fs::remove_file(&path);
                }
            }
        }

        write_artifact_file(&target_path, &rendered)?;
        written.push(target_path);
    }

    Ok(written)
}

fn is_valid_upstream_req_or_nfr(id: &ArtifactId, upstream: &UpstreamContext) -> bool {
    match id.prefix {
        IdPrefix::Req => {
            upstream.declared_req_ids.is_empty() || upstream.declared_req_ids.contains(&id.raw)
        }
        IdPrefix::Nfr => {
            upstream.declared_nfr_ids.is_empty() || upstream.declared_nfr_ids.contains(&id.raw)
        }
        _ => false,
    }
}

fn extract_inline_adrs(body: &str) -> Vec<ParsedInlineAdr> {
    let mut adrs: Vec<ParsedInlineAdr> = Vec::new();
    let mut seen_ids = std::collections::BTreeSet::new();
    let mut current: Option<ParsedInlineAdr> = None;
    let mut in_fence = false;

    for raw_line in body.lines() {
        let trimmed = raw_line.trim();
        if trimmed.starts_with("```") {
            in_fence = !in_fence;
            if let Some(ref mut adr) = current {
                adr.lines.push(raw_line.to_string());
            }
            continue;
        }
        if in_fence {
            if let Some(ref mut adr) = current {
                adr.lines.push(raw_line.to_string());
            }
            continue;
        }

        // A new H1/H2 heading ends any active ADR block.
        if (trimmed.starts_with("# ") || trimmed.starts_with("## "))
            && let Some(finished) = current.take()
        {
            adrs.push(finished);
        }

        if let Some((id, title)) = parse_adr_declaration_line(trimmed) {
            if let Some(finished) = current.take() {
                adrs.push(finished);
            }
            if seen_ids.insert(id.clone()) {
                current = Some(ParsedInlineAdr {
                    id,
                    title,
                    lines: Vec::new(),
                });
            }
            continue;
        }

        if let Some(ref mut adr) = current {
            if trimmed == "---" {
                continue;
            }
            adr.lines.push(raw_line.to_string());
        }
    }

    if let Some(finished) = current.take() {
        adrs.push(finished);
    }

    adrs
}

/// Parses an ADR declaration line in heading (`### `ADR-001` — Title`),
/// ordered list (`1. ADR-001: Title`), or bullet (`- **`ADR-001`** — Title`) form.
fn parse_adr_declaration_line(trimmed: &str) -> Option<(String, String)> {
    let candidate = if trimmed.starts_with('#') {
        trimmed.trim_start_matches('#').trim()
    } else if let Some(rest) = trimmed
        .strip_prefix("- ")
        .or_else(|| trimmed.strip_prefix("* "))
    {
        rest.trim()
    } else {
        let digits = trimmed.bytes().take_while(|b| b.is_ascii_digit()).count();
        if digits == 0 {
            return None;
        }
        trimmed[digits..]
            .strip_prefix(". ")
            .or_else(|| trimmed[digits..].strip_prefix(") "))?
            .trim()
    };

    let after_open = candidate.trim_start_matches(['*', '_', '`', '[', '(']);
    let token_end = after_open
        .find(|c: char| !(c.is_ascii_alphanumeric() || c == '-'))
        .unwrap_or(after_open.len());
    let id = ArtifactId::parse(&after_open[..token_end])?;
    if id.prefix != IdPrefix::Adr {
        return None;
    }

    let mut rest = after_open[token_end..]
        .trim_start_matches(['*', '_', '`', ']', ')'])
        .trim_start();
    if let Some(after_sep) = rest
        .strip_prefix('—')
        .or_else(|| rest.strip_prefix('–'))
        .or_else(|| rest.strip_prefix('-'))
        .or_else(|| rest.strip_prefix(':'))
    {
        rest = after_sep.trim_start();
    }
    let clean_title = rest.trim_matches(['*', '_', '`']).trim().to_string();
    let title = if clean_title.is_empty() {
        id.raw.clone()
    } else {
        clean_title
    };
    Some((id.raw, title))
}

fn extract_labeled_field(lines: &[String], labels: &[&str]) -> Option<String> {
    for line in lines {
        let trimmed = line
            .trim()
            .trim_start_matches(['-', '*', '•'])
            .trim()
            .trim_start_matches(['*', '_']);
        let lower = trimmed.to_ascii_lowercase();
        for label in labels {
            if let Some(after_label) = lower.strip_prefix(label) {
                let rem = after_label.trim_start_matches(['*', '_', ' ']);
                if let Some(colon_pos) = trimmed[label.len()..].find(':') {
                    let value = trimmed[label.len() + colon_pos + 1..]
                        .trim_start_matches(['*', '_', ' '])
                        .trim();
                    if !value.is_empty() && rem.starts_with(':') {
                        return Some(value.to_string());
                    }
                }
            }
        }
    }
    None
}

fn slugify_adr_title(title: &str) -> String {
    let mut slug = String::new();
    let mut prev_dash = true;
    for ch in title.chars() {
        if ch.is_ascii_alphanumeric() {
            slug.push(ch.to_ascii_lowercase());
            prev_dash = false;
        } else if !prev_dash {
            slug.push('-');
            prev_dash = true;
        }
        if slug.len() >= 40 {
            break;
        }
    }
    slug.trim_matches('-').to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Profile;
    use crate::error::LintError;
    use crate::proxy::providers::MockClient;
    use crate::storage::StateStore;

    fn valid_g0_markdown() -> String {
        r#"---
id: INT-001
project: demo
phase: g0_intent
profile: full
mode: greenfield
status: draft
version: 1
created_at: 2026-12-14
---

# G0 — Intent

- **`INT-001`** — Construir un gestor local de tareas CLI.

## Fuera de Alcance (Out of Scope)
- Sin sincronización en la nube.
"#
        .to_string()
    }

    fn broken_g1_missing_connextra_and_oos(upstream_hash: &str) -> String {
        format!(
            r#"---
id: SPEC-001
project: demo
phase: g1_spec
status: draft
derived_from:
  - INT-001
upstream_hash: {upstream_hash}
---

### `REQ-001` — Crear tareas
- El sistema debe crear tareas rápidamente.
"#
        )
    }

    fn valid_g1_markdown(upstream_hash: &str) -> String {
        format!(
            r#"---
id: SPEC-001
project: demo
phase: g1_spec
status: draft
derived_from:
  - INT-001
upstream_hash: {upstream_hash}
---

# G1 — Spec

### `REQ-001` — Crear tareas locales
- **Deriva de:** `INT-001`
- **Historia de Usuario:** **Como** desarrollador, **quiero** crear tareas en SQLite local, **para** gestionar mi backlog offline.
- **Criterios de Aceptación:**
  - **Dado** un proyecto inicializado, **Cuando** agrego una tarea, **Entonces** se guarda en disco.

## Out of Scope
- Sin colaboración multi-usuario.
"#
        )
    }

    #[tokio::test]
    async fn workflow_auto_repairs_defective_attempt_1_into_ready_for_gate_on_attempt_2() {
        let temp = tempfile::tempdir().expect("tempdir");
        let mut sm = StateMachine::init_with_store(
            temp.path(),
            StateStore::open_in_memory().expect("mem db"),
            "demo",
            ProjectMode::Greenfield,
            Profile::Full,
            false,
        )
        .expect("init");

        // Approve G0 first (wrapped in ```markdown fence to also prove outer fence stripping!).
        let fenced_g0 = format!("```markdown\n{}\n```", valid_g0_markdown());
        let g0_mock = MockClient::single_ok(fenced_g0);
        let g0_provider = ProviderClient::Mock(g0_mock);

        let g0_outcome = WorkflowEngine::generate_phase(
            &mut sm,
            &g0_provider,
            &GenerateOptions::new(Phase::G0Intent, "qwen2.5:7b"),
        )
        .await
        .expect("generate G0");
        assert!(g0_outcome.lint_report.is_ok());
        assert_eq!(g0_outcome.repair_attempts, 0);
        assert_eq!(g0_outcome.calls_made, 1);
        assert_eq!(g0_outcome.gate.status, GateStatus::ReadyForGate);

        let g0_receipt = sm.approve_gate(Phase::G0Intent).expect("approve G0");

        // G1: attempt 1 returns defective draft (missing Connextra, GWT, Out of Scope);
        // attempt 2 (repair retry #1) returns valid G1 -> ReadyForGate & approvable!
        let g1_mock = MockClient::from_texts(
            "mock-ollama",
            [
                broken_g1_missing_connextra_and_oos(&g0_receipt.sha256),
                valid_g1_markdown(&g0_receipt.sha256),
            ],
        );
        let g1_provider = ProviderClient::Mock(g1_mock.clone());

        let g1_outcome = WorkflowEngine::generate_phase(
            &mut sm,
            &g1_provider,
            &GenerateOptions::new(Phase::G1Spec, "qwen2.5:7b"),
        )
        .await
        .expect("generate G1 with auto-repair");

        assert!(g1_outcome.lint_report.is_ok());
        assert_eq!(g1_outcome.repair_attempts, 1);
        assert_eq!(g1_outcome.calls_made, 2);
        assert_eq!(g1_outcome.gate.status, GateStatus::ReadyForGate);

        // Verify the repair request sent the exact Spec Linter rule IDs (`LINT-003`, `LINT-004`, `LINT-005`).
        let requests = g1_mock.recorded_requests();
        assert_eq!(requests.len(), 2);
        let repair_prompt = &requests[1].messages[1].content;
        assert!(repair_prompt.contains("LINT-003"));
        assert!(repair_prompt.contains("LINT-004"));
        assert!(repair_prompt.contains("LINT-005"));

        // Now approve_gate succeeds cleanly.
        let g1_receipt = sm.approve_gate(Phase::G1Spec).expect("approve repaired G1");
        assert_eq!(g1_receipt.phase, Phase::G1Spec);
    }

    #[tokio::test]
    async fn workflow_persistent_failure_after_2_retries_blocks_approve_and_reports_diagnostics() {
        let temp = tempfile::tempdir().expect("tempdir");
        let mut sm = StateMachine::init_with_store(
            temp.path(),
            StateStore::open_in_memory().expect("mem db"),
            "demo",
            ProjectMode::Greenfield,
            Profile::Full,
            false,
        )
        .expect("init");

        // All 3 responses (initial + 2 repair retries) miss `## Out of Scope` (`LINT-005`).
        let broken_g0 = "---\nid: INT-001\nproject: demo\nphase: g0_intent\nstatus: draft\n---\n\n- **`INT-001`** — Falta Out of Scope.\n";
        let mock = MockClient::from_texts("mock-ollama", [broken_g0, broken_g0, broken_g0]);
        let provider = ProviderClient::Mock(mock.clone());

        let outcome = WorkflowEngine::generate_phase(
            &mut sm,
            &provider,
            &GenerateOptions::new(Phase::G0Intent, "qwen2.5:7b"),
        )
        .await
        .expect("workflow completes with diagnostics");

        assert!(!outcome.lint_report.is_ok());
        assert!(outcome.lint_report.has_rule("LINT-005"));
        assert_eq!(outcome.repair_attempts, 2);
        assert_eq!(outcome.calls_made, 3);
        assert_eq!(mock.recorded_requests().len(), 3);
        assert_eq!(outcome.gate.status, GateStatus::ReadyForGate);
        assert!(outcome.artifact_path.exists());

        // `approve_gate` MUST remain blocked until errors are fixed!
        let err = sm
            .approve_gate(Phase::G0Intent)
            .expect_err("approve debe bloquearse tras fallo persistente de linter");
        assert!(matches!(
            err,
            OkspecError::Lint(LintError::ValidationFailed { .. })
        ));

        // Manual fix + relint_existing_draft unlocks approval cleanly.
        fs::write(&outcome.artifact_path, valid_g0_markdown()).expect("manual fix");
        let relint = WorkflowEngine::relint_existing_draft(&mut sm, Phase::G0Intent)
            .expect("relint fixed draft");
        assert!(relint.is_ok());
        sm.approve_gate(Phase::G0Intent)
            .expect("approve succeeds after manual fix");
    }

    #[tokio::test]
    async fn workflow_supports_feedback_and_stale_refresh_reconciliation() {
        let temp = tempfile::tempdir().expect("tempdir");
        let mut sm = StateMachine::init_with_store(
            temp.path(),
            StateStore::open_in_memory().expect("mem db"),
            "demo",
            ProjectMode::Greenfield,
            Profile::Full,
            false,
        )
        .expect("init");

        // Approve G0 and G1.
        let p0 = ProviderClient::Mock(MockClient::single_ok(valid_g0_markdown()));
        WorkflowEngine::generate_phase(
            &mut sm,
            &p0,
            &GenerateOptions::new(Phase::G0Intent, "qwen2.5:7b"),
        )
        .await
        .expect("gen G0");
        let g0_receipt = sm.approve_gate(Phase::G0Intent).expect("approve G0");

        let p1 = ProviderClient::Mock(MockClient::single_ok(valid_g1_markdown(&g0_receipt.sha256)));
        WorkflowEngine::generate_phase(
            &mut sm,
            &p1,
            &GenerateOptions::new(Phase::G1Spec, "qwen2.5:7b"),
        )
        .await
        .expect("gen G1");

        // Refine G1 with `--feedback` before approving.
        let fb_mock = MockClient::single_ok(valid_g1_markdown(&g0_receipt.sha256));
        let mut fb_opts = GenerateOptions::new(Phase::G1Spec, "qwen2.5:7b");
        fb_opts.feedback = Some("Agregar requisito de rate limiting".to_string());
        WorkflowEngine::generate_phase(&mut sm, &ProviderClient::Mock(fb_mock.clone()), &fb_opts)
            .await
            .expect("refine G1 with feedback");

        let fb_sent = &fb_mock.recorded_requests()[0].messages[1].content;
        assert!(fb_sent.contains("Agregar requisito de rate limiting"));
        assert!(fb_sent.contains("REQ-001"));

        sm.approve_gate(Phase::G1Spec).expect("approve G1");

        // Tamper G0 -> G1 becomes Stale; re-approve G0, then reconcile G1 with `--refresh`.
        let g0_path = temp.path().join("docs/sdd/00-intent.md");
        let mut g0_text = fs::read_to_string(&g0_path).expect("read G0");
        g0_text.push_str("\n- **`INT-002`** — Nuevo objetivo.\n");
        fs::write(&g0_path, g0_text).expect("edit G0");

        let sync = sm.sync_with_disk().expect("sync");
        assert_eq!(sync.staled_phases, vec![Phase::G1Spec]);

        WorkflowEngine::relint_existing_draft(&mut sm, Phase::G0Intent).expect("relint G0");
        let new_g0 = sm.approve_gate(Phase::G0Intent).expect("re-approve G0");

        let refresh_mock = MockClient::single_ok(valid_g1_markdown(&new_g0.sha256));
        let mut refresh_opts = GenerateOptions::new(Phase::G1Spec, "qwen2.5:7b");
        refresh_opts.refresh = true;

        let refreshed = WorkflowEngine::generate_phase(
            &mut sm,
            &ProviderClient::Mock(refresh_mock.clone()),
            &refresh_opts,
        )
        .await
        .expect("refresh stale G1");

        assert!(refreshed.lint_report.is_ok());
        assert_eq!(refreshed.gate.status, GateStatus::ReadyForGate);
        let refresh_sent = &refresh_mock.recorded_requests()[0].messages[1].content;
        assert!(refresh_sent.contains("--refresh"));
        sm.approve_gate(Phase::G1Spec).expect("re-approve refreshed G1");
        assert!(sm.stale_phases().expect("stale").is_empty());
    }

    #[tokio::test]
    async fn workflow_generates_and_parses_g0_clarification_questions() {
        let mock = MockClient::single_ok(
            "1. ¿Cuál es el volumen esperado de usuarios?\n2. ¿Qué restricciones de hardware existen?\n3. ¿Qué queda fuera de alcance?\n",
        );
        let questions = WorkflowEngine::generate_g0_questions(
            &ProviderClient::Mock(mock),
            "qwen2.5:3b",
            Some("5m".to_string()),
            "demo",
            "CLI local SDD",
            ProjectMode::Greenfield,
            None,
        )
        .await
        .expect("questions");

        assert_eq!(questions.len(), 3);
        assert!(questions[0].contains("volumen"));
    }

    #[tokio::test]
    async fn workflow_materializes_individual_adr_files_from_g2_and_seals_them_on_approve() {
        let temp = tempfile::tempdir().expect("tempdir");
        let mut sm = StateMachine::init_with_store(
            temp.path(),
            StateStore::open_in_memory().expect("mem db"),
            "demo",
            ProjectMode::Greenfield,
            Profile::Full,
            false,
        )
        .expect("init");

        // Approve G0 and G1.
        let p0 = ProviderClient::Mock(MockClient::single_ok(valid_g0_markdown()));
        WorkflowEngine::generate_phase(
            &mut sm,
            &p0,
            &GenerateOptions::new(Phase::G0Intent, "qwen2.5:7b"),
        )
        .await
        .expect("gen G0");
        let g0 = sm.approve_gate(Phase::G0Intent).expect("approve G0");

        let p1 = ProviderClient::Mock(MockClient::single_ok(valid_g1_markdown(&g0.sha256)));
        WorkflowEngine::generate_phase(
            &mut sm,
            &p1,
            &GenerateOptions::new(Phase::G1Spec, "qwen2.5:7b"),
        )
        .await
        .expect("gen G1");
        let g1 = sm.approve_gate(Phase::G1Spec).expect("approve G1");

        // G2 with both heading (`### ADR-001`) and ordered list (`2. ADR-002:`) ADR formats.
        let g2_md = format!(
            "---\n\
             id: ARCH-001\n\
             project: demo\n\
             phase: g2_arch\n\
             profile: full\n\
             mode: greenfield\n\
             status: draft\n\
             derived_from:\n\
               - REQ-001\n\
             upstream_hash: {}\n\
             version: 1\n\
             created_at: 2026-12-23\n\
             ---\n\n\
             ## Architecture Diagram\n\
             ```mermaid\n\
             flowchart TD\n\
                 A[CLI] --> B[Store]\n\
             ```\n\n\
             ## Architecture Decision Records (ADRs)\n\n\
             ### `ADR-001` — Embedded Storage Engine\n\
             - **Covers:** `REQ-001`\n\
             - **Decision:** Use embedded SQLite for zero-dependency local persistence.\n\
             - **Rationale:** Keeps deployment to a single binary.\n\
             - **Inviolable Rule:** All persistence must go through the local SQLite store.\n\n\
             2. ADR-002: Modular Domain Core\n\
             - **Decision:** Keep domain logic decoupled from CLI I/O.\n\
             - **Rationale:** Enables deterministic testing.\n\
             - **Status:** Approved\n",
            g1.sha256
        );

        let p2 = ProviderClient::Mock(MockClient::single_ok(g2_md));
        let outcome = WorkflowEngine::generate_phase(
            &mut sm,
            &p2,
            &GenerateOptions::new(Phase::G2Arch, "qwen2.5:7b"),
        )
        .await
        .expect("gen G2");
        assert!(outcome.lint_report.is_ok());

        // Verify individual ADR files were materialized automatically.
        let adr1_path = temp
            .path()
            .join("docs/sdd/adrs/ADR-001-embedded-storage-engine.md");
        let adr2_path = temp
            .path()
            .join("docs/sdd/adrs/ADR-002-modular-domain-core.md");
        assert!(adr1_path.exists(), "ADR-001 file must be materialized");
        assert!(adr2_path.exists(), "ADR-002 file must be materialized");

        // Approve G2 and verify both ADRs are sealed in lock.json and trace edges exist.
        let receipt = sm.approve_gate(Phase::G2Arch).expect("approve G2");
        assert_eq!(receipt.adrs.len(), 2);
        assert!(receipt.ids.contains(&"ADR-001".to_string()));
        assert!(receipt.ids.contains(&"ADR-002".to_string()));

        let adr1_doc = ArtifactDocument::from_file(&adr1_path).expect("parse ADR-001");
        assert_eq!(adr1_doc.frontmatter.status, GateStatus::Approved);
        assert_eq!(adr1_doc.frontmatter.derived_from, vec!["REQ-001"]);
        let edges = crate::linter::traceability::extract_trace_edges(&adr1_doc);
        assert!(edges.iter().any(|e| e.source_id == "REQ-001" && e.target_id == "ADR-001"));
    }
}
