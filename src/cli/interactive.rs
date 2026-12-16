//! Interactive terminal prompts (`inquire`) and `$EDITOR` launcher (`REQ-003`, `ADR-001`).
//!
//! Per `ADR-001`, `inquire` is used **exclusively** inside `src/cli/`.

use crate::error::{OkspecError, Result};
use crate::kb::PromotionCandidate;
use crate::proxy::guard::CloudApprovalPrompt;
use crate::storage::Phase;
use inquire::{Confirm, MultiSelect, Text};
use std::env;
use std::path::Path;
use std::process::Command;

/// Prompts the developer for a brief project/feature description at `G0` (or `--lite` `G1`).
pub fn prompt_initial_idea(project_name: &str) -> Result<String> {
    let answer = Text::new(&format!(
        "Briefly describe the idea or requirement for `{project_name}`:"
    ))
    .with_help_message("e.g. 'Offline Rust CLI for managing SDD specs with Ollama and SQLite'")
    .prompt()
    .map_err(|err| OkspecError::Serialization(format!("Interactive input cancelled: {err}")))?;

    Ok(answer.trim().to_string())
}

/// Guides the developer through short `G0` clarification questions (`REQ-003`).
pub fn prompt_clarification_answers(questions: &[String]) -> Result<Vec<(String, String)>> {
    let mut qa = Vec::with_capacity(questions.len());
    for (idx, question) in questions.iter().enumerate() {
        let prompt = format!("[{}/{}] {question}", idx + 1, questions.len());
        let answer = Text::new(&prompt)
            .with_help_message("Press Enter to skip this question")
            .prompt()
            .map_err(|err| {
                OkspecError::Serialization(format!("Interactive input cancelled: {err}"))
            })?;

        let trimmed = answer.trim();
        if !trimmed.is_empty() {
            qa.push((question.clone(), trimmed.to_string()));
        }
    }
    Ok(qa)
}

/// Asks for explicit Human-in-the-Loop confirmation before sealing a gate with `SHA-256`.
pub fn confirm_gate_approval(phase: Phase, artifact_rel_path: &str) -> Result<bool> {
    Confirm::new(&format!(
        "Approve and seal Gate `{phase}` ({artifact_rel_path}) with SHA-256?"
    ))
    .with_default(true)
    .prompt()
    .map_err(|err| OkspecError::Serialization(format!("Confirmation cancelled: {err}")))
}

/// Interactive Cost & Privacy Gate confirmation before calling a non-local BYOK provider (`ADR-004`).
pub fn confirm_cloud_escalation(provider: &str, model: &str, reason: &str) -> Result<bool> {
    Confirm::new(&format!(
        "[Cost & Privacy Gate] Context will be sent to external provider `{provider}` ({model}). Reason: {reason}. Approve cloud escalation?"
    ))
    .with_default(false)
    .prompt()
    .map_err(|err| OkspecError::Serialization(format!("Confirmation cancelled: {err}")))
}

/// Interactive Cost & Privacy Gate confirmation driven by [`CloudApprovalPrompt`] (`ADR-004`, `REQ-009`).
///
/// Defaults to `false` if the developer cancels or declines.
pub fn confirm_cloud_prompt(prompt: &CloudApprovalPrompt) -> bool {
    let detail = format!(
        "{} | est. cost ~${:.4} USD | spent this month ${:.4} / ${:.2} USD",
        prompt.reason,
        prompt.estimated_cost_usd,
        prompt.spent_this_month_usd,
        prompt.monthly_budget_usd,
    );
    confirm_cloud_escalation(&prompt.provider, &prompt.model, &detail).unwrap_or(false)
}

/// Interactive multi-select Knowledge Promotion prompt shown after approving `G1` or `G2` (`REQ-008`).
///
/// Returns the selected indices into `candidates` (empty `Vec` if the developer skips promotion).
pub fn prompt_kb_promotion_selection(candidates: &[PromotionCandidate]) -> Result<Vec<usize>> {
    if candidates.is_empty() {
        return Ok(Vec::new());
    }

    let options: Vec<String> = candidates
        .iter()
        .enumerate()
        .map(|(i, c)| format!("{}: {}", i + 1, c.display_label()))
        .collect();

    let picked = MultiSelect::new(
        "Which approved ADRs or patterns would you like to promote to your global Vector KB (~/.okspec/kb.db)?",
        options.clone(),
    )
    .with_help_message("Space to select, Enter to confirm (leave empty to skip)")
    .prompt()
    .map_err(|err| OkspecError::Serialization(format!("Promotion selection cancelled: {err}")))?;

    let mut indices = Vec::with_capacity(picked.len());
    for label in picked {
        if let Some(idx) = options.iter().position(|opt| opt == &label) {
            indices.push(idx);
        }
    }
    Ok(indices)
}

/// Resolves the preferred editor command (`config.defaults.editor` -> `$VISUAL` -> `$EDITOR` -> OS fallback)
/// and opens `file_path`, blocking until the editor exits (`REQ-003`).
pub fn open_in_editor(file_path: &Path, configured_editor: Option<&str>) -> Result<()> {
    let editor_cmd = resolve_editor_command(configured_editor);
    let mut parts = split_command_line(&editor_cmd);
    if parts.is_empty() {
        return Err(OkspecError::Serialization(
            "Could not determine a valid editor command".to_string(),
        ));
    }

    let program = parts.remove(0);
    let status = Command::new(&program)
        .args(&parts)
        .arg(file_path)
        .status()
        .map_err(|err| OkspecError::io_with_path(file_path, err))?;

    if !status.success() {
        return Err(OkspecError::Serialization(format!(
            "Editor '{program}' exited with status code {:?}",
            status.code()
        )));
    }

    Ok(())
}

/// Determines the editor command line honoring config override, `$VISUAL`, `$EDITOR`, and OS default.
pub fn resolve_editor_command(configured_editor: Option<&str>) -> String {
    if let Some(ed) = configured_editor.map(str::trim).filter(|s| !s.is_empty()) {
        return ed.to_string();
    }
    if let Ok(ed) = env::var("VISUAL")
        && !ed.trim().is_empty()
    {
        return ed.trim().to_string();
    }
    if let Ok(ed) = env::var("EDITOR")
        && !ed.trim().is_empty()
    {
        return ed.trim().to_string();
    }

    if cfg!(windows) {
        "notepad".to_string()
    } else {
        "vi".to_string()
    }
}

fn split_command_line(cmd: &str) -> Vec<String> {
    let mut parts = Vec::new();
    let mut current = String::new();
    let mut in_quotes = false;

    for ch in cmd.chars() {
        match ch {
            '"' => in_quotes = !in_quotes,
            c if c.is_whitespace() && !in_quotes => {
                if !current.is_empty() {
                    parts.push(std::mem::take(&mut current));
                }
            }
            c => current.push(c),
        }
    }
    if !current.is_empty() {
        parts.push(current);
    }
    parts
}
