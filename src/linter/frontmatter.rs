//! Deterministic Spec Linter rules `LINT-001` (YAML frontmatter), `LINT-002` (ID format &
//! uniqueness), and `LINT-005` (`Out of Scope` / `Fuera de Alcance` section) (`REQ-005`).

use crate::config::Profile;
use crate::domain::artifact::{
    ArtifactDocument, ArtifactId, extract_declared_ids, find_malformed_ids,
};
use crate::linter::{LintDiagnostic, LintSeverity};
use crate::storage::Phase;
use std::collections::BTreeMap;
use std::path::Path;

/// Parses an artifact's YAML frontmatter (`LINT-001`) and returns the parsed document if valid.
///
/// Any frontmatter syntax error, missing required field, phase mismatch, or missing
/// `upstream_hash` on a downstream phase is recorded as a `LINT-001` error.
pub fn check_frontmatter(
    content: &str,
    source_label: &str,
    expected_phase: Option<Phase>,
    profile: Profile,
    diagnostics: &mut Vec<LintDiagnostic>,
) -> Option<ArtifactDocument> {
    let parsed = match ArtifactDocument::parse(content, Some(Path::new(source_label).to_path_buf()))
    {
        Ok(doc) => doc,
        Err(err) => {
            diagnostics.push(LintDiagnostic {
                rule_id: "LINT-001".to_string(),
                severity: LintSeverity::Error,
                location: format!("{source_label}:frontmatter"),
                message: err.to_string(),
            });
            return None;
        }
    };

    if parsed.frontmatter.id.trim().is_empty() {
        diagnostics.push(LintDiagnostic {
            rule_id: "LINT-001".to_string(),
            severity: LintSeverity::Error,
            location: format!("{source_label}:frontmatter.id"),
            message: "Required YAML frontmatter field `id` is empty.".to_string(),
        });
    }

    if parsed.frontmatter.project.trim().is_empty() {
        diagnostics.push(LintDiagnostic {
            rule_id: "LINT-001".to_string(),
            severity: LintSeverity::Error,
            location: format!("{source_label}:frontmatter.project"),
            message: "Required YAML frontmatter field `project` is empty.".to_string(),
        });
    }

    if let Some(expected) = expected_phase
        && parsed.frontmatter.phase != expected
    {
        diagnostics.push(LintDiagnostic {
            rule_id: "LINT-001".to_string(),
            severity: LintSeverity::Error,
            location: format!("{source_label}:frontmatter.phase"),
            message: format!(
                "Frontmatter `phase` is '{}', expected '{}'.",
                parsed.frontmatter.phase, expected
            ),
        });
    }

    let first_phase = Phase::for_profile(profile)[0];
    let requires_upstream_hash = parsed.frontmatter.phase != first_phase;
    if requires_upstream_hash {
        let missing_or_blank = parsed
            .frontmatter
            .upstream_hash
            .as_deref()
            .map(str::trim)
            .is_none_or(str::is_empty);

        if missing_or_blank {
            diagnostics.push(LintDiagnostic {
                rule_id: "LINT-001".to_string(),
                severity: LintSeverity::Error,
                location: format!("{source_label}:frontmatter.upstream_hash"),
                message: format!(
                    "Missing required `upstream_hash` in frontmatter for phase '{}' (profile '{}').",
                    parsed.frontmatter.phase, profile
                ),
            });
        }
    }

    Some(parsed)
}

/// Validates ID format and declaration uniqueness (`LINT-002`).
pub fn check_ids(
    doc: &ArtifactDocument,
    source_label: &str,
    diagnostics: &mut Vec<LintDiagnostic>,
) {
    // 1. Validate frontmatter root `id` format.
    let fm_id = doc.frontmatter.id.trim();
    if !fm_id.is_empty() && !is_valid_frontmatter_id(fm_id) {
        diagnostics.push(LintDiagnostic {
            rule_id: "LINT-002".to_string(),
            severity: LintSeverity::Error,
            location: format!("{source_label}:frontmatter.id"),
            message: format!(
                "Frontmatter ID '{fm_id}' does not match `^(INT|REQ|NFR|ADR|TASK|SPEC|ARCH|PLAN)-\\d{{3}}$`."
            ),
        });
    }

    // 2. Flag malformed near-miss IDs in the body (e.g. `REQ-1`, `TASK-12`, `ADR-1000`).
    for (line, bad_id) in find_malformed_ids(&doc.body) {
        let file_line = doc.body_line_offset + line;
        diagnostics.push(LintDiagnostic {
            rule_id: "LINT-002".to_string(),
            severity: LintSeverity::Error,
            location: format!("{source_label}:{file_line}"),
            message: format!(
                "Malformed ID '{bad_id}'; must use exactly 3 digits (`^(INT|REQ|NFR|ADR|TASK)-\\d{{3}}$`)."
            ),
        });
    }

    // 3. Ensure no declared ID is duplicated within the document body.
    let mut first_seen: BTreeMap<String, usize> = BTreeMap::new();
    for declared in extract_declared_ids(&doc.body) {
        let file_line = doc.body_line_offset + declared.line;
        if let Some(prev_line) = first_seen.insert(declared.id.raw.clone(), file_line) {
            diagnostics.push(LintDiagnostic {
                rule_id: "LINT-002".to_string(),
                severity: LintSeverity::Error,
                location: format!("{source_label}:{file_line}"),
                message: format!(
                    "Duplicate ID '{}': already declared earlier on line {prev_line}.",
                    declared.id.raw
                ),
            });
        }
    }
}

/// Validates presence of a non-empty `## Out of Scope` or `## Fuera de Alcance` section
/// for `G0Intent` and `G1Spec` (`LINT-005`).
pub fn check_out_of_scope(
    doc: &ArtifactDocument,
    source_label: &str,
    diagnostics: &mut Vec<LintDiagnostic>,
) {
    if !matches!(doc.frontmatter.phase, Phase::G0Intent | Phase::G1Spec) {
        return;
    }

    let mut in_fence = false;
    let mut found_heading_line: Option<usize> = None;
    let mut has_content = false;

    for (idx, raw_line) in doc.body.lines().enumerate() {
        let line_num = idx + 1;
        let trimmed = raw_line.trim();

        if trimmed.starts_with("```") {
            in_fence = !in_fence;
            continue;
        }
        if in_fence {
            continue;
        }

        if let Some(h2) = trimmed.strip_prefix("## ") {
            if found_heading_line.is_some() {
                // Reached the next H2 section.
                break;
            }
            let lower = h2.to_ascii_lowercase();
            if lower.contains("out of scope") || lower.contains("fuera de alcance") {
                found_heading_line = Some(line_num);
            }
            continue;
        }

        if found_heading_line.is_some() && !trimmed.is_empty() && trimmed != "---" {
            has_content = true;
            break;
        }
    }

    match found_heading_line {
        None => {
            diagnostics.push(LintDiagnostic {
                rule_id: "LINT-005".to_string(),
                severity: LintSeverity::Error,
                location: source_label.to_string(),
                message: format!(
                    "Missing required `## Out of Scope` section in '{}'.",
                    doc.frontmatter.phase
                ),
            });
        }
        Some(line) if !has_content => {
            let file_line = doc.body_line_offset + line;
            diagnostics.push(LintDiagnostic {
                rule_id: "LINT-005".to_string(),
                severity: LintSeverity::Error,
                location: format!("{source_label}:{file_line}"),
                message: "The `Out of Scope` section exists but is empty.".to_string(),
            });
        }
        Some(_) => {}
    }
}

fn is_valid_frontmatter_id(id: &str) -> bool {
    if ArtifactId::parse(id).is_some() {
        return true;
    }
    let Some((prefix, digits)) = id.split_once('-') else {
        return false;
    };
    matches!(prefix, "SPEC" | "ARCH" | "PLAN")
        && digits.len() == 3
        && digits.bytes().all(|b| b.is_ascii_digit())
}
