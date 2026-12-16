//! Structured SDD phase prompt builders, G0 clarification prompt helpers, and
//! targeted Spec Linter auto-repair prompts (`REQ-003`, `REQ-005`, `ADR-001`).

use crate::config::Profile;
use crate::linter::LintReport;
use crate::proxy::providers::ChatMessage;
use crate::storage::{Phase, ProjectMode};
use chrono::Utc;

/// Context assembled by the workflow engine to render phase prompts deterministically.
#[derive(Debug, Clone)]
pub struct PromptContext {
    pub project_name: String,
    pub phase: Phase,
    pub profile: Profile,
    pub mode: ProjectMode,
    pub upstream_hash: Option<String>,
    pub repo_summary: Option<String>,
    /// Upstream approved artifacts as `(relative_path, full_markdown)`.
    pub upstream_artifacts: Vec<(String, String)>,
    /// Conversational clarification Q&A pairs gathered in `G0` (or brief description).
    pub clarification_qa: Vec<(String, String)>,
    /// Existing draft content when refining (`--feedback`) or reconciling (`--refresh`).
    pub existing_draft: Option<String>,
    /// Explicit human feedback passed via `--feedback`.
    pub feedback: Option<String>,
    /// True when reconciling a `Stale` gate via `--refresh`.
    pub is_refresh: bool,
    /// Optional RAG snippets retrieved from the local vector KB (Milestone 2).
    pub rag_context: Option<String>,
}

/// Builds a concise prompt asking the LLM for 3–5 targeted clarification questions for `G0`.
pub fn build_g0_clarification_prompt(
    project_name: &str,
    initial_idea: &str,
    mode: ProjectMode,
    repo_summary: Option<&str>,
) -> Vec<ChatMessage> {
    let system = "You are an expert Product Owner applying Spec-Driven Development (SDD). \
        Before drafting the G0 (Intent) document, ask 3 to 5 brief, concrete, high-impact questions \
        to clarify: the real problem, technical constraints, success criteria, and explicit Out of Scope boundaries. \
        Return ONLY a numbered list (1., 2., 3., ...), one question per line, with no intro or outro.";

    let mut user = format!(
        "Project: `{project_name}`\nDetected mode: `{mode}`\nInitial user idea:\n{initial_idea}\n"
    );
    if let Some(summary) = repo_summary
        && !summary.trim().is_empty()
    {
        user.push_str("\nExisting repository summary:\n");
        user.push_str(summary);
        user.push('\n');
    }

    vec![ChatMessage::system(system), ChatMessage::user(user)]
}

/// Parses numbered/bulleted clarification questions from an LLM response, falling back to
/// sensible default SDD questions if the response cannot be parsed cleanly.
pub fn parse_clarification_questions(raw: &str) -> Vec<String> {
    let mut questions = Vec::new();
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }

        let cleaned = strip_list_prefix(trimmed);
        if cleaned.len() >= 8 && cleaned.contains('?') {
            questions.push(cleaned.to_string());
        }
        if questions.len() >= 5 {
            break;
        }
    }

    if questions.is_empty() {
        vec![
            "What concrete, measurable problem does this project or change solve?".to_string(),
            "Who is the primary user and what is the most critical end-to-end flow?".to_string(),
            "What technical, runtime, or timeline constraints must be respected?".to_string(),
            "What is explicitly Out of Scope for this version?".to_string(),
        ]
    } else {
        questions
    }
}

/// Builds the structured generation/refinement prompt for an SDD gate phase (`G0..G3`).
pub fn build_phase_prompt(ctx: &PromptContext) -> Vec<ChatMessage> {
    let today = Utc::now().format("%Y-%m-%d").to_string();
    let system = phase_system_prompt(ctx, &today);
    let user = phase_user_prompt(ctx);
    vec![ChatMessage::system(system), ChatMessage::user(user)]
}

/// Builds a focused auto-repair prompt sending ONLY the exact Spec Linter diagnostics
/// and the broken draft so the LLM repairs structural defects within bounded retries (`REQ-005`).
pub fn build_repair_prompt(
    phase: Phase,
    broken_markdown: &str,
    lint_report: &LintReport,
    attempt: u8,
    max_retries: u8,
) -> Vec<ChatMessage> {
    let system = "You are a strict SDD Markdown artifact corrector. \
        Your sole task is to fix ALL errors reported by the deterministic Spec Linter \
        while preserving technical content, language, and existing stable IDs. \
        OUTPUT RULES:\n\
        1. Return ONLY the complete corrected Markdown document starting on line 1 with `---`.\n\
        2. Close the YAML frontmatter block with a `---` line IMMEDIATELY after the last YAML field (e.g. `created_at`), NEVER at the end of the file.\n\
        3. Do NOT wrap the response in ```markdown fences.\n\
        4. Do NOT add commentary, explanations, or greetings before or after the document.";

    let diagnostics = lint_report.format_for_repair_prompt();
    let user = format!(
        "Phase: `{phase}` | Auto-repair attempt {attempt}/{max_retries}\n\n\
         ### Exact errors reported by Spec Linter\n\
         {diagnostics}\n\n\
         ### Current draft with errors\n\
         {broken_markdown}\n\n\
         Return the complete corrected Markdown document starting directly with `---`."
    );

    vec![ChatMessage::system(system), ChatMessage::user(user)]
}

/// Strips a single outer Markdown code fence (e.g. ```` ```markdown ... ``` ````) if a local LLM
/// wrapped the entire artifact response inside one, without touching internal Mermaid fences.
pub fn strip_outer_markdown_fence(raw: &str) -> String {
    let trimmed = raw.trim();
    let Some(first_newline) = trimmed.find('\n') else {
        return trimmed.to_string();
    };

    let first_line = trimmed[..first_newline].trim();
    let is_outer_md_fence = first_line == "```"
        || first_line.eq_ignore_ascii_case("```markdown")
        || first_line.eq_ignore_ascii_case("```md")
        || first_line.eq_ignore_ascii_case("```yaml");

    if !is_outer_md_fence {
        return trimmed.to_string();
    }

    let rest = &trimmed[first_newline + 1..];
    if let Some(stripped) = rest.strip_suffix("\n```") {
        return stripped.trim().to_string();
    }
    if let Some(stripped) = rest.strip_suffix("\r\n```") {
        return stripped.trim().to_string();
    }

    trimmed.to_string()
}

fn phase_system_prompt(ctx: &PromptContext, today: &str) -> String {
    let upstream_hash_line = match &ctx.upstream_hash {
        Some(hash) => format!("upstream_hash: {hash}\n"),
        None => String::new(),
    };

    let common_rules = "CRITICAL OUTPUT RULES:\n\
        - Return ONLY the final Markdown document starting on line 1 with `---` (YAML frontmatter).\n\
        - Close the YAML frontmatter with a `---` line IMMEDIATELY after the last YAML field (e.g. `created_at`) before the first `#` heading — NEVER place the closing `---` at the end of the file.\n\
        - Do NOT wrap the document in ```markdown fences.\n\
        - Use strict 3-digit IDs: `INT-001`, `REQ-001`, `NFR-001`, `ADR-001`, `TASK-001` with no duplicates.\n";

    match ctx.phase {
        Phase::G0Intent => format!(
            "You are a senior Product Owner applying Spec-Driven Development (SDD).\n\
             Write the artifact `docs/sdd/00-intent.md` (Gate G0 — Intent) in clear, concise English.\n\
             {common_rules}\
             Required YAML frontmatter (preserving both `---` lines exactly):\n\
             ---\n\
             id: INT-001\n\
             project: {}\n\
             phase: g0_intent\n\
             profile: {}\n\
             mode: {}\n\
             status: draft\n\
             version: 1\n\
             created_at: {today}\n\
             ---\n\n\
             Required structure:\n\
             1. Problem statement and context.\n\
             2. Root goals declared as bullets `- **`INT-001`** — ...`, `- **`INT-002`** — ...`.\n\
             3. Target users/scenarios, technical constraints, and success metrics (use plain bullets; in G0 use ONLY `INT-NNN` IDs — do NOT declare `REQ-NNN`, `NFR-NNN`, or `ADR-NNN`).\n\
             4. Required non-empty level-2 section `## Out of Scope` with plain bullets (no `ADR-NNN` prefixes).",
            ctx.project_name, ctx.profile, ctx.mode
        ),
        Phase::G1Spec => {
            let lite_note = if ctx.profile == Profile::Lite {
                "Lite mode (`--lite`): start with a brief `## 0. Mini-Intent & Context` section summarizing the problem and goals.\n"
            } else {
                "Include `derived_from:` in frontmatter citing only real `INT-NNN` IDs from G0.\n"
            };
            format!(
                "You are a senior Requirements Engineer applying Spec-Driven Development (SDD).\n\
                 Write the artifact `docs/sdd/01-spec.md` (Gate G1 — Formal Specification) in clear, concise English.\n\
                 {common_rules}\
                 {lite_note}\
                 Required YAML frontmatter:\n\
                 ---\n\
                 id: SPEC-001\n\
                 project: {}\n\
                 phase: g1_spec\n\
                 profile: {}\n\
                 mode: {}\n\
                 status: draft\n\
                 {upstream_hash_line}\
                 version: 1\n\
                 created_at: {today}\n\
                 ---\n\n\
                 Strict rules for every functional requirement:\n\
                 - Declare each requirement with heading `### `REQ-001` — Title` (sequential, no duplicates).\n\
                 - REQUIRED (LINT-003 Connextra): every `REQ-NNN` must include a User Story matching `**As a** <role>, **I want** <capability>, **so that** <benefit>`.\n\
                 - REQUIRED (LINT-004): every `REQ-NNN` must include at least one acceptance criterion in `**Given** ..., **When** ..., **Then** ...` format.\n\
                 - Include non-functional requirements `- **`NFR-001`** — ...` where applicable.\n\
                 - REQUIRED (LINT-005): non-empty `## Out of Scope` section.",
                ctx.project_name, ctx.profile, ctx.mode
            )
        }
        Phase::G2Arch => format!(
            "You are a senior Software Architect applying Spec-Driven Development (SDD).\n\
             Write the artifact `docs/sdd/02-architecture.md` (Gate G2 — Architecture Design) in clear, concise English.\n\
             {common_rules}\
             Required YAML frontmatter:\n\
             ---\n\
             id: ARCH-001\n\
             project: {}\n\
             phase: g2_arch\n\
             profile: {}\n\
             mode: {}\n\
             status: draft\n\
             derived_from:\n\
               - REQ-001\n\
             {upstream_hash_line}\
             version: 1\n\
             created_at: {today}\n\
             ---\n\n\
             Content requirements:\n\
             - Cite only real `REQ-NNN` and `NFR-NNN` IDs declared in `G1`.\n\
             - Include at least one valid, properly closed Mermaid diagram (`flowchart TD`, `sequenceDiagram`, `stateDiagram-v2`, or `erDiagram`).\n\
             - Define modules, internal contracts, data model, and an index of `ADR-001`..`ADR-NNN` decisions.\n\
             - Stay strictly consistent with G1 `Out of Scope`.",
            ctx.project_name, ctx.profile, ctx.mode
        ),
        Phase::G3Plan => format!(
            "You are a senior Tech Lead applying Spec-Driven Development (SDD).\n\
             Write the artifact `docs/sdd/03-plan.md` (Gate G3 — Execution Plan) in clear, concise English.\n\
             {common_rules}\
             Required YAML frontmatter:\n\
             ---\n\
             id: PLAN-001\n\
             project: {}\n\
             phase: g3_plan\n\
             profile: {}\n\
             mode: {}\n\
             status: draft\n\
             derived_from:\n\
               - REQ-001\n\
             {upstream_hash_line}\
             version: 1\n\
             created_at: {today}\n\
             ---\n\n\
             Strict plan rules:\n\
             - Declare each atomic task with heading `### `TASK-001` — Title` (sequential, no duplicates).\n\
             - REQUIRED (LINT-006): EVERY `REQ-NNN` declared in `G1` must be explicitly covered in at least one `TASK-NNN` section (e.g. `- **Covers:** `REQ-001` | **ADRs:** `ADR-001``).\n\
             - Do NOT invent `REQ-NNN` or `ADR-NNN` IDs that do not exist in upstream gates.\n\
             - Include dependencies, concrete files, and an automated verification criterion for each task.",
            ctx.project_name, ctx.profile, ctx.mode
        ),
    }
}

fn phase_user_prompt(ctx: &PromptContext) -> String {
    let mut out = String::new();
    out.push_str(&format!(
        "Project: `{}` | Phase: `{}` | Profile: `{}` | Mode: `{}`\n",
        ctx.project_name, ctx.phase, ctx.profile, ctx.mode
    ));

    if let Some(ref summary) = ctx.repo_summary
        && !summary.trim().is_empty()
    {
        out.push_str("\n## Scanned Repository Context\n");
        out.push_str(summary);
        out.push('\n');
    }

    if let Some(ref rag) = ctx.rag_context
        && !rag.trim().is_empty()
    {
        out.push_str("\n## Reusable Knowledge from Personal KB (Approved Patterns/ADRs)\n");
        out.push_str(rag);
        out.push('\n');
    }

    if !ctx.clarification_qa.is_empty() {
        out.push_str("\n## Developer Clarifications\n");
        for (q, a) in &ctx.clarification_qa {
            out.push_str(&format!("- **Question:** {q}\n  **Answer:** {a}\n"));
        }
    }

    if !ctx.upstream_artifacts.is_empty() {
        out.push_str("\n## Approved Upstream Gate Artifacts (Source of Truth)\n");
        for (path, content) in &ctx.upstream_artifacts {
            out.push_str(&format!("\n### File: `{path}`\n{content}\n"));
        }
    }

    if ctx.is_refresh {
        out.push_str(
            "\n## Reconciliation Mode (`--refresh` on `Stale` gate)\n\
             An upstream gate was modified and re-approved. Update this artifact to reconcile it \
             with the new upstream source of truth, preserving still-valid stable IDs and updating `upstream_hash`.\n",
        );
    }

    if let Some(ref draft) = ctx.existing_draft
        && !draft.trim().is_empty()
    {
        out.push_str("\n## Current Draft (Preserve stable IDs when refining)\n");
        out.push_str(draft);
        out.push('\n');
    }

    if let Some(ref fb) = ctx.feedback
        && !fb.trim().is_empty()
    {
        out.push_str(&format!(
            "\n## Developer Feedback (`--feedback`)\n\
             Apply this adjustment precisely while preserving stable IDs and all Spec Linter rules:\n\
             {fb}\n"
        ));
    }

    out.push_str("\nGenerate the complete Markdown document now starting directly with `---`.");
    out
}

fn strip_list_prefix(line: &str) -> &str {
    let trimmed = line.trim();
    if let Some(rest) = trimmed
        .strip_prefix("- ")
        .or_else(|| trimmed.strip_prefix("* "))
        .or_else(|| trimmed.strip_prefix("• "))
    {
        return rest.trim();
    }

    // Handle `1. Question?` or `1) Question?`
    let digit_len = trimmed.bytes().take_while(|b| b.is_ascii_digit()).count();
    if digit_len > 0 {
        let after_digits = &trimmed[digit_len..];
        if let Some(rest) = after_digits
            .strip_prefix(". ")
            .or_else(|| after_digits.strip_prefix(") "))
            .or_else(|| after_digits.strip_prefix(": "))
        {
            return rest.trim();
        }
    }

    trimmed
}
