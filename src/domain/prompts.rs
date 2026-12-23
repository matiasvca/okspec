//! Structured SDD phase prompt builders, G0 clarification prompt helpers, and
//! targeted Spec Linter auto-repair prompts (`REQ-003`, `REQ-005`, `ADR-001`).

use crate::config::Profile;
use crate::domain::artifact::{ArtifactId, split_frontmatter};
use crate::linter::LintReport;
use crate::proxy::providers::ChatMessage;
use crate::storage::{Phase, ProjectMode};
use chrono::Utc;
use std::collections::BTreeSet;
use std::path::Path;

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
        while preserving technical content and valid primary IDs. \
        FIX RECIPES BY RULE:\n\
        - LINT-001 (Frontmatter): Put the closing `---` immediately after the last YAML field (e.g. `created_at`), never at EOF, and keep all required fields.\n\
        - LINT-002 (Duplicate ID): Remove the repeated ID prefix (e.g. `- **INT-001** — `) from secondary/duplicate bullets so they become plain bullets (`- ...`). Keep each ID declared ONLY ONCE in its primary section (e.g. `## Root Goals` in G0).\n\
        - LINT-002 (Malformed ID): Use exact 3-digit IDs (`INT-001`, `REQ-001`, `NFR-001`, `ADR-001`, `TASK-001`).\n\
        - LINT-003 / LINT-004: Ensure every `REQ-NNN` includes `**As a** ..., **I want** ..., **so that** ...` and at least one `**Given** ..., **When** ..., **Then** ...`.\n\
        - LINT-005 (Out of Scope): Include a non-empty `## Out of Scope` section with plain bullets (no ID prefixes).\n\
        OUTPUT RULES:\n\
        1. Return ONLY the complete corrected Markdown document starting on line 1 with `---`.\n\
        2. Line numbers in the diagnostics are 1-based line numbers in the full document below.\n\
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

/// Applies safe, deterministic post-processing to raw LLM output for a given SDD phase:
/// 1. Always strips a stray outer ```` ```markdown ... ``` ```` fence if present.
/// 2. Repairs an unclosed YAML frontmatter block where a model omitted the closing `---`
///    before the first Markdown heading (and removes any stray trailing `---` at EOF).
/// 3. Strips any accidental echoed upstream reference block (`## Approved Upstream Gate Artifacts`
///    / `### File: docs/sdd/...`) before the real artifact body on downstream phases.
/// 4. For `Phase::G0Intent`:
///    - Strips accidental leading ID prefixes (`- **INT-001** — ...`) from secondary sections
///      (`Target Users`, `Technical Constraints`, `Out of Scope`) or duplicated bullets.
///    - Ensures plain bullets inside `## Root Goals` receive sequential `- **`INT-NNN`** — ...`
///      IDs when the model omitted them so root traceability is never lost.
pub fn normalize_llm_artifact(phase: Phase, raw: &str) -> String {
    let stripped = strip_outer_markdown_fence(raw);
    let frontmatter_fixed = repair_unclosed_frontmatter(&stripped);
    match phase {
        Phase::G0Intent => sanitize_g0_markdown(&frontmatter_fixed),
        Phase::G1Spec | Phase::G2Arch | Phase::G3Plan => {
            strip_echoed_upstream_reference_block(&frontmatter_fixed)
        }
    }
}

/// Deterministically closes a YAML frontmatter block if a model started the document with `---`
/// and jumped straight into a Markdown heading (`# `, `## `, `### `) without emitting the closing
/// `---` delimiter (often placing a stray `---` at the very end of the file instead).
fn repair_unclosed_frontmatter(markdown: &str) -> String {
    let lines: Vec<&str> = markdown.lines().collect();
    if lines.is_empty() || lines[0].trim() != "---" {
        return markdown.to_string();
    }

    // Scan after opening `---` to see whether a proper closing `---` appears before any heading.
    let mut closing_idx: Option<usize> = None;
    let mut first_heading_idx: Option<usize> = None;
    for (idx, line) in lines.iter().enumerate().skip(1) {
        let trimmed = line.trim();
        if trimmed == "---" {
            closing_idx = Some(idx);
            break;
        }
        if trimmed.starts_with("# ") || trimmed.starts_with("## ") || trimmed.starts_with("### ") {
            first_heading_idx = Some(idx);
            break;
        }
    }

    let mut rebuilt: Vec<&str> = if let (None, Some(heading_idx)) = (closing_idx, first_heading_idx)
    {
        // Find last non-empty YAML line before the heading so `---` sits right after it.
        let last_yaml_idx = lines[1..heading_idx]
            .iter()
            .rposition(|l| !l.trim().is_empty())
            .map(|rel| rel + 1);
        let Some(last_yaml) = last_yaml_idx else {
            return markdown.to_string();
        };

        let mut out = Vec::with_capacity(lines.len() + 2);
        out.extend_from_slice(&lines[..=last_yaml]);
        out.push("---");
        out.push("");
        out.extend_from_slice(&lines[heading_idx..]);
        out
    } else {
        lines
    };

    // Strip a stray trailing `---` horizontal rule at the very end of the document.
    while rebuilt.last().is_some_and(|l| l.trim().is_empty()) {
        rebuilt.pop();
    }
    if rebuilt.len() > 3 && rebuilt.last().is_some_and(|l| l.trim() == "---") {
        rebuilt.pop();
        while rebuilt.last().is_some_and(|l| l.trim().is_empty()) {
            rebuilt.pop();
        }
    }

    rebuilt.join("\n")
}

fn sanitize_g0_markdown(markdown: &str) -> String {
    let Ok((_, body)) = split_frontmatter(markdown, Path::new("<g0.md>")) else {
        return markdown.to_string();
    };

    let body_byte_offset = (body.as_ptr() as usize).saturating_sub(markdown.as_ptr() as usize);
    let prefix = &markdown[..body_byte_offset];
    let trailing_newline = body.ends_with('\n');

    // First pass: check whether `## Root Goals` already has at least one declared `INT-NNN` bullet.
    let root_goals_already_has_int_id = root_goals_section_has_int_id(body);

    let mut seen_ids: BTreeSet<String> = BTreeSet::new();
    let mut in_code_fence = false;
    let mut in_secondary_section = false;
    let mut in_root_goals_section = false;
    let mut next_root_goal_num: usize = 1;
    let mut out_lines: Vec<String> = Vec::new();
    let mut changed = false;

    for raw_line in body.lines() {
        let trimmed = raw_line.trim();

        if trimmed.starts_with("```") {
            in_code_fence = !in_code_fence;
            out_lines.push(raw_line.to_string());
            continue;
        }

        if in_code_fence {
            out_lines.push(raw_line.to_string());
            continue;
        }

        if let Some(h2) = trimmed.strip_prefix("## ") {
            let lower = h2.to_ascii_lowercase();
            in_root_goals_section = is_g0_root_goals_section(&lower);
            in_secondary_section = !in_root_goals_section && is_g0_secondary_section(&lower);
            out_lines.push(raw_line.to_string());
            continue;
        }

        let indent_len = raw_line.len() - raw_line.trim_start().len();
        let indent = &raw_line[..indent_len];
        let rest_trimmed = &raw_line[indent_len..];

        let bullet = if let Some(after) = rest_trimmed.strip_prefix("- ") {
            Some(('-', after))
        } else if let Some(after) = rest_trimmed.strip_prefix("* ") {
            Some(('*', after))
        } else {
            None
        };

        if let Some((bullet_char, after_bullet)) = bullet {
            if let Some((id_raw, remainder)) = strip_leading_id_prefix_from_bullet(after_bullet) {
                let should_strip = in_secondary_section
                    || seen_ids.contains(&id_raw)
                    || !id_raw.starts_with("INT-");
                if should_strip {
                    out_lines.push(format!("{indent}{bullet_char} {remainder}"));
                    changed = true;
                    continue;
                }
                seen_ids.insert(id_raw);
            } else if in_root_goals_section
                && !root_goals_already_has_int_id
                && indent.is_empty()
                && !after_bullet.trim().is_empty()
            {
                let assigned = format!("INT-{next_root_goal_num:03}");
                next_root_goal_num += 1;
                seen_ids.insert(assigned.clone());
                out_lines.push(format!(
                    "{bullet_char} **`{assigned}`** — {}",
                    after_bullet.trim()
                ));
                changed = true;
                continue;
            }
        }

        out_lines.push(raw_line.to_string());
    }

    if !changed {
        return markdown.to_string();
    }

    let mut result = String::with_capacity(markdown.len() + 64);
    result.push_str(prefix);
    result.push_str(&out_lines.join("\n"));
    if trailing_newline {
        result.push('\n');
    }
    result
}

fn root_goals_section_has_int_id(body: &str) -> bool {
    let mut in_fence = false;
    let mut in_root_goals = false;
    for raw_line in body.lines() {
        let trimmed = raw_line.trim();
        if trimmed.starts_with("```") {
            in_fence = !in_fence;
            continue;
        }
        if in_fence {
            continue;
        }
        if let Some(h2) = trimmed.strip_prefix("## ") {
            in_root_goals = is_g0_root_goals_section(&h2.to_ascii_lowercase());
            continue;
        }
        if in_root_goals
            && let Some(after) = trimmed
                .strip_prefix("- ")
                .or_else(|| trimmed.strip_prefix("* "))
            && let Some((id_raw, _)) = strip_leading_id_prefix_from_bullet(after)
            && id_raw.starts_with("INT-")
        {
            return true;
        }
    }
    false
}

fn is_g0_root_goals_section(lower_heading: &str) -> bool {
    lower_heading.contains("root goal")
        || lower_heading.contains("objetivos principales")
        || lower_heading.contains("objetivos raíz")
        || lower_heading.contains("objetivos raiz")
}

/// Removes an echoed upstream reference block (e.g. `## Approved Upstream Gate Artifacts` or
/// `### File: docs/sdd/...` followed by an embedded `---` YAML header) if a model accidentally
/// copied the prompt's reference input section into the start of a downstream artifact body.
fn strip_echoed_upstream_reference_block(markdown: &str) -> String {
    let Ok((_, body)) = split_frontmatter(markdown, Path::new("<downstream.md>")) else {
        return markdown.to_string();
    };

    let body_byte_offset = (body.as_ptr() as usize).saturating_sub(markdown.as_ptr() as usize);
    let prefix = &markdown[..body_byte_offset];
    let trailing_newline = body.ends_with('\n');
    let lines: Vec<&str> = body.lines().collect();

    let first_non_empty = match lines.iter().position(|l| !l.trim().is_empty()) {
        Some(idx) => idx,
        None => return markdown.to_string(),
    };

    let first_lower = lines[first_non_empty].trim().to_ascii_lowercase();
    let is_echoed_header = first_lower.starts_with("## approved upstream gate artifacts")
        || first_lower.starts_with("=== reference input")
        || first_lower.starts_with("<upstream_artifact")
        || (first_lower.starts_with("### file:") && first_lower.contains("docs/sdd/"));

    if !is_echoed_header {
        return markdown.to_string();
    }

    // Advance past the echoed reference block until the next real top-level `# ` / `## ` heading
    // that is not itself part of the echoed upstream reference scaffolding.
    let mut resume_idx = None;
    for (idx, line) in lines.iter().enumerate().skip(first_non_empty + 1) {
        let trimmed = line.trim();
        let lower = trimmed.to_ascii_lowercase();
        if lower.starts_with("=== end reference input") || lower == "</upstream_artifact>" {
            resume_idx = Some(idx + 1);
            continue;
        }
        if (trimmed.starts_with("# ") || trimmed.starts_with("## "))
            && !lower.starts_with("## approved upstream gate artifacts")
        {
            resume_idx = Some(idx);
            break;
        }
    }

    let Some(start) = resume_idx else {
        return markdown.to_string();
    };
    if start >= lines.len() {
        return markdown.to_string();
    }

    let kept = lines[start..].join("\n");
    let mut result = String::with_capacity(prefix.len() + kept.len() + 2);
    result.push_str(prefix);
    if !prefix.ends_with("\n\n") {
        result.push('\n');
    }
    result.push_str(kept.trim_start_matches('\n'));
    if trailing_newline {
        result.push('\n');
    }
    result
}

fn is_g0_secondary_section(lower_heading: &str) -> bool {
    let secondary_markers = [
        "out of scope",
        "fuera de alcance",
        "target user",
        "usuario",
        "scenario",
        "escenario",
        "constraint",
        "restricc",
        "metric",
        "métric",
        "limitac",
        "success criteria",
        "criterios de éxito",
        "problem statement",
        "context",
        "contexto",
    ];
    secondary_markers
        .iter()
        .any(|marker| lower_heading.contains(marker))
}

/// If `after_bullet` starts with a traceable ID prefix (such as `**INT-001** — text`,
/// ``**`INT-001`** — text``, `` `INT-001`: text ``, or `INT-001 - text`), returns
/// `Some((id_raw, remainder))` when non-empty descriptive text remains after the prefix.
fn strip_leading_id_prefix_from_bullet(after_bullet: &str) -> Option<(String, &str)> {
    let trimmed = after_bullet.trim_start();
    let after_open = trimmed.trim_start_matches(['*', '_', '`', '[', '(']);
    let token_end = after_open
        .find(|c: char| !(c.is_ascii_alphanumeric() || c == '-'))
        .unwrap_or(after_open.len());
    let token = &after_open[..token_end];
    let id = ArtifactId::parse(token)?;

    let mut rest = &after_open[token_end..];
    rest = rest.trim_start_matches(['*', '_', '`', ']', ')']);
    rest = rest.trim_start();

    // Strip a single optional separator (`—`, `–`, `-`, `:`) after the ID.
    if let Some(after_sep) = rest
        .strip_prefix('—')
        .or_else(|| rest.strip_prefix('–'))
        .or_else(|| rest.strip_prefix('-'))
        .or_else(|| rest.strip_prefix(':'))
    {
        rest = after_sep.trim_start();
    }

    if rest.is_empty() {
        return None;
    }

    Some((id.raw, rest))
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
        - NEVER copy, echo, or embed upstream reference artifacts or their YAML frontmatter into your output.\n\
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
             STRICT SECTION TEMPLATE (use these exact 5 level-2 headings):\n\
             ## Problem Statement and Context\n\
             <Short paragraph describing the problem and context — no IDs here.>\n\n\
             ## Root Goals\n\
             - **`INT-001`** — <first unique root goal>\n\
             - **`INT-002`** — <second unique root goal>\n\
             (Declare 2 to 5 unique sequential `INT-NNN` bullets ONLY in `## Root Goals`.)\n\n\
             ## Target Users and Scenarios\n\
             - <plain bullet with NO ID prefix>\n\n\
             ## Technical Constraints and Success Metrics\n\
             - <plain bullet with NO ID prefix>\n\n\
             ## Out of Scope\n\
             - <plain bullet with NO ID prefix>\n\n\
             CRITICAL ID RULES FOR G0:\n\
             - ONLY bullets inside `## Root Goals` may start with `- **`INT-NNN`** — ...`.\n\
             - NEVER put `INT-NNN`, `REQ-NNN`, `NFR-NNN`, `ADR-NNN`, or `TASK-NNN` at the start of any bullet in `## Target Users and Scenarios`, `## Technical Constraints and Success Metrics`, or `## Out of Scope`.\n\
             - NEVER declare or repeat the same `INT-NNN` ID twice anywhere in the document.\n\
             - WRONG inside secondary sections: `- **INT-001** — <description>`\n\
             - CORRECT inside secondary sections: `- <description>`",
            ctx.project_name, ctx.profile, ctx.mode
        ),
        Phase::G1Spec => {
            let (derived_from_yaml, derived_from_req_line, extra_rules, lite_section) =
                if ctx.profile == Profile::Lite {
                    (
                        "",
                        "",
                        "- Lite mode (`--lite`): start with `## Mini-Intent and Context` summarizing the problem and goals.\n",
                        "## Mini-Intent and Context\n\
                         <Short summary of the problem and primary goal.>\n\n",
                    )
                } else {
                    (
                        "derived_from:\n  - INT-001\n",
                        "- **Derived from:** `<real INT-NNN ID from G0>`\n",
                        "- In `derived_from:` (frontmatter) and `- **Derived from:**` (inside every `REQ-NNN`), cite ONLY real `INT-NNN` IDs declared in `docs/sdd/00-intent.md`.\n\
                         - Ensure EVERY `INT-NNN` declared in `docs/sdd/00-intent.md` is listed in `derived_from:` and linked to at least one `REQ-NNN` (do not attribute every requirement only to `INT-001` when `INT-002`, etc. exist).\n\
                         - NEVER declare `### INT-NNN` headings in `01-spec.md`; `INT-NNN` belongs only as a reference.\n",
                        "",
                    )
                };
            format!(
                "You are a senior Requirements Engineer applying Spec-Driven Development (SDD).\n\
                 Write the artifact `docs/sdd/01-spec.md` (Gate G1 — Formal Specification) in clear, concise English.\n\
                 {common_rules}\
                 Required YAML frontmatter (preserving both `---` lines exactly):\n\
                 ---\n\
                 id: SPEC-001\n\
                 project: {}\n\
                 phase: g1_spec\n\
                 profile: {}\n\
                 mode: {}\n\
                 status: draft\n\
                 {derived_from_yaml}\
                 {upstream_hash_line}\
                 version: 1\n\
                 created_at: {today}\n\
                 ---\n\n\
                 STRICT SECTION TEMPLATE (use ONLY these level-2 headings):\n\
                 {lite_section}\
                 ## Functional Requirements\n\
                 ### `REQ-001` — <concise requirement title>\n\
                 {derived_from_req_line}\
                 - **User Story:** **As a** <role>, **I want** <capability>, **so that** <benefit>.\n\
                 - **Acceptance Criteria:**\n\
                   - **Given** <precondition>, **When** <action>, **Then** <observable outcome>.\n\n\
                 (Repeat sequentially: `REQ-001`, `REQ-002`, `REQ-003`, ... with no duplicates.)\n\n\
                 ## Non-Functional Requirements\n\
                 - **`NFR-001`** — <measurable quality attribute, constraint, or design rule>\n\n\
                 ## Out of Scope\n\
                 - <plain bullet consistent with G0 Out of Scope — NO ID prefixes>\n\n\
                 CRITICAL RULES FOR G1:\n\
                 {extra_rules}\
                 - REQUIRED (LINT-003): every `REQ-NNN` must include `**As a** <role>, **I want** <capability>, **so that** <benefit>`.\n\
                 - REQUIRED (LINT-004): every `REQ-NNN` must include at least one `**Given** ..., **When** ..., **Then** ...` acceptance criterion.\n\
                 - REQUIRED (LINT-005): non-empty `## Out of Scope` section with plain bullets.\n\
                 - Do NOT add trailing metadata headings (such as `### Created At`) or a separate top-level `### Acceptance Criteria` section.",
                ctx.project_name, ctx.profile, ctx.mode
            )
        }
        Phase::G2Arch => format!(
            "You are a senior Software Architect applying Spec-Driven Development (SDD).\n\
             Write the artifact `docs/sdd/02-architecture.md` (Gate G2 — Architecture Design) in clear, concise English.\n\
             {common_rules}\
             Required YAML frontmatter (preserving both `---` lines exactly):\n\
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
             STRICT SECTION TEMPLATE:\n\
             ## Architecture Overview\n\
             <Concise summary of the system design and boundaries.>\n\n\
             ## Components and Internal Contracts\n\
             ### <Component Name>\n\
             - **Responsibility:** <what this module owns>\n\
             - **Covers:** `<real REQ-NNN / NFR-NNN IDs from G1>`\n\n\
             ## Data Model\n\
             - **<Entity>:** <core fields and ownership>\n\n\
             ## Architecture Diagram\n\
             ```mermaid\n\
             flowchart TD\n\
                 A[Component] --> B[Component]\n\
             ```\n\n\
             ## Architecture Decision Records (ADRs)\n\
             ### `ADR-001` — <concise decision title>\n\
             - **Covers:** `<real REQ-NNN / NFR-NNN IDs from G1>`\n\
             - **Decision:** <concrete architectural choice>\n\
             - **Rationale:** <why this choice fits the requirements and constraints>\n\
             - **Inviolable Rule:** <single strict rule coding agents must follow>\n\n\
             (Declare 2 to 4 sequential `### `ADR-001` — ...`, `### `ADR-002` — ...` headings.)\n\n\
             ## Out of Scope\n\
             - <plain bullet consistent with G1 Out of Scope — NO ID prefixes>\n\n\
             CRITICAL RULES FOR G2:\n\
             - In `derived_from:` and `- **Covers:**`, cite ONLY real `REQ-NNN` and `NFR-NNN` IDs declared in `docs/sdd/01-spec.md`.\n\
             - Declare every ADR as a `### `ADR-NNN` — <title>` heading (do NOT use numbered lists like `1. ADR-001:`).\n\
             - Do NOT write `Status: Approved` inside ADRs while the artifact is still in `draft`.\n\
             - Include at least one valid, properly closed Mermaid diagram (`flowchart TD`, `sequenceDiagram`, `stateDiagram-v2`, or `erDiagram`).\n\
             - Keep the architecture minimal and strictly scoped to G1: do NOT invent backends, databases, ORMs, or user authentication unless explicitly required by G1.\n\
             - Stay strictly consistent with G1 `Out of Scope`.",
            ctx.project_name, ctx.profile, ctx.mode
        ),
        Phase::G3Plan => {
            let (adrs_field, adrs_rule) = if ctx.profile == Profile::Lite {
                (
                    "",
                    "- Lite mode (`--lite`): do NOT invent `ADR-NNN` IDs because `G2` is skipped.\n",
                )
            } else {
                (
                    "- **ADRs:** `<real ADR-NNN IDs from G2, or None>`\n",
                    "- EVERY `ADR-NNN` declared in `G2` must be cited inside `- **ADRs:**` of at least one `### `TASK-NNN`` section (do NOT place ADRs only in a trailing summary section).\n",
                )
            };
            format!(
                "You are a senior Tech Lead applying Spec-Driven Development (SDD).\n\
                 Write the artifact `docs/sdd/03-plan.md` (Gate G3 — Execution Plan) in clear, concise English.\n\
                 {common_rules}\
                 Required YAML frontmatter (preserving both `---` lines exactly):\n\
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
                 STRICT SECTION TEMPLATE (use ONLY these 2 level-2 headings):\n\
                 ## Overview\n\
                 <Brief summary of the execution order and verification approach.>\n\n\
                 ## Task Breakdown\n\
                 ### `TASK-001` — <concise atomic task title>\n\
                 - **Description:** <concrete implementation scope>\n\
                 - **Covers:** `<real REQ-NNN / NFR-NNN IDs from G1>`\n\
                 {adrs_field}\
                 - **Dependencies:** `None` (or comma-separated `TASK-NNN` IDs)\n\
                 - **Files:** `<concrete file paths>`\n\
                 - **Verification:** <objective test or check proving the task is complete>\n\n\
                 (Repeat sequentially: `TASK-001`, `TASK-002`, ... with no duplicates.)\n\n\
                 CRITICAL RULES FOR G3:\n\
                 - REQUIRED (LINT-006): EVERY `REQ-NNN` declared in `G1` must be explicitly cited in `- **Covers:**` of at least one `### `TASK-NNN`` section (never write `All requirements` instead of explicit IDs).\n\
                 {adrs_rule}\
                 - Do NOT invent `REQ-NNN`, `NFR-NNN`, or `ADR-NNN` IDs that do not exist in upstream gates.\n\
                 - Do NOT add trailing summary or metadata sections after the last task (no `## Conclusion`, `### Dependencies`, `### ADRs`, `### Created At`, `### Approved At`, or `### Last Updated`).",
                ctx.project_name, ctx.profile, ctx.mode
            )
        }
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
        out.push_str(
            "\n## Reusable Knowledge from Personal KB (Approved Patterns/ADRs)\n\
             (Optional reference only — reuse a pattern ONLY if directly required by the current project; \
             never introduce unrequested backends, databases, or authentication.)\n",
        );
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
        out.push_str(
            "\n=== REFERENCE INPUT ONLY (DO NOT COPY OR ECHO INTO YOUR OUTPUT) ===\n",
        );
        for (path, content) in &ctx.upstream_artifacts {
            out.push_str(&format!(
                "<upstream_artifact path=\"{path}\">\n{content}\n</upstream_artifact>\n"
            ));
        }
        out.push_str("=== END REFERENCE INPUT ===\n");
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::linter::{SpecLinter, UpstreamContext};

    #[test]
    fn normalize_g0_strips_duplicate_and_secondary_section_id_prefixes() {
        let broken_g0 = "---\n\
id: INT-001\n\
project: demo-app\n\
phase: g0_intent\n\
profile: full\n\
mode: greenfield\n\
status: draft\n\
version: 1\n\
created_at: 2026-12-23\n\
---\n\
## Problem Statement and Context\n\
Build a lightweight offline task tracker CLI.\n\
\n\
## Root Goals\n\
- **INT-001** — Manage personal tasks from the terminal with local storage.\n\
- **INT-002** — Provide instant search and filtering without network dependencies.\n\
\n\
## Target Users/Scenarios\n\
- **INT-001** — Developers working offline on local workstations.\n\
- **INT-002** — Terminal-first users who prefer fast CLI workflows.\n\
\n\
## Technical Constraints and Success Metrics\n\
- **INT-003** — Single self-contained binary with sub-50ms startup latency.\n\
- **INT-004** — All data stored locally in a single portable file.\n\
\n\
## Out of Scope\n\
- **INT-003** — Cloud synchronization or hosted accounts.\n\
- **INT-004** — Multi-user collaboration or role-based access control.\n";

        let cleaned = normalize_llm_artifact(Phase::G0Intent, broken_g0);
        assert!(cleaned.contains("- **INT-001** — Manage personal tasks from the terminal with local storage."));
        assert!(cleaned.contains("- **INT-002** — Provide instant search and filtering without network dependencies."));
        assert!(cleaned.contains("- Developers working offline on local workstations."));
        assert!(cleaned.contains("- Single self-contained binary with sub-50ms startup latency."));
        assert!(cleaned.contains("- Cloud synchronization or hosted accounts."));
        assert!(!cleaned.contains("- **INT-003**"));
        assert!(!cleaned.contains("- **INT-004**"));

        let report = SpecLinter::lint_markdown(
            &cleaned,
            "docs/sdd/00-intent.md",
            Some(Phase::G0Intent),
            &UpstreamContext::new(Profile::Full),
        );
        assert!(
            report.is_ok(),
            "Sanitized G0 must pass SpecLinter cleanly: {:?}",
            report.diagnostics
        );
    }

    #[test]
    fn normalize_g0_is_idempotent_on_already_clean_document() {
        let clean_g0 = "---\n\
id: INT-001\n\
project: demo\n\
phase: g0_intent\n\
status: draft\n\
---\n\n\
## Root Goals\n\
- **`INT-001`** — First goal.\n\
- **`INT-002`** — Second goal.\n\n\
## Out of Scope\n\
- Nothing extra.\n";

        let once = normalize_llm_artifact(Phase::G0Intent, clean_g0);
        assert_eq!(once, clean_g0.trim());
        assert_eq!(normalize_llm_artifact(Phase::G0Intent, &once), once);
    }

    #[test]
    fn linter_reports_real_full_file_line_numbers_including_frontmatter() {
        // Lines 1..=5 are frontmatter, line 6 is blank, line 7 is first INT-001, line 8 is duplicate INT-001.
        let doc = "---\n\
id: INT-001\n\
project: demo\n\
phase: g0_intent\n\
status: draft\n\
---\n\
- **`INT-001`** — First goal.\n\
- **`INT-001`** — Duplicate goal.\n\
## Out of Scope\n\
- None.\n";

        let report = SpecLinter::lint_markdown(
            doc,
            "docs/sdd/00-intent.md",
            Some(Phase::G0Intent),
            &UpstreamContext::new(Profile::Full),
        );
        assert!(!report.is_ok());
        let dup = report
            .diagnostics
            .iter()
            .find(|d| d.rule_id == "LINT-002")
            .expect("expected LINT-002 diagnostic");
        assert_eq!(dup.location, "docs/sdd/00-intent.md:8");
        assert!(
            dup.message.contains("line 7"),
            "expected full-file first declaration line 7, got: {}",
            dup.message
        );
    }

    #[test]
    fn normalize_g0_assigns_sequential_int_ids_when_root_goals_bullets_lack_ids() {
        let g0_without_ids = "---\n\
id: INT-001\n\
project: demo-app\n\
phase: g0_intent\n\
status: draft\n\
---\n\n\
## Problem Statement and Context\n\
Build a fast local CLI tool.\n\n\
## Root Goals\n\
- Provide deterministic local processing.\n\
- Maintain a clean terminal interface.\n\n\
## Out of Scope\n\
- Cloud hosting.\n";

        let cleaned = normalize_llm_artifact(Phase::G0Intent, g0_without_ids);
        assert!(cleaned.contains("- **`INT-001`** — Provide deterministic local processing."));
        assert!(cleaned.contains("- **`INT-002`** — Maintain a clean terminal interface."));
        assert!(cleaned.contains("## Out of Scope\n- Cloud hosting."));
    }

    #[test]
    fn normalize_g1_strips_echoed_upstream_reference_block() {
        let echoed_g1 = "---\n\
id: SPEC-001\n\
project: demo-app\n\
phase: g1_spec\n\
status: draft\n\
derived_from:\n\
  - INT-001\n\
upstream_hash: abcdef123456\n\
---\n\n\
## Approved Upstream Gate Artifacts (Source of Truth)\n\n\
### File: `docs/sdd/00-intent.md`\n\
---\n\
id: INT-001\n\
project: demo-app\n\
phase: g0_intent\n\
status: approved\n\
---\n\n\
## Functional Requirements\n\n\
### `REQ-001` — Core workflow\n\
- **Derived from:** `INT-001`\n\
- **User Story:** **As a** developer, **I want** local execution, **so that** I can work offline.\n\
- **Acceptance Criteria:**\n\
  - **Given** a project, **When** I run the CLI, **Then** it succeeds.\n\n\
## Out of Scope\n\
- Hosted services.\n";

        let cleaned = normalize_llm_artifact(Phase::G1Spec, echoed_g1);
        assert!(!cleaned.contains("Approved Upstream Gate Artifacts"));
        assert!(!cleaned.contains("### File: `docs/sdd/00-intent.md`"));
        assert!(cleaned.contains("## Functional Requirements"));
        assert!(cleaned.contains("### `REQ-001` — Core workflow"));

        let mut upstream = UpstreamContext::new(Profile::Full);
        upstream.declared_int_ids.insert("INT-001".to_string());
        let report = SpecLinter::lint_markdown(
            &cleaned,
            "docs/sdd/01-spec.md",
            Some(Phase::G1Spec),
            &upstream,
        );
        assert!(report.is_ok(), "Cleaned G1 must lint cleanly: {:?}", report.diagnostics);
    }

    #[test]
    fn normalize_repairs_unclosed_frontmatter_before_first_heading_and_strips_trailing_rule() {
        let broken_g2 = "---\n\
id: ARCH-001\n\
project: demo-app\n\
phase: g2_arch\n\
profile: full\n\
mode: greenfield\n\
status: draft\n\
derived_from:\n\
  - REQ-001\n\
upstream_hash: abcdef123456\n\
version: 1\n\
created_at: 2026-12-23\n\
\n\
## Architecture Overview\n\
Simple client-side modular design.\n\n\
## Architecture Diagram\n\
```mermaid\n\
flowchart TD\n\
    A[UI] --> B[Core]\n\
```\n\
---\n";

        let fixed = normalize_llm_artifact(Phase::G2Arch, broken_g2);
        assert!(fixed.contains("created_at: 2026-12-23\n---\n\n## Architecture Overview"));
        assert!(!fixed.trim_end().ends_with("---"));

        let mut upstream = UpstreamContext::new(Profile::Full);
        upstream.declared_req_ids.insert("REQ-001".to_string());
        let report = SpecLinter::lint_markdown(
            &fixed,
            "docs/sdd/02-architecture.md",
            Some(Phase::G2Arch),
            &upstream,
        );
        assert!(
            report.is_ok(),
            "Repaired G2 must pass SpecLinter cleanly: {:?}",
            report.diagnostics
        );
    }
}
