//! CLI subcommand handlers (`init`, `next`, `review`, `edit`, `ok`,
//! `status`, `trace`, `export`, `metrics`) (`REQ-001`..`REQ-003`, `REQ-006`, `REQ-008`, `REQ-009`, `ADR-001`).
//!
//! Per `ADR-001`, `src/cli/` is the presentation adapter: it formats terminal output and
//! delegates all state transitions, scanning, linting, prompting, routing, and exporting to core modules.

use crate::cli::interactive;
use crate::config::{
    BUILTIN_BYOK_PRESETS, Config, LmStudioConfig, PrivacyMode, Profile,
};
use crate::domain::artifact::ArtifactDocument;
use crate::domain::export::{ExportTarget, Exporter, SddBundle};
use crate::domain::state_machine::StateMachine;
use crate::domain::workflow::{
    G0ClarifyRequest, GenerateOptions, WorkflowEngine, collect_upstream_context,
};
use crate::error::{OkspecError, Result, StateError};
use crate::kb::{
    EmbedderClient, KbScope, KbStore, extract_promotion_candidates, promote_candidates,
};
use crate::linter::SpecLinter;
use crate::linter::traceability::extract_trace_edges;
use crate::proxy::providers::OllamaClient;
use crate::proxy::router::{HybridRouter, load_metrics_summary};
use crate::scanner::RepoScanner;
use crate::storage::{GateStatus, Phase, ProjectMode, TaskStatus};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

/// Arguments for `okspec init`.
pub struct InitArgs {
    pub name: Option<String>,
    pub profile: Profile,
    pub force: bool,
}

/// Arguments for `okspec next`.
pub struct NextArgs {
    pub phase: Option<Phase>,
    pub idea: Option<String>,
    pub feedback: Option<String>,
    pub refresh: bool,
    pub local_only: bool,
    pub provider: Option<String>,
    pub model: Option<String>,
    pub no_interactive: bool,
}

/// Executes `okspec init`.
pub fn cmd_init(project_root: &Path, config: &Config, args: InitArgs) -> Result<()> {
    let scan = RepoScanner::scan_with_budget(project_root, config.defaults.repo_scan_token_budget)?;
    let project_name = args.name.unwrap_or_else(|| {
        project_root
            .file_name()
            .and_then(|n| n.to_str())
            .filter(|s| !s.is_empty())
            .unwrap_or("okspec-project")
            .to_string()
    });

    let sm = StateMachine::init(
        project_root,
        &project_name,
        scan.mode,
        args.profile,
        args.force,
    )?;

    let mut gitignore_updated = false;
    if scan.mode == ProjectMode::Brownfield || project_root.join(".gitignore").exists() {
        gitignore_updated = StateMachine::ensure_gitignore_ignores_okspec(project_root)?;
    }

    println!("okspec initialized successfully.");
    println!("  Project  : {}", sm.lockfile().project);
    println!("  Mode     : {}", sm.mode());
    println!("  Profile  : {}", sm.profile());
    println!("  Lockfile : docs/sdd/lock.json");
    println!("  State DB : .okspec/state.db");
    if gitignore_updated {
        println!("  Git      : added `.okspec/` to .gitignore");
    }

    if !scan.stacks.is_empty() {
        println!("  Detected stacks:");
        for stack in &scan.stacks {
            let pkg = stack
                .package_name
                .as_deref()
                .map(|n| format!(" ({n})"))
                .unwrap_or_default();
            println!(
                "    - {} -> {} / {}{pkg}",
                stack.manifest_path, stack.language, stack.ecosystem
            );
        }
    }

    if let Some(next_phase) = sm.next_actionable_phase()? {
        println!("\nNext step: run `okspec next` to start `{next_phase}`.");
    }

    Ok(())
}

/// Executes `okspec next` (with `--feedback`, `--refresh`, `--local-only`, and G0 clarification).
pub async fn cmd_next(project_root: &Path, config: &Config, args: NextArgs) -> Result<()> {
    let mut sm = StateMachine::open(project_root)?;
    let sync = sm.sync_with_disk()?;
    print_sync_warnings(&sync);

    let phase = resolve_next_phase(&sm, args.phase, args.refresh)?;
    let effective_privacy = if args.local_only {
        PrivacyMode::LocalOnly
    } else {
        config.defaults.privacy_mode
    };

    let effective_provider: Option<String> = if args.provider.is_some() {
        args.provider.clone()
    } else if args.local_only {
        None
    } else {
        config
            .defaults
            .default_provider
            .as_deref()
            .map(str::trim)
            .filter(|p| !p.is_empty() && !p.eq_ignore_ascii_case("auto"))
            .map(str::to_string)
    };

    let router = HybridRouter::from_config(config, Some(effective_privacy))?;
    let keep_alive = Some(config.local.ollama.keep_alive.clone());
    let no_interactive = args.no_interactive;

    let repo_summary = if sm.mode() == ProjectMode::Brownfield || phase == Phase::G0Intent {
        let scan =
            RepoScanner::scan_with_budget(project_root, config.defaults.repo_scan_token_budget)?;
        Some(scan.prompt_summary.markdown)
    } else {
        None
    };

    // Guided conversational clarification for G0 (or Lite G1 on first draft) (`REQ-003`).
    let mut clarification_qa = Vec::new();
    let is_initial_phase = phase == Phase::for_profile(sm.profile())[0];
    if is_initial_phase && args.feedback.is_none() && !args.refresh {
        let idea = match args.idea {
            Some(text) => text,
            None if !no_interactive => interactive::prompt_initial_idea(&sm.lockfile().project)?,
            None => String::new(),
        };

        if !idea.is_empty() {
            clarification_qa.push(("Initial project idea / purpose".to_string(), idea.clone()));
        }

        if phase == Phase::G0Intent && !no_interactive && !idea.is_empty() {
            println!("Generating clarification questions for G0...");
            let clarify_req = G0ClarifyRequest {
                initial_idea: &idea,
                repo_summary: repo_summary.as_deref(),
                keep_alive: keep_alive.clone(),
                explicit_provider: effective_provider.as_deref(),
                explicit_model: args.model.as_deref(),
            };
            match WorkflowEngine::generate_g0_questions_routed(
                &sm,
                &router,
                &clarify_req,
                interactive::confirm_cloud_prompt,
            )
            .await
            {
                Ok(questions) if !questions.is_empty() => {
                    let answers = interactive::prompt_clarification_answers(&questions)?;
                    clarification_qa.extend(answers);
                }
                Ok(_) => {}
                Err(err) => {
                    tracing::warn!(error = %err, "Failed to generate G0 clarification questions; continuing with initial idea");
                }
            }
        }
    }

    let resolved_default_model = args.model.clone().unwrap_or_else(|| {
        if let Some(ref prov) = effective_provider {
            if let Some(byok) = config.byok.get(prov) {
                return byok.model.clone();
            }
            if prov.eq_ignore_ascii_case("lm_studio")
                && let Some(ref lm) = config.local.lm_studio
            {
                return lm.strong_model.clone();
            }
        }
        config.local.ollama.strong_model.clone()
    });

    let mut opts = GenerateOptions::new(phase, resolved_default_model);
    opts.keep_alive = keep_alive;
    opts.feedback = args.feedback;
    opts.refresh = args.refresh;
    opts.max_repair_retries = config.defaults.max_repair_retries;
    opts.repo_summary = repo_summary.clone();
    opts.clarification_qa = clarification_qa.clone();

    // Query global Vector KB (~/.okspec/kb.db) for Top-K RAG snippets and `kb_top_similarity` (`REQ-008`).
    let hint_text: Option<String> = if !clarification_qa.is_empty() {
        Some(
            clarification_qa
                .iter()
                .map(|(_, a)| a.as_str())
                .collect::<Vec<_>>()
                .join("\n"),
        )
    } else {
        opts.feedback.clone()
    };

    if let Ok(kb) = KbStore::open_default()
        && kb.count().unwrap_or(0) > 0
        && let Ok(embedder) = EmbedderClient::from_ollama_config(&config.local.ollama)
    {
        match WorkflowEngine::query_kb_for_phase(
            &sm,
            &kb,
            &embedder,
            phase,
            hint_text.as_deref(),
            repo_summary.as_deref(),
            5,
        )
        .await
        {
            Ok(rag) => {
                opts.apply_rag(&rag);
                if opts.kb_hits_used > 0 {
                    println!(
                        "Vector KB: {} pattern(s) injected (kb_top_similarity = {:.2})",
                        opts.kb_hits_used, opts.kb_top_similarity
                    );
                }
            }
            Err(err) => {
                tracing::warn!(error = %err, "Failed to query Vector KB; continuing with kb_top_similarity = 0.0");
            }
        }
    }

    println!(
        "Generating `{phase}` via Hybrid Proxy (privacy: {effective_privacy})..."
    );

    let outcome = WorkflowEngine::generate_phase_routed(
        &mut sm,
        &router,
        &opts,
        effective_provider.as_deref(),
        args.model.as_deref(),
        |prompt| {
            if no_interactive {
                false
            } else {
                interactive::confirm_cloud_prompt(prompt)
            }
        },
    )
    .await?;

    println!("\nGenerated artifact: {}", outcome.artifact_path.display());
    println!(
        "  Provider / Model : {} / {}{}",
        outcome.provider,
        outcome.model,
        outcome
            .routing_tier
            .map(|t| format!(" [tier: {t}]"))
            .unwrap_or_default()
    );
    if let Some(ref origin) = outcome.fallback_from {
        println!("  Fallback         : degraded/recovered from `{origin}`");
    }
    if outcome.total_estimated_cost_usd > 0.0 {
        println!(
            "  Est. BYOK cost   : ${:.5} USD",
            outcome.total_estimated_cost_usd
        );
    }
    if outcome.kb_hits_used > 0 || outcome.kb_top_similarity > 0.0 {
        println!(
            "  Vector KB        : {} hit(s) | top_similarity = {:.2}",
            outcome.kb_hits_used, outcome.kb_top_similarity
        );
    }
    println!(
        "  Tokens / Latency : {} in + {} out | {} ms | calls: {} (repairs: {})",
        outcome.total_prompt_tokens,
        outcome.total_completion_tokens,
        outcome.total_latency_ms,
        outcome.calls_made,
        outcome.repair_attempts
    );
    println!("  Gate status      : {}", outcome.gate.status);

    if outcome.lint_report.is_ok() {
        println!("  Spec Linter      : OK (0 blocking errors)");
        println!(
            "\nNext step: review with `okspec review {phase}` and seal with `okspec ok {phase}`."
        );
    } else {
        println!(
            "  Spec Linter      : {} persistent error(s) after {} retry(ies) (`okspec ok` blocked):",
            outcome.lint_report.error_count(),
            outcome.repair_attempts
        );
        println!("{}", outcome.lint_report.format_for_repair_prompt());
        println!(
            "\nFix manually with `okspec edit {phase}` or refine with `okspec next {phase} --feedback \"...\"`."
        );
    }

    Ok(())
}

/// Executes `okspec review [phase]`.
pub fn cmd_review(project_root: &Path, explicit_phase: Option<Phase>) -> Result<()> {
    let mut sm = StateMachine::open(project_root)?;
    let sync = sm.sync_with_disk()?;
    print_sync_warnings(&sync);

    let phase = resolve_review_phase(&sm, explicit_phase)?;
    let gate = sm.gate(phase)?;
    let rel_path = phase.artifact_rel_path();
    let full_path = project_root.join(rel_path);

    if !full_path.exists() {
        return Err(OkspecError::io_with_path(
            full_path,
            std::io::Error::new(
                std::io::ErrorKind::NotFound,
                format!("No artifact exists yet for `{phase}`. Run `okspec next {phase}`."),
            ),
        ));
    }

    let content =
        fs::read_to_string(&full_path).map_err(|err| OkspecError::io_with_path(&full_path, err))?;
    let (upstream_ctx, _, _) = collect_upstream_context(&sm, phase)?;
    let report = SpecLinter::lint_markdown(&content, rel_path, Some(phase), &upstream_ctx);

    let hash_short = gate
        .approved_hash
        .as_deref()
        .map(|h| &h[..h.len().min(12)])
        .unwrap_or("—");

    println!("=== Gate Review `{phase}` ===");
    println!("  File        : {rel_path}");
    println!("  Status      : {}", gate.status);
    println!("  SHA-256     : {hash_short}");
    if report.is_ok() {
        println!("  Spec Linter : OK (0 errors)");
    } else {
        println!("  Spec Linter : {} blocking error(s)", report.error_count());
        println!("{}", report.format_for_repair_prompt());
    }
    println!("------------------------------------------------------------");
    println!("{content}");

    Ok(())
}

/// Executes `okspec edit [phase]` (opens `$EDITOR` and immediately re-lints on exit, `REQ-003`).
pub fn cmd_edit(project_root: &Path, config: &Config, explicit_phase: Option<Phase>) -> Result<()> {
    let mut sm = StateMachine::open(project_root)?;
    let sync = sm.sync_with_disk()?;
    print_sync_warnings(&sync);

    let phase = resolve_review_phase(&sm, explicit_phase)?;
    let rel_path = phase.artifact_rel_path();
    let full_path = project_root.join(rel_path);

    if !full_path.exists() {
        return Err(OkspecError::io_with_path(
            full_path,
            std::io::Error::new(
                std::io::ErrorKind::NotFound,
                format!("`{rel_path}` does not exist to edit. Generate a draft with `okspec next {phase}`."),
            ),
        ));
    }

    println!("Opening `{rel_path}` in editor...");
    interactive::open_in_editor(&full_path, config.defaults.editor.as_deref())?;

    println!("Editor closed. Running deterministic Spec Linter on `{phase}`...");
    let report = WorkflowEngine::relint_existing_draft(&mut sm, phase)?;

    if report.is_ok() {
        println!("Spec Linter: OK (0 errors). Gate `{phase}` is ready for `okspec ok {phase}`.");
    } else {
        println!(
            "Spec Linter: {} blocking error(s) (`okspec ok` remains blocked):",
            report.error_count()
        );
        println!("{}", report.format_for_repair_prompt());
    }

    Ok(())
}

/// Executes `okspec ok [phase] [--yes] [--no-promote | --promote-all]` with optional Knowledge Promotion (`REQ-008`).
pub async fn cmd_approve(
    project_root: &Path,
    config: &Config,
    explicit_phase: Option<Phase>,
    yes: bool,
    no_promote: bool,
    promote_all: bool,
) -> Result<()> {
    let mut sm = StateMachine::open(project_root)?;
    let sync = sm.sync_with_disk()?;
    print_sync_warnings(&sync);

    let phase = match explicit_phase {
        Some(p) => p,
        None => sm
            .gates()?
            .into_iter()
            .find(|g| g.status == GateStatus::ReadyForGate)
            .map(|g| g.phase)
            .or(sm.next_actionable_phase()?)
            .ok_or_else(|| {
                StateError::InvalidTransition {
                    phase: "all".to_string(),
                    from: "approved".to_string(),
                    to: "approved (all gates are already approved)".to_string(),
                }
            })?,
    };

    if !yes {
        let confirmed = interactive::confirm_gate_approval(phase, phase.artifact_rel_path())?;
        if !confirmed {
            println!("Approval cancelled by user.");
            return Ok(());
        }
    }

    let receipt = sm.approve_gate(phase)?;
    let short_hash = &receipt.sha256[..receipt.sha256.len().min(12)];

    println!("Gate `{}` approved and sealed.", receipt.phase);
    println!("  SHA-256     : {} ({})", short_hash, receipt.sha256);
    println!("  Approved on : {}", receipt.approved_at);
    if !receipt.ids.is_empty() {
        println!("  Sealed IDs  : {}", receipt.ids.join(", "));
    }
    if !receipt.adrs.is_empty() {
        println!("  Sealed ADRs : {}", receipt.adrs.len());
        for adr in &receipt.adrs {
            println!("    - {} ({})", adr.id, &adr.sha256[..adr.sha256.len().min(12)]);
        }
    }
    if !receipt.staled_downstream.is_empty() {
        let names: Vec<String> = receipt
            .staled_downstream
            .iter()
            .map(|p| p.to_string())
            .collect();
        println!(
            "  Warning     : downstream gates marked STALE: {}",
            names.join(", ")
        );
    }

    // Interactive or scripted Knowledge Promotion for approved G1/G2 artifacts (`REQ-008`, `TASK-012`).
    if matches!(phase, Phase::G1Spec | Phase::G2Arch) && !no_promote && (!yes || promote_all) {
        let candidates = extract_promotion_candidates(&sm, phase)?;
        if !candidates.is_empty() {
            let selected_indices = if promote_all {
                (0..candidates.len()).collect()
            } else {
                interactive::prompt_kb_promotion_selection(&candidates)?
            };
            if !selected_indices.is_empty() {
                let chosen: Vec<_> = selected_indices
                    .into_iter()
                    .filter_map(|idx| candidates.get(idx).cloned())
                    .collect();

                match (
                    KbStore::open_default(),
                    EmbedderClient::from_ollama_config(&config.local.ollama),
                ) {
                    (Ok(kb), Ok(embedder)) => {
                        match promote_candidates(&kb, &sm, &embedder, &chosen, KbScope::Global)
                            .await
                        {
                            Ok(entries) => {
                                println!(
                                    "  Vector KB   : {} item(s) promoted to ~/.okspec/kb.db.",
                                    entries.len()
                                );
                            }
                            Err(err) => {
                                tracing::warn!(error = %err, "Embedding failed during Knowledge Promotion");
                                println!(
                                    "  KB Warning  : gate sealed successfully, but failed to embed into kb.db ({err})."
                                );
                            }
                        }
                    }
                    (Err(err), _) | (_, Err(err)) => {
                        tracing::warn!(error = %err, "Failed to initialize KB/embedder for promotion");
                        println!(
                            "  KB Warning  : gate sealed successfully, but could not open ~/.okspec/kb.db ({err})."
                        );
                    }
                }
            }
        }
    }

    match sm.next_actionable_phase()? {
        Some(next_phase) => {
            let hint = if sm.gate(next_phase)?.status == GateStatus::Stale {
                format!("okspec next {next_phase} --refresh")
            } else {
                format!("okspec next {next_phase}")
            };
            println!("\nNext step: `{hint}`");
        }
        None => {
            println!(
                "\nAll gates are approved. You can now run `okspec export --target agents-md`."
            );
        }
    }

    Ok(())
}

/// Executes `okspec status` (`REQ-002`, `REQ-003`).
pub fn cmd_status(project_root: &Path) -> Result<()> {
    let mut sm = StateMachine::open(project_root)?;
    let sync = sm.sync_with_disk()?;
    print_sync_warnings(&sync);

    println!(
        "okspec status — project `{}` (mode: `{}`, profile: `{}`)\n",
        sm.lockfile().project,
        sm.mode(),
        sm.profile()
    );
    println!(
        "{:<12} {:<16} {:<14} {:<12} {}",
        "GATE", "STATUS", "SHA-256", "APPROVED", "ARTIFACT"
    );
    println!("{}", "-".repeat(80));

    for gate in sm.gates()? {
        let short_hash = gate
            .approved_hash
            .as_deref()
            .map(|h| &h[..h.len().min(12)])
            .unwrap_or("—");
        let approved_at = gate.approved_at.as_deref().unwrap_or("—");
        let status_label = match gate.status {
            GateStatus::Stale => "STALE (!)",
            GateStatus::Approved => "approved",
            GateStatus::ReadyForGate => "ready_for_gate",
            GateStatus::Draft => "draft",
            GateStatus::Pending => "pending",
        };
        println!(
            "{:<12} {:<16} {:<14} {:<12} {}",
            gate.phase.as_str(),
            status_label,
            short_hash,
            approved_at,
            gate.phase.artifact_rel_path()
        );
    }

    let task_progress = sm.store().list_task_progress(sm.run_id())?;
    if !task_progress.is_empty() {
        let total_tasks = SddBundle::load(project_root)
            .map(|b| b.tasks.len().max(task_progress.len()))
            .unwrap_or(task_progress.len());
        let mut done = 0usize;
        let mut in_progress = 0usize;
        let mut blocked = 0usize;
        let mut explicit_todo = 0usize;
        for tp in &task_progress {
            match tp.status {
                TaskStatus::Done => done += 1,
                TaskStatus::InProgress => in_progress += 1,
                TaskStatus::Blocked => blocked += 1,
                TaskStatus::Todo => explicit_todo += 1,
            }
        }
        let todo = explicit_todo + total_tasks.saturating_sub(task_progress.len());

        println!(
            "\nTask progress (MCP): {done}/{total_tasks} done | in_progress: {in_progress} | blocked: {blocked} | todo: {todo}"
        );
        println!(
            "{:<12} {:<14} {:<20} NOTE",
            "TASK", "STATUS", "UPDATED"
        );
        println!("{}", "-".repeat(80));
        for tp in &task_progress {
            let updated_short = tp.updated_at.get(..19).unwrap_or(&tp.updated_at);
            let note = tp.note.as_deref().unwrap_or("—");
            println!(
                "{:<12} {:<14} {:<20} {}",
                tp.task_id,
                tp.status.as_str(),
                updated_short,
                note
            );
        }
    }

    let drift_reports = sm.store().list_drift_reports(sm.run_id())?;
    if !drift_reports.is_empty() {
        println!("\nSpec Drift Reports ({}):", drift_reports.len());
        println!("{:<12} {:<20} DESCRIPTION", "REF", "DATE");
        println!("{}", "-".repeat(80));
        for drift in &drift_reports {
            let created_short = drift.created_at.get(..19).unwrap_or(&drift.created_at);
            println!(
                "{:<12} {:<20} {}",
                drift.ref_id, created_short, drift.description
            );
        }
    }

    let stale = sm.stale_phases()?;
    if !stale.is_empty() {
        let list: Vec<String> = stale.iter().map(ToString::to_string).collect();
        println!(
            "\nWarning: STALE gates detected ({}). Reconcile with `okspec next <phase> --refresh`.",
            list.join(", ")
        );
    } else if let Some(next) = sm.next_actionable_phase()? {
        let status = sm.gate(next)?.status;
        let suggestion = match status {
            GateStatus::ReadyForGate => format!("okspec review {next} / okspec ok {next}"),
            _ => format!("okspec next {next}"),
        };
        println!("\nSuggested next action: `{suggestion}`");
    } else {
        println!("\nAll gates approved and sealed (0 stale). Ready for `okspec export`.");
    }

    Ok(())
}

/// Executes `okspec trace` (`REQ-003`).
pub fn cmd_trace(project_root: &Path) -> Result<()> {
    let mut sm = StateMachine::open(project_root)?;
    let sync = sm.sync_with_disk()?;
    print_sync_warnings(&sync);

    let bundle = SddBundle::load(project_root)?;
    let mut int_to_req: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut req_to_adr: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut req_to_task: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut adr_to_task: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();

    for &phase in Phase::for_profile(sm.profile()) {
        let full = project_root.join(phase.artifact_rel_path());
        if full.exists()
            && let Ok(doc) = ArtifactDocument::from_file(&full)
        {
            for edge in extract_trace_edges(&doc) {
                match edge.link_type.as_str() {
                    "derives" => {
                        int_to_req
                            .entry(edge.source_id)
                            .or_default()
                            .insert(edge.target_id);
                    }
                    "implements" => {
                        if edge.source_id.starts_with("REQ-") {
                            req_to_task
                                .entry(edge.source_id)
                                .or_default()
                                .insert(edge.target_id);
                        } else if edge.source_id.starts_with("ADR-") {
                            adr_to_task
                                .entry(edge.source_id)
                                .or_default()
                                .insert(edge.target_id);
                        }
                    }
                    _ => {}
                }
            }
        }
    }

    // Collect REQ -> ADR edges from docs/sdd/adrs/ADR-*.md
    for adr in bundle.adrs.values() {
        let full = project_root.join(&adr.rel_path);
        if let Ok(doc) = ArtifactDocument::from_file(&full) {
            for edge in extract_trace_edges(&doc) {
                if edge.link_type == "satisfies" && edge.source_id.starts_with("REQ-") {
                    req_to_adr
                        .entry(edge.source_id)
                        .or_default()
                        .insert(edge.target_id);
                }
            }
        }
    }

    println!(
        "okspec trace — traceability graph `INT → REQ → ADR → TASK` ({})\n",
        bundle.project_name
    );

    if int_to_req.is_empty() && bundle.req_sections.is_empty() && bundle.tasks.is_empty() {
        println!("(No artifacts generated yet to trace. Run `okspec next`.)");
        return Ok(());
    }

    if !int_to_req.is_empty() {
        for (int_id, reqs) in &int_to_req {
            println!("{int_id}");
            for req_id in reqs {
                print_req_branch(req_id, &req_to_adr, &req_to_task, "  ");
            }
        }
    } else {
        for req_id in bundle.req_sections.keys() {
            print_req_branch(req_id, &req_to_adr, &req_to_task, "");
        }
    }

    let total_reqs = bundle.req_sections.len();
    let covered_reqs = bundle
        .req_sections
        .keys()
        .filter(|r| req_to_task.contains_key(*r))
        .count();

    println!("\nTraceability summary:");
    println!("  Declared REQs : {total_reqs}");
    println!("  Covered REQs  : {covered_reqs}/{total_reqs}");
    println!("  Sealed ADRs   : {}", bundle.adrs.len());
    println!("  Planned TASKs : {}", bundle.tasks.len());
    if !adr_to_task.is_empty() && !bundle.adrs.is_empty() {
        println!("  Traced ADRs   : {}/{}", adr_to_task.len(), bundle.adrs.len());
    }

    Ok(())
}

/// Executes `okspec export --target <target> [--allow-stale] [--out-dir <path>]` (`REQ-006`).
pub fn cmd_export(
    project_root: &Path,
    target: ExportTarget,
    allow_stale: bool,
    out_dir: Option<PathBuf>,
) -> Result<()> {
    let mut sm = StateMachine::open(project_root)?;
    let destination = out_dir.unwrap_or_else(|| project_root.to_path_buf());
    let outcome = Exporter::export_to_dir(&mut sm, target, &destination, allow_stale)?;

    println!(
        "Export `{}` completed ({} file(s), {} tasks, {} ADRs):",
        outcome.target,
        outcome.written_files.len(),
        outcome.task_count,
        outcome.adr_count
    );
    for file in &outcome.written_files {
        println!("  - {}", file.display());
    }
    if outcome.allowed_stale {
        println!("  (Notice: exported with `--allow-stale`.)");
    }

    Ok(())
}

/// Executes `okspec metrics [--json] [--all-runs]` (`REQ-009`, `TASK-014`).
pub fn cmd_metrics(
    project_root: &Path,
    config: &Config,
    as_json: bool,
    all_runs: bool,
) -> Result<()> {
    let sm = StateMachine::open(project_root)?;
    let filter_run = if all_runs { None } else { Some(sm.run_id()) };
    let summary = load_metrics_summary(sm.store(), config, filter_run)?;

    if as_json {
        let json = serde_json::to_string_pretty(&summary)
            .map_err(|err| OkspecError::Serialization(err.to_string()))?;
        println!("{json}");
        return Ok(());
    }

    println!(
        "=== Hybrid Proxy Metrics — {} ({}) ===",
        sm.lockfile().project,
        if all_runs { "all runs" } else { "current run" }
    );

    if summary.total_calls == 0 {
        println!("No routing decisions recorded in `.okspec/state.db` yet.");
        println!("Run `okspec next` to generate artifacts and collect telemetry.");
        return Ok(());
    }

    println!("  Total calls         : {}", summary.total_calls);
    println!(
        "  Local vs. BYOK      : {} local ({:.1}%) [fast: {}, strong: {}] | {} BYOK ({:.1}%)",
        summary.local_calls,
        summary.local_percentage,
        summary.local_fast_calls,
        summary.local_strong_calls,
        summary.cloud_byok_calls,
        summary.byok_percentage,
    );
    println!(
        "  Vector KB hit rate  : {}/{} ({:.1}%) [threshold >= {:.2}]",
        summary.kb_hit_count,
        summary.total_calls,
        summary.kb_hit_rate_pct,
        summary.kb_similarity_threshold,
    );
    println!("  Fallbacks triggered : {}", summary.fallback_count);
    println!(
        "  Average latency     : local_fast {} | local_strong {} | cloud_byok {}",
        format_opt_ms(summary.local_fast_avg_latency_ms),
        format_opt_ms(summary.local_strong_avg_latency_ms),
        format_opt_ms(summary.cloud_byok_avg_latency_ms),
    );
    println!(
        "  Total tokens        : {} in + {} out",
        summary.total_prompt_tokens, summary.total_completion_tokens
    );
    println!(
        "  Actual BYOK cost    : ${:.4} USD (current month: ${:.4} / ${:.2} USD)",
        summary.actual_byok_cost_usd, summary.monthly_spent_usd, summary.monthly_budget_usd
    );
    println!(
        "  100% Cloud baseline : ${:.4} USD (ref. ${:.2}/1M in, ${:.2}/1M out)",
        summary.baseline_all_cloud_cost_usd,
        summary.baseline_input_cost_per_1m_usd,
        summary.baseline_output_cost_per_1m_usd
    );
    println!(
        "  Estimated savings   : ${:.4} USD ({:.1}%)",
        summary.estimated_savings_usd, summary.estimated_savings_pct
    );

    let decisions = sm.store().list_routing_decisions(filter_run)?;
    println!("\nRouting decision history:");
    println!(
        "{:<10} {:<13} {:<12} {:<24} {:<6} {:<8} {:<10} FALLBACK",
        "PHASE", "TIER", "PROVIDER", "MODEL", "KB", "LAT(ms)", "COST"
    );
    println!("{}", "-".repeat(96));
    for d in decisions {
        let fb = d.fallback_from.as_deref().unwrap_or("—");
        println!(
            "{:<10} {:<13} {:<12} {:<24} {:<6.2} {:<8} ${:<9.4} {fb}",
            truncate_col(&d.phase, 10),
            d.tier,
            truncate_col(&d.provider, 12),
            truncate_col(&d.model, 24),
            d.kb_top_similarity,
            d.latency_ms,
            d.estimated_cost_usd
        );
    }

    Ok(())
}

fn format_opt_ms(val: Option<f64>) -> String {
    match val {
        Some(ms) => format!("{ms:.0} ms"),
        None => "—".to_string(),
    }
}

fn truncate_col(value: &str, max_chars: usize) -> String {
    if value.chars().count() <= max_chars {
        return value.to_string();
    }
    let mut out: String = value.chars().take(max_chars.saturating_sub(1)).collect();
    out.push('…');
    out
}

/// Executes `okspec ui [--port 7777] [--no-open]` (`REQ-010`, `TASK-016`).
pub async fn cmd_ui(
    project_root: &Path,
    config: &Config,
    port_override: Option<u16>,
    no_open: bool,
) -> Result<()> {
    // Validate workspace initialization upfront so users get an actionable error immediately.
    let sm = StateMachine::open(project_root)?;
    let port = port_override.unwrap_or(config.defaults.ui_port);
    let url = format!("http://{}:{port}", crate::web::DEFAULT_WEB_HOST);

    println!("okspec ui — Embedded Local Web Viewer (100% offline)");
    println!("  Project : {}", sm.lockfile().project);
    println!("  URL     : {url}");
    println!("  Stop    : Ctrl-C");

    if !no_open {
        open_url_in_browser(&url);
    }

    drop(sm);
    crate::web::serve(project_root.to_path_buf(), config.clone(), port).await
}

fn open_url_in_browser(url: &str) {
    let result = if cfg!(target_os = "windows") {
        std::process::Command::new("cmd")
            .args(["/C", "start", "", url])
            .spawn()
    } else if cfg!(target_os = "macos") {
        std::process::Command::new("open").arg(url).spawn()
    } else {
        std::process::Command::new("xdg-open").arg(url).spawn()
    };

    if let Err(err) = result {
        tracing::warn!(url = url, error = %err, "Could not open browser automatically");
    }
}

/// Executes `okspec mcp` (JSON-RPC 2.0 over `stdin`/`stdout`, strictly zero non-JSON output on `stdout`)
/// (`REQ-011`, `ADR-001`, `TASK-017`).
pub fn cmd_mcp(project_root: &Path) -> Result<()> {
    let server = crate::mcp::McpServer::new(project_root.to_path_buf());
    server.serve_stdio()
}

/// Executes `okspec config show` — displays active settings and BYOK env var status without ever printing secrets.
pub fn cmd_config_show(config: &Config, config_path: &Path) -> Result<()> {
    let exists_label = if config_path.exists() {
        "saved on disk"
    } else {
        "not created yet (using built-in defaults)"
    };

    let active_provider_desc = match config
        .defaults
        .default_provider
        .as_deref()
        .map(str::trim)
        .filter(|p| !p.is_empty() && !p.eq_ignore_ascii_case("auto"))
    {
        None => format!(
            "auto (Local-First Hybrid: ollama/{} + optional BYOK)",
            config.local.ollama.strong_model
        ),
        Some(p) if p.eq_ignore_ascii_case("ollama") => format!(
            "ollama (strong: {}, fast: {})",
            config.local.ollama.strong_model, config.local.ollama.fast_model
        ),
        Some(p) if p.eq_ignore_ascii_case("lm_studio") => {
            if let Some(ref lm) = config.local.lm_studio {
                format!("lm_studio (strong: {}, fast: {})", lm.strong_model, lm.fast_model)
            } else {
                "lm_studio (not configured)".to_string()
            }
        }
        Some(byok_key) => {
            if let Some(entry) = config.byok.get(byok_key) {
                let status = if Config::is_env_var_set(&entry.api_key_env) {
                    "key set"
                } else {
                    "key NOT set"
                };
                format!("{byok_key} / {} ({}, {})", entry.model, entry.api_key_env, status)
            } else {
                format!("{byok_key} (not defined in [byok])")
            }
        }
    };

    println!("okspec global configuration");
    println!("  Config file      : {} ({exists_label})", config_path.display());
    println!("  Active provider  : {active_provider_desc}");
    println!("  Privacy mode     : {}", config.defaults.privacy_mode);
    println!("  Monthly budget   : ${:.2} USD", config.defaults.monthly_budget_usd);
    println!("  Default profile  : {}", config.defaults.profile);
    println!("  Web UI port      : {}", config.defaults.ui_port);
    println!(
        "  Editor           : {}",
        config
            .defaults
            .editor
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or("(auto: $VISUAL / $EDITOR / OS default)")
    );
    println!();
    println!("Local providers:");
    println!(
        "  ollama           : {} | strong={} | fast={} | embed={}",
        config.local.ollama.base_url,
        config.local.ollama.strong_model,
        config.local.ollama.fast_model,
        config.local.ollama.embed_model
    );
    if let Some(ref lm) = config.local.lm_studio {
        println!(
            "  lm_studio        : {} | strong={} | fast={}",
            lm.base_url, lm.strong_model, lm.fast_model
        );
    }

    println!();
    println!("Cloud BYOK providers (env vars only, ADR-004):");
    if config.byok.is_empty() {
        println!("  (none configured — run `okspec model` to add Gemini, Claude, OpenRouter, or OpenAI)");
    } else {
        for (name, prov) in &config.byok {
            let enabled = if prov.enabled { "enabled" } else { "disabled" };
            let key_status = if Config::is_env_var_set(&prov.api_key_env) {
                "key set"
            } else {
                "key NOT set"
            };
            println!(
                "  {name:<16} : model={} | env={} [{}] | {enabled}",
                prov.model, prov.api_key_env, key_status
            );
        }
    }

    Ok(())
}

/// Executes `okspec config` (interactive top-level settings menu).
pub async fn cmd_config_interactive(mut config: Config, config_path: &Path) -> Result<()> {
    println!("okspec configuration wizard ({})\n", config_path.display());

    loop {
        let active_label = config
            .defaults
            .default_provider
            .as_deref()
            .unwrap_or("auto (Local-First Hybrid)");
        let menu = vec![
            format!("Provider & model          [current: {active_label}]"),
            format!(
                "Privacy & monthly budget  [current: {}, ${:.2}/mo]",
                config.defaults.privacy_mode, config.defaults.monthly_budget_usd
            ),
            format!(
                "General defaults          [profile: {}, ui port: {}]",
                config.defaults.profile, config.defaults.ui_port
            ),
            "Show full configuration".to_string(),
            "Done (exit)".to_string(),
        ];

        let choice = interactive::prompt_select_index(
            "What would you like to configure?",
            &menu,
            0,
            Some("Use arrow keys + Enter. Changes save automatically to config.toml."),
        )?;

        match choice {
            0 => {
                configure_model_in_place(&mut config, config_path).await?;
                println!();
            }
            1 => {
                configure_privacy_in_place(&mut config, config_path)?;
                println!();
            }
            2 => {
                configure_general_in_place(&mut config, config_path)?;
                println!();
            }
            3 => {
                println!();
                cmd_config_show(&config, config_path)?;
                println!();
            }
            _ => break,
        }
    }

    Ok(())
}

/// Executes `okspec model` / `okspec config model` — interactive provider and model selector.
pub async fn cmd_config_model(mut config: Config, config_path: &Path) -> Result<()> {
    configure_model_in_place(&mut config, config_path).await
}

/// Executes `okspec config privacy` — interactive privacy mode and monthly budget setup.
pub fn cmd_config_privacy(mut config: Config, config_path: &Path) -> Result<()> {
    configure_privacy_in_place(&mut config, config_path)
}

/// Executes `okspec config reset [--yes]` — restores clean Local-First defaults.
pub fn cmd_config_reset(config_path: &Path, yes: bool) -> Result<()> {
    if !yes {
        let confirmed = interactive::prompt_confirm(
            &format!(
                "Reset `{}` to default Local-First settings?",
                config_path.display()
            ),
            false,
        )?;
        if !confirmed {
            println!("Reset cancelled.");
            return Ok(());
        }
    }

    let fresh = Config::default();
    fresh.save_to_path(config_path)?;
    println!("Configuration reset to Local-First defaults: {}", config_path.display());
    Ok(())
}

async fn configure_model_in_place(config: &mut Config, config_path: &Path) -> Result<()> {
    let mut provider_options: Vec<String> = vec![
        "Auto — Local-First Hybrid (Ollama + optional BYOK escalation)".to_string(),
        format!(
            "Local: Ollama ({})",
            config.local.ollama.base_url
        ),
        "Local: LM Studio (OpenAI-compatible localhost)".to_string(),
    ];

    for preset in BUILTIN_BYOK_PRESETS {
        let env_name = config
            .byok
            .get(preset.key)
            .map(|c| c.api_key_env.as_str())
            .unwrap_or(preset.default_api_key_env);
        let key_badge = if Config::is_env_var_set(env_name) {
            "key set"
        } else {
            "key not set"
        };
        let current_model = config
            .byok
            .get(preset.key)
            .map(|c| format!(" — {}", c.model))
            .unwrap_or_default();
        provider_options.push(format!(
            "Cloud BYOK: {} [{}]{}",
            preset.display_name, key_badge, current_model
        ));
    }

    let starting_cursor = match config.defaults.default_provider.as_deref() {
        None | Some("auto") => 0,
        Some("ollama") => 1,
        Some("lm_studio") => 2,
        Some(other) => BUILTIN_BYOK_PRESETS
            .iter()
            .position(|p| p.key.eq_ignore_ascii_case(other))
            .map(|i| i + 3)
            .unwrap_or(0),
    };

    let selected = interactive::prompt_select_index(
        "Select your default LLM provider:",
        &provider_options,
        starting_cursor,
        Some("Use arrow keys + Enter. You can still override per run with `okspec next --provider ...`."),
    )?;

    match selected {
        0 => {
            config.defaults.default_provider = None;
            let edit_ollama = interactive::prompt_confirm(
                "Would you also like to adjust your local Ollama models now?",
                false,
            )?;
            if edit_ollama {
                configure_ollama_models(config).await?;
            }
            config.save_to_path(config_path)?;
            println!(
                "\nSaved! Default provider set to `auto` (Local-First Hybrid) in {}",
                config_path.display()
            );
        }
        1 => {
            configure_ollama_models(config).await?;
            config.defaults.default_provider = Some("ollama".to_string());
            config.save_to_path(config_path)?;
            println!(
                "\nSaved! Default provider: `ollama` (strong: `{}`, fast: `{}`, embed: `{}`) -> {}",
                config.local.ollama.strong_model,
                config.local.ollama.fast_model,
                config.local.ollama.embed_model,
                config_path.display()
            );
        }
        2 => {
            let current_lm = config.local.lm_studio.clone();
            let base_url = interactive::prompt_text_with_default(
                "LM Studio base URL:",
                current_lm
                    .as_ref()
                    .map(|l| l.base_url.as_str())
                    .unwrap_or("http://127.0.0.1:1234/v1"),
                Some("Local OpenAI-compatible server endpoint"),
            )?;
            let strong_model = interactive::prompt_text_with_default(
                "Primary (strong) model identifier:",
                current_lm
                    .as_ref()
                    .map(|l| l.strong_model.as_str())
                    .unwrap_or("qwen2.5-7b-instruct"),
                None,
            )?;
            let fast_model = interactive::prompt_text_with_default(
                "Fast model identifier (clarifications / quick tasks):",
                current_lm
                    .as_ref()
                    .map(|l| l.fast_model.as_str())
                    .unwrap_or(&strong_model),
                None,
            )?;
            config.local.lm_studio = Some(LmStudioConfig {
                base_url,
                fast_model,
                strong_model,
                request_timeout_secs: current_lm.map(|l| l.request_timeout_secs).unwrap_or(180),
            });
            config.defaults.default_provider = Some("lm_studio".to_string());
            config.save_to_path(config_path)?;
            println!(
                "\nSaved! Default provider set to `lm_studio` in {}",
                config_path.display()
            );
        }
        idx => {
            let preset = &BUILTIN_BYOK_PRESETS[idx - 3];
            let current_model = config
                .byok
                .get(preset.key)
                .map(|c| c.model.as_str())
                .unwrap_or(preset.suggested_models[0]);
            let suggestions: Vec<String> = preset
                .suggested_models
                .iter()
                .map(|s| (*s).to_string())
                .collect();

            let chosen_model = interactive::prompt_model_choice(
                &format!("Select model for {}:", preset.display_name),
                &suggestions,
                current_model,
                Some("Pick a curated model or choose 'Custom model name...' to type any model ID"),
            )?;

            let current_env = config
                .byok
                .get(preset.key)
                .map(|c| c.api_key_env.as_str())
                .unwrap_or(preset.default_api_key_env);

            let api_key_env = loop {
                let candidate = interactive::prompt_text_with_default(
                    "Environment variable NAME holding your API key (never paste the secret itself):",
                    current_env,
                    Some("ADR-004: config.toml stores only the env var name, never the literal key"),
                )?;
                let mut probe = config.clone();
                probe.upsert_byok_preset(preset, chosen_model.clone(), candidate.clone());
                match probe.validate() {
                    Ok(()) => break candidate,
                    Err(err) => {
                        println!("Invalid environment variable name: {err}");
                    }
                }
            };

            config.upsert_byok_preset(preset, chosen_model.clone(), api_key_env.clone());

            let set_default = interactive::prompt_confirm(
                &format!("Set `{}` ({chosen_model}) as your default provider for `okspec next`?", preset.key),
                true,
            )?;
            if set_default {
                config.defaults.default_provider = Some(preset.key.to_string());
            }

            if config.defaults.privacy_mode == PrivacyMode::LocalOnly {
                let unlock = interactive::prompt_confirm(
                    "Privacy mode is currently `local_only` (which blocks cloud calls). Switch to `ask_before_cloud`?",
                    true,
                )?;
                if unlock {
                    config.defaults.privacy_mode = PrivacyMode::AskBeforeCloud;
                }
            }

            config.save_to_path(config_path)?;
            println!(
                "\nSaved! Configured `{}` with model `{chosen_model}` -> {}",
                preset.key,
                config_path.display()
            );

            if Config::is_env_var_set(&api_key_env) {
                println!("  API key env `{api_key_env}` : detected (ready to use)");
            } else {
                println!("  API key env `{api_key_env}` : NOT set yet.");
                if cfg!(windows) {
                    println!("  Set it once in PowerShell (then open a new terminal):");
                    println!("    setx {api_key_env} \"YOUR_API_KEY_HERE\"");
                    println!("  Or for the current PowerShell session only:");
                    println!("    $env:{api_key_env} = \"YOUR_API_KEY_HERE\"");
                } else {
                    println!("  Export it in your shell profile (~/.bashrc or ~/.zshrc):");
                    println!("    export {api_key_env}=\"YOUR_API_KEY_HERE\"");
                }
            }
        }
    }

    Ok(())
}

async fn configure_ollama_models(config: &mut Config) -> Result<()> {
    println!("Checking local Ollama models at {}...", config.local.ollama.base_url);
    let detected = match OllamaClient::from_config(&config.local.ollama) {
        Ok(client) => client.list_models().await.unwrap_or_default(),
        Err(_) => Vec::new(),
    };

    let (chat_suggestions, embed_suggestions): (Vec<String>, Vec<String>) = if !detected.is_empty() {
        println!("Found {} installed Ollama model(s).", detected.len());
        let chat: Vec<String> = detected
            .iter()
            .filter(|m| !m.to_ascii_lowercase().contains("embed"))
            .cloned()
            .collect();
        let embeds: Vec<String> = detected
            .iter()
            .filter(|m| m.to_ascii_lowercase().contains("embed"))
            .cloned()
            .collect();
        (
            if chat.is_empty() { detected.clone() } else { chat },
            if embeds.is_empty() {
                vec!["nomic-embed-text".to_string()]
            } else {
                embeds
            },
        )
    } else {
        println!("Ollama is not reachable right now — showing recommended local models.");
        (
            vec![
                "qwen2.5:7b".to_string(),
                "qwen2.5:3b".to_string(),
                "llama3.1:8b".to_string(),
                "mistral:7b".to_string(),
            ],
            vec!["nomic-embed-text".to_string()],
        )
    };

    let strong = interactive::prompt_model_choice(
        "Select primary (strong) Ollama model for SDD generation:",
        &chat_suggestions,
        &config.local.ollama.strong_model,
        Some("Used for drafting G0..G3 artifacts"),
    )?;
    let fast = interactive::prompt_model_choice(
        "Select fast Ollama model for G0 clarification & lightweight tasks:",
        &chat_suggestions,
        &config.local.ollama.fast_model,
        Some("Can be a smaller model (e.g. qwen2.5:3b) or the same as your primary model"),
    )?;
    let embed = interactive::prompt_model_choice(
        "Select Ollama embedding model for Vector KB (~/.okspec/kb.db):",
        &embed_suggestions,
        &config.local.ollama.embed_model,
        Some("Runs on CPU/RAM (num_gpu = 0) to preserve GPU VRAM"),
    )?;

    config.local.ollama.strong_model = strong;
    config.local.ollama.fast_model = fast;
    config.local.ollama.embed_model = embed;
    Ok(())
}

fn configure_privacy_in_place(config: &mut Config, config_path: &Path) -> Result<()> {
    let options = vec![
        "ask_before_cloud — Confirm every external BYOK call with cost preview (Recommended)".to_string(),
        "auto_with_budget — Auto-approve BYOK calls up to the monthly USD budget".to_string(),
        "local_only       — Strictly block all non-localhost traffic (100% offline)".to_string(),
    ];
    let cursor = match config.defaults.privacy_mode {
        PrivacyMode::AskBeforeCloud => 0,
        PrivacyMode::AutoWithBudget => 1,
        PrivacyMode::LocalOnly => 2,
    };

    let picked = interactive::prompt_select_index(
        "Select Cost & Privacy Gate mode (ADR-004):",
        &options,
        cursor,
        None,
    )?;

    config.defaults.privacy_mode = match picked {
        0 => PrivacyMode::AskBeforeCloud,
        1 => PrivacyMode::AutoWithBudget,
        _ => PrivacyMode::LocalOnly,
    };

    if config.defaults.privacy_mode != PrivacyMode::LocalOnly {
        config.defaults.monthly_budget_usd = interactive::prompt_f64_with_default(
            "Monthly BYOK spending cap (USD):",
            config.defaults.monthly_budget_usd,
            Some("Automatic safety ceiling before degrading back to local models"),
        )?;
    }

    config.save_to_path(config_path)?;
    println!(
        "Saved! Privacy mode: `{}` | Monthly budget: `${:.2} USD` -> {}",
        config.defaults.privacy_mode,
        config.defaults.monthly_budget_usd,
        config_path.display()
    );
    Ok(())
}

fn configure_general_in_place(config: &mut Config, config_path: &Path) -> Result<()> {
    let profiles = vec![
        "full — 4 gates (G0 Intent -> G1 Spec -> G2 Architecture/ADRs -> G3 Plan)".to_string(),
        "lite — 2 gates (G1 Spec -> G3 Plan)".to_string(),
    ];
    let profile_cursor = match config.defaults.profile {
        Profile::Full => 0,
        Profile::Lite => 1,
    };
    let picked_profile = interactive::prompt_select_index(
        "Default SDD profile for `okspec init`:",
        &profiles,
        profile_cursor,
        None,
    )?;
    config.defaults.profile = if picked_profile == 0 {
        Profile::Full
    } else {
        Profile::Lite
    };

    config.defaults.ui_port = interactive::prompt_u16_with_default(
        "Default port for `okspec ui` (loopback 127.0.0.1):",
        config.defaults.ui_port,
        None,
    )?;

    let editor_input = interactive::prompt_text_with_default(
        "Editor command for `okspec edit` (leave empty for OS/$EDITOR default):",
        config.defaults.editor.as_deref().unwrap_or(""),
        Some("e.g. `code --wait`, `notepad`, `vim`"),
    )?;
    config.defaults.editor = if editor_input.is_empty() {
        None
    } else {
        Some(editor_input)
    };

    config.save_to_path(config_path)?;
    println!(
        "Saved! Profile: `{}` | UI port: `{}` -> {}",
        config.defaults.profile,
        config.defaults.ui_port,
        config_path.display()
    );
    Ok(())
}

// =============================================================================
// Internal helpers
// =============================================================================

fn print_req_branch(
    req_id: &str,
    req_to_adr: &BTreeMap<String, BTreeSet<String>>,
    req_to_task: &BTreeMap<String, BTreeSet<String>>,
    indent: &str,
) {
    let adrs = req_to_adr
        .get(req_id)
        .map(|s| s.iter().cloned().collect::<Vec<_>>().join(", "))
        .unwrap_or_else(|| "—".to_string());
    let tasks = req_to_task
        .get(req_id)
        .map(|s| s.iter().cloned().collect::<Vec<_>>().join(", "))
        .unwrap_or_else(|| "UNCOVERED".to_string());

    println!("{indent}└─ {req_id} -> ADRs: [{adrs}] -> TASKs: [{tasks}]");
}

fn print_sync_warnings(sync: &crate::domain::state_machine::SyncReport) {
    if sync.is_clean() {
        return;
    }
    if !sync.modified_phases.is_empty() {
        let list: Vec<String> = sync.modified_phases.iter().map(ToString::to_string).collect();
        println!(
            "[SHA-256 Warning] Manual edit detected outside lock in: {} (moved to Draft).",
            list.join(", ")
        );
    }
    if !sync.staled_phases.is_empty() {
        let list: Vec<String> = sync.staled_phases.iter().map(ToString::to_string).collect();
        println!(
            "[Stale Warning] Downstream gates invalidated in cascade: {}.",
            list.join(", ")
        );
    }
}

fn resolve_next_phase(
    sm: &StateMachine,
    explicit: Option<Phase>,
    refresh: bool,
) -> Result<Phase> {
    if let Some(p) = explicit {
        return Ok(p);
    }
    if refresh {
        return sm
            .stale_phases()?
            .into_iter()
            .next()
            .ok_or_else(|| {
                StateError::InvalidTransition {
                    phase: "none".to_string(),
                    from: "clean".to_string(),
                    to: "refresh (no Stale gates to reconcile)".to_string(),
                }
                .into()
            });
    }
    sm.next_actionable_phase()?.ok_or_else(|| {
        StateError::InvalidTransition {
            phase: "all".to_string(),
            from: "approved".to_string(),
            to: "draft (all gates are already approved; specify a phase to reopen)"
                .to_string(),
        }
        .into()
    })
}

fn resolve_review_phase(sm: &StateMachine, explicit: Option<Phase>) -> Result<Phase> {
    if let Some(p) = explicit {
        return Ok(p);
    }
    if let Some(actionable) = sm.next_actionable_phase()? {
        let path = sm.project_root().join(actionable.artifact_rel_path());
        if path.exists() {
            return Ok(actionable);
        }
    }
    // Fall back to the most recent active phase whose file exists on disk.
    for &phase in Phase::for_profile(sm.profile()).iter().rev() {
        if sm.project_root().join(phase.artifact_rel_path()).exists() {
            return Ok(phase);
        }
    }
    Ok(Phase::for_profile(sm.profile())[0])
}
