//! Deterministic Spec Linter rule `LINT-007`: balanced ` ```mermaid ` code fences
//! with a supported Mermaid diagram header (`REQ-005`, `02-architecture.md` Section 3.3).

use crate::linter::{LintDiagnostic, LintSeverity};

/// Diagram types explicitly supported by `LINT-007` and rendered in `okspec ui`.
pub const SUPPORTED_MERMAID_TYPES: &[&str] = &[
    "flowchart",
    "graph",
    "sequenceDiagram",
    "stateDiagram",
    "stateDiagram-v2",
    "classDiagram",
    "erDiagram",
];

/// Validates every ` ```mermaid ` fenced block in `body`:
/// 1. Must have a matching closing fence before EOF.
/// 2. Must not be empty.
/// 3. First non-empty, non-comment (`%%`) line must start with a supported diagram type.
pub fn check_mermaid_blocks(
    body: &str,
    source_label: &str,
    line_offset: usize,
    diagnostics: &mut Vec<LintDiagnostic>,
) {
    let mut in_any_fence = false;
    let mut fence_backticks = 0usize;
    let mut in_mermaid = false;
    let mut mermaid_start_line = 0usize;
    let mut first_statement: Option<(usize, String)> = None;

    for (idx, raw_line) in body.lines().enumerate() {
        let line_num = line_offset + idx + 1;
        let trimmed = raw_line.trim();

        if !in_any_fence {
            let ticks = count_leading_backticks(trimmed);
            if ticks >= 3 {
                let info = trimmed[ticks..].trim();
                let lang = info.split_whitespace().next().unwrap_or("");
                in_any_fence = true;
                fence_backticks = ticks;
                if lang.eq_ignore_ascii_case("mermaid") {
                    in_mermaid = true;
                    mermaid_start_line = line_num;
                    first_statement = None;
                }
            }
            continue;
        }

        // Check whether this line closes the currently open fence.
        let closing_ticks = count_leading_backticks(trimmed);
        let is_closing = closing_ticks >= fence_backticks
            && trimmed[closing_ticks..].trim().is_empty();

        if is_closing {
            if in_mermaid {
                validate_mermaid_header(
                    mermaid_start_line,
                    first_statement.as_ref(),
                    source_label,
                    diagnostics,
                );
            }
            in_any_fence = false;
            in_mermaid = false;
            fence_backticks = 0;
            first_statement = None;
            continue;
        }

        if in_mermaid && first_statement.is_none() {
            if trimmed.is_empty() || trimmed.starts_with("%%") {
                continue;
            }
            first_statement = Some((line_num, trimmed.to_string()));
        }
    }

    if in_mermaid {
        diagnostics.push(LintDiagnostic {
            rule_id: "LINT-007".to_string(),
            severity: LintSeverity::Error,
            location: format!("{source_label}:{mermaid_start_line}"),
            message: format!(
                "Unclosed ` ```mermaid ` block opened on line {mermaid_start_line} without a matching closing ` ``` `."
            ),
        });
    }
}

fn validate_mermaid_header(
    start_line: usize,
    first_statement: Option<&(usize, String)>,
    source_label: &str,
    diagnostics: &mut Vec<LintDiagnostic>,
) {
    let Some((stmt_line, stmt)) = first_statement else {
        diagnostics.push(LintDiagnostic {
            rule_id: "LINT-007".to_string(),
            severity: LintSeverity::Error,
            location: format!("{source_label}:{start_line}"),
            message: "Empty ` ```mermaid ` block; must declare a valid diagram.".to_string(),
        });
        return;
    };

    let first_token = stmt.split_whitespace().next().unwrap_or("");
    let supported = SUPPORTED_MERMAID_TYPES.contains(&first_token);

    if !supported {
        diagnostics.push(LintDiagnostic {
            rule_id: "LINT-007".to_string(),
            severity: LintSeverity::Error,
            location: format!("{source_label}:{stmt_line}"),
            message: format!(
                "Unsupported or invalid Mermaid diagram type ('{first_token}'). \
                 Allowed types: {}.",
                SUPPORTED_MERMAID_TYPES.join(", ")
            ),
        });
    }
}

fn count_leading_backticks(s: &str) -> usize {
    s.bytes().take_while(|&b| b == b'`').count()
}
