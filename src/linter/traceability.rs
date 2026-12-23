//! Deterministic Spec Linter rules `LINT-003` (Connextra user stories), `LINT-004`
//! (`Dado/Cuando/Entonces` or `Given/When/Then` acceptance criteria), and `LINT-006`
//! (referential integrity & orphan-free `INT -> REQ -> ADR -> TASK` traceability) (`REQ-005`).

use crate::config::Profile;
use crate::domain::artifact::{ArtifactDocument, ArtifactId, IdPrefix, extract_unique_ids};
use crate::linter::{LintDiagnostic, LintSeverity};
use crate::storage::Phase;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

/// Upstream declared IDs collected from earlier gates to verify `LINT-006`.
#[derive(Debug, Clone, Default)]
pub struct UpstreamContext {
    pub profile: Profile,
    pub declared_int_ids: BTreeSet<String>,
    pub declared_req_ids: BTreeSet<String>,
    pub declared_nfr_ids: BTreeSet<String>,
    pub declared_adr_ids: BTreeSet<String>,
}

impl UpstreamContext {
    /// Creates an empty upstream context configured for `profile`.
    pub fn new(profile: Profile) -> Self {
        Self {
            profile,
            ..Self::default()
        }
    }

    /// Registers all declared IDs from a parsed upstream artifact (including ADRs).
    pub fn register_document(&mut self, doc: &ArtifactDocument) {
        for declared in doc.declared_ids() {
            match declared.id.prefix {
                IdPrefix::Int => {
                    self.declared_int_ids.insert(declared.id.raw);
                }
                IdPrefix::Req => {
                    self.declared_req_ids.insert(declared.id.raw);
                }
                IdPrefix::Nfr => {
                    self.declared_nfr_ids.insert(declared.id.raw);
                }
                IdPrefix::Adr => {
                    self.declared_adr_ids.insert(declared.id.raw);
                }
                IdPrefix::Task => {}
            }
        }
    }
}

/// Directed traceability edge extracted between SDD identifiers (`INT -> REQ -> ADR -> TASK`).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct TraceEdge {
    pub source_id: String,
    pub target_id: String,
    pub link_type: String,
}

/// Parsed Markdown subsection anchored by a declared `REQ-NNN` or `TASK-NNN` heading.
#[derive(Debug, Clone)]
pub struct IdSection {
    pub id: ArtifactId,
    pub line: usize,
    pub content: String,
}

/// Validates `LINT-003` (Connextra) and `LINT-004` (`Dado/Cuando/Entonces`) on `G1Spec`.
pub fn check_spec_stories_and_criteria(
    doc: &ArtifactDocument,
    source_label: &str,
    diagnostics: &mut Vec<LintDiagnostic>,
) {
    if doc.frontmatter.phase != Phase::G1Spec {
        return;
    }

    let req_sections = extract_heading_sections(&doc.body, IdPrefix::Req);
    if req_sections.is_empty() {
        diagnostics.push(LintDiagnostic {
            rule_id: "LINT-003".to_string(),
            severity: LintSeverity::Error,
            location: source_label.to_string(),
            message: "Document `g1_spec` must declare at least one functional requirement `REQ-NNN`."
                .to_string(),
        });
        return;
    }

    for section in &req_sections {
        let file_line = doc.body_line_offset + section.line;
        let loc = format!("{source_label}:{file_line} ({})", section.id.raw);

        if !has_connextra_story(&section.content) {
            diagnostics.push(LintDiagnostic {
                rule_id: "LINT-003".to_string(),
                severity: LintSeverity::Error,
                location: loc.clone(),
                message: format!(
                    "`{}` is missing a Connextra user story \
                     (`As a ... I want ... so that ...`).",
                    section.id.raw
                ),
            });
        }

        if !has_gwt_acceptance_criteria(&section.content) {
            diagnostics.push(LintDiagnostic {
                rule_id: "LINT-004".to_string(),
                severity: LintSeverity::Error,
                location: loc,
                message: format!(
                    "`{}` is missing at least one `Given / When / Then` acceptance criterion.",
                    section.id.raw
                ),
            });
        }
    }
}

/// Validates `LINT-006` (referential integrity against upstream IDs & full `REQ -> TASK` coverage in `G3`).
pub fn check_traceability(
    doc: &ArtifactDocument,
    source_label: &str,
    upstream: &UpstreamContext,
    diagnostics: &mut Vec<LintDiagnostic>,
) {
    let phase = doc.frontmatter.phase;
    if phase == Phase::G0Intent {
        return;
    }

    let body_without_fences = strip_fenced_code_blocks(&doc.body);
    let mentioned = collect_mentioned_ids(doc, &body_without_fences);

    match phase {
        Phase::G1Spec => {
            // In Full profile, every INT-NNN cited by G1 must exist in G0.
            if upstream.profile == Profile::Full && !upstream.declared_int_ids.is_empty() {
                for id in mentioned.iter().filter(|id| id.prefix == IdPrefix::Int) {
                    if !upstream.declared_int_ids.contains(&id.raw) {
                        diagnostics.push(LintDiagnostic {
                            rule_id: "LINT-006".to_string(),
                            severity: LintSeverity::Error,
                            location: format!("{source_label}:{}", id.raw),
                            message: format!(
                                "Broken reference: '{}' cited in `g1_spec` does not exist in `g0_intent`.",
                                id.raw
                            ),
                        });
                    }
                }
            }
        }
        Phase::G2Arch => {
            check_upstream_ref_set(
                &mentioned,
                IdPrefix::Int,
                &upstream.declared_int_ids,
                "g0_intent",
                source_label,
                diagnostics,
            );
            check_upstream_ref_set(
                &mentioned,
                IdPrefix::Req,
                &upstream.declared_req_ids,
                "g1_spec",
                source_label,
                diagnostics,
            );
            check_upstream_ref_set(
                &mentioned,
                IdPrefix::Nfr,
                &upstream.declared_nfr_ids,
                "g1_spec",
                source_label,
                diagnostics,
            );
        }
        Phase::G3Plan => {
            check_upstream_ref_set(
                &mentioned,
                IdPrefix::Int,
                &upstream.declared_int_ids,
                "g0_intent",
                source_label,
                diagnostics,
            );
            check_upstream_ref_set(
                &mentioned,
                IdPrefix::Req,
                &upstream.declared_req_ids,
                "g1_spec",
                source_label,
                diagnostics,
            );
            check_upstream_ref_set(
                &mentioned,
                IdPrefix::Nfr,
                &upstream.declared_nfr_ids,
                "g1_spec",
                source_label,
                diagnostics,
            );
            if upstream.profile == Profile::Full {
                check_upstream_ref_set(
                    &mentioned,
                    IdPrefix::Adr,
                    &upstream.declared_adr_ids,
                    "g2_arch",
                    source_label,
                    diagnostics,
                );
            }

            let task_sections = extract_heading_sections(&doc.body, IdPrefix::Task);
            if task_sections.is_empty() {
                diagnostics.push(LintDiagnostic {
                    rule_id: "LINT-006".to_string(),
                    severity: LintSeverity::Error,
                    location: source_label.to_string(),
                    message: "Document `g3_plan` must declare at least one `TASK-NNN` task."
                        .to_string(),
                });
                return;
            }

            // Ensure every upstream REQ-NNN from G1 is covered by at least one TASK-NNN in G3.
            if !upstream.declared_req_ids.is_empty() {
                let mut covered_reqs = BTreeSet::new();
                for task in &task_sections {
                    for id in extract_unique_ids(&task.content) {
                        if id.prefix == IdPrefix::Req {
                            covered_reqs.insert(id.raw);
                        }
                    }
                }

                for req_id in &upstream.declared_req_ids {
                    if !covered_reqs.contains(req_id) {
                        diagnostics.push(LintDiagnostic {
                            rule_id: "LINT-006".to_string(),
                            severity: LintSeverity::Error,
                            location: format!("{source_label}:{req_id}"),
                            message: format!(
                                "Orphaned requirement: '{req_id}' from `g1_spec` is not covered by any `TASK-NNN` in `g3_plan`."
                            ),
                        });
                    }
                }
            }
        }
        Phase::G0Intent => {}
    }
}

/// Extracts directed traceability edges (`INT -> REQ`, `REQ -> ADR`, `REQ/ADR -> TASK`)
/// from an artifact document for `okspec trace`, `okspec export`, and `okspec ui`.
pub fn extract_trace_edges(doc: &ArtifactDocument) -> Vec<TraceEdge> {
    let mut edges = BTreeSet::new();

    match doc.frontmatter.phase {
        Phase::G1Spec => {
            for section in extract_heading_sections(&doc.body, IdPrefix::Req) {
                for id in extract_unique_ids(&section.content) {
                    if id.prefix == IdPrefix::Int {
                        edges.insert(TraceEdge {
                            source_id: id.raw,
                            target_id: section.id.raw.clone(),
                            link_type: "derives".to_string(),
                        });
                    }
                }
            }
        }
        Phase::G2Arch => {
            if let Some(adr_id) = ArtifactId::parse(doc.frontmatter.id.trim())
                && adr_id.prefix == IdPrefix::Adr
            {
                for raw in &doc.frontmatter.derived_from {
                    if let Some(src) = ArtifactId::parse(raw.trim())
                        && matches!(src.prefix, IdPrefix::Req | IdPrefix::Nfr)
                    {
                        edges.insert(TraceEdge {
                            source_id: src.raw,
                            target_id: adr_id.raw.clone(),
                            link_type: "satisfies".to_string(),
                        });
                    }
                }
            }
        }
        Phase::G3Plan => {
            for task in extract_heading_sections(&doc.body, IdPrefix::Task) {
                for id in extract_unique_ids(&task.content) {
                    if matches!(id.prefix, IdPrefix::Req | IdPrefix::Nfr | IdPrefix::Adr) {
                        edges.insert(TraceEdge {
                            source_id: id.raw,
                            target_id: task.id.raw.clone(),
                            link_type: "implements".to_string(),
                        });
                    }
                }
            }
        }
        Phase::G0Intent => {}
    }

    edges.into_iter().collect()
}

/// Extracts Markdown heading sections whose heading begins with an ID of `target_prefix`
/// (e.g. `### \`REQ-001\` — ...` or `### \`TASK-001\` — ...`).
pub fn extract_heading_sections(body: &str, target_prefix: IdPrefix) -> Vec<IdSection> {
    let mut sections = Vec::new();
    let mut in_fence = false;
    let mut current: Option<(ArtifactId, usize, usize, String)> = None;

    for (idx, raw_line) in body.lines().enumerate() {
        let line_num = idx + 1;
        let trimmed = raw_line.trim();

        if trimmed.starts_with("```") {
            in_fence = !in_fence;
            if let Some((_, _, _, ref mut buf)) = current {
                buf.push_str(raw_line);
                buf.push('\n');
            }
            continue;
        }

        if !in_fence && trimmed.starts_with('#') {
            let level = trimmed.bytes().take_while(|&b| b == b'#').count();
            let heading_text = trimmed[level..].trim();
            let heading_id = parse_leading_id(heading_text);

            // Close active section if we encounter a heading at the same or higher level.
            if let Some((_, _, active_level, _)) = current
                && level <= active_level
                && let Some((id, start_line, _, content)) = current.take()
            {
                sections.push(IdSection {
                    id,
                    line: start_line,
                    content,
                });
            }

            if let Some(id) = heading_id
                && id.prefix == target_prefix
            {
                current = Some((id, line_num, level, format!("{raw_line}\n")));
                continue;
            }
        }

        if let Some((_, _, _, ref mut buf)) = current {
            buf.push_str(raw_line);
            buf.push('\n');
        }
    }

    if let Some((id, start_line, _, content)) = current {
        sections.push(IdSection {
            id,
            line: start_line,
            content,
        });
    }

    sections
}

/// Checks for the Connextra user story pattern (`Como ... quiero ... para ...` or
/// `As a ... I want ... so that ...`), ignoring case and Markdown emphasis.
pub fn has_connextra_story(section: &str) -> bool {
    let words = tokenize_normalized_words(section);
    contains_ordered_phrases(&words, &[&["como"], &["quiero"], &["para"]])
        || contains_ordered_phrases(&words, &[&["as", "a"], &["i", "want"], &["so", "that"]])
        || contains_ordered_phrases(&words, &[&["as", "an"], &["i", "want"], &["so", "that"]])
}

/// Checks for structured acceptance criteria (`Dado ... Cuando ... Entonces` or
/// `Given ... When ... Then`), ignoring case and Markdown emphasis.
pub fn has_gwt_acceptance_criteria(section: &str) -> bool {
    let words = tokenize_normalized_words(section);
    let spanish_given = ["dado", "dada", "dados", "dadas"];
    let spanish_ok = spanish_given.iter().any(|g| {
        contains_ordered_phrases(&words, &[&[g], &["cuando"], &["entonces"]])
    });

    spanish_ok || contains_ordered_phrases(&words, &[&["given"], &["when"], &["then"]])
}

fn check_upstream_ref_set(
    mentioned: &[ArtifactId],
    prefix: IdPrefix,
    declared_set: &BTreeSet<String>,
    upstream_phase_label: &str,
    source_label: &str,
    diagnostics: &mut Vec<LintDiagnostic>,
) {
    if declared_set.is_empty() {
        return;
    }

    for id in mentioned.iter().filter(|id| id.prefix == prefix) {
        if !declared_set.contains(&id.raw) {
            diagnostics.push(LintDiagnostic {
                rule_id: "LINT-006".to_string(),
                severity: LintSeverity::Error,
                location: format!("{source_label}:{}", id.raw),
                message: format!(
                    "Broken reference: '{}' cited in '{source_label}' does not exist in `{upstream_phase_label}`.",
                    id.raw
                ),
            });
        }
    }
}

fn collect_mentioned_ids(doc: &ArtifactDocument, body_no_fences: &str) -> Vec<ArtifactId> {
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();

    for raw in &doc.frontmatter.derived_from {
        if let Some(id) = ArtifactId::parse(raw.trim())
            && seen.insert(id.raw.clone())
        {
            out.push(id);
        }
    }
    for id in extract_unique_ids(body_no_fences) {
        if seen.insert(id.raw.clone()) {
            out.push(id);
        }
    }
    out
}

fn strip_fenced_code_blocks(body: &str) -> String {
    let mut out = String::with_capacity(body.len());
    let mut in_fence = false;
    for line in body.lines() {
        if line.trim_start().starts_with("```") {
            in_fence = !in_fence;
            continue;
        }
        if !in_fence {
            out.push_str(line);
            out.push('\n');
        }
    }
    out
}

fn parse_leading_id(heading_text: &str) -> Option<ArtifactId> {
    let cleaned = heading_text.trim_start_matches(['*', '_', '`', '[', ' ']);
    let end = cleaned
        .find(|c: char| !(c.is_ascii_alphanumeric() || c == '-'))
        .unwrap_or(cleaned.len());
    ArtifactId::parse(&cleaned[..end])
}

/// Normalizes text by stripping Markdown punctuation/emphasis and splitting into lowercase words.
fn tokenize_normalized_words(text: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut current = String::new();

    for ch in text.chars() {
        if ch.is_alphabetic() {
            for lc in ch.to_lowercase() {
                current.push(lc);
            }
        } else if !current.is_empty() {
            words.push(std::mem::take(&mut current));
        }
    }
    if !current.is_empty() {
        words.push(current);
    }

    words
}

/// Returns `true` if each multi-word phrase appears in `words` in strict sequential order.
fn contains_ordered_phrases(words: &[String], phrases: &[&[&str]]) -> bool {
    let mut cursor = 0usize;

    for phrase in phrases {
        let len = phrase.len();
        if len == 0 || cursor + len > words.len() {
            return false;
        }
        let mut found_at = None;
        for start in cursor..=(words.len() - len) {
            if (0..len).all(|offset| words[start + offset] == phrase[offset]) {
                found_at = Some(start + len);
                break;
            }
        }
        match found_at {
            Some(next_pos) => cursor = next_pos,
            None => return false,
        }
    }

    true
}
