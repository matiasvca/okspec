//! CLI subcommand handlers (`init`, `next`, `review`, `edit`, `ok`,
//! `status`, `trace`, `export`, `metrics`) (`REQ-001`..`REQ-003`, `REQ-006`, `REQ-008`, `REQ-009`, `ADR-001`).
//!
//! Per `ADR-001`, `src/cli/` is the presentation adapter: it formats terminal output and
//! delegates all state transitions, scanning, linting, prompting, routing, and exporting to core modules.

use crate::cli::interactive;
use crate::config::{Config, PrivacyMode, Profile};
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
                explicit_provider: args.provider.as_deref(),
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

    let mut opts = GenerateOptions::new(
        phase,
        args.model
            .clone()
            .unwrap_or_else(|| config.local.ollama.strong_model.clone()),
    );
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
        args.provider.as_deref(),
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
