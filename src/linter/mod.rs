//! Deterministic zero-token Spec Linter (`LINT-001`..`LINT-007`) (`REQ-005`, `NFR-004`, `ADR-001`).
//!
//! Validates SDD Markdown artifacts before every HITL gate in `< 100 ms` with zero LLM
//! tokens and zero network I/O:
//! - `LINT-001`: Valid YAML frontmatter (`id`, `phase`, `status`, `upstream_hash` when applicable)
//! - `LINT-002`: Valid ID format `^(INT|REQ|NFR|ADR|TASK)-\d{3}$` and uniqueness
//! - `LINT-003`: Connextra user story pattern (`Como/Quiero/Para` or `As a/I want/So that`) in `G1`
//! - `LINT-004`: `Dado/Cuando/Entonces` (or `Given/When/Then`) acceptance criteria in `G1`
//! - `LINT-005`: Non-empty `## Out of Scope` / `## Fuera de Alcance` section in `G0` and `G1`
//! - `LINT-006`: Referential integrity and orphan-free `INT -> REQ -> ADR -> TASK` coverage
//! - `LINT-007`: Balanced ` ```mermaid ` fences with supported diagram types

pub mod frontmatter;
pub mod mermaid;
pub mod traceability;

pub use traceability::{TraceEdge, UpstreamContext};

use crate::config::Profile;
use crate::domain::artifact::ArtifactDocument;
use crate::error::{OkspecError, Result};
use crate::storage::Phase;
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::Path;

/// Severity level emitted by Spec Linter rules.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LintSeverity {
    Error,
    Warning,
}

/// Structured, actionable diagnostic emitted by a Spec Linter rule.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LintDiagnostic {
    pub rule_id: String,
    pub severity: LintSeverity,
    pub location: String,
    pub message: String,
}

/// Aggregated result of running the Spec Linter over one or more artifacts.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LintReport {
    pub diagnostics: Vec<LintDiagnostic>,
}

impl LintReport {
    /// Returns `true` if zero `Error`-severity diagnostics were reported.
    pub fn is_ok(&self) -> bool {
        self.error_count() == 0
    }

    /// Number of blocking `Error` diagnostics.
    pub fn error_count(&self) -> usize {
        self.diagnostics
            .iter()
            .filter(|d| d.severity == LintSeverity::Error)
            .count()
    }

    /// Number of non-blocking `Warning` diagnostics.
    pub fn warning_count(&self) -> usize {
        self.diagnostics
            .iter()
            .filter(|d| d.severity == LintSeverity::Warning)
            .count()
    }

    /// Returns `true` if a specific rule (e.g. `"LINT-003"`) produced at least one diagnostic.
    pub fn has_rule(&self, rule_id: &str) -> bool {
        self.diagnostics.iter().any(|d| d.rule_id == rule_id)
    }

    /// Formats blocking diagnostics concisely for injection into the bounded auto-repair loop (`REQ-005`).
    pub fn format_for_repair_prompt(&self) -> String {
        self.diagnostics
            .iter()
            .filter(|d| d.severity == LintSeverity::Error)
            .map(|d| format!("- [{}] ({}): {}", d.rule_id, d.location, d.message))
            .collect::<Vec<_>>()
            .join("\n")
    }
}

/// Stateless deterministic Spec Linter orchestrator.
pub struct SpecLinter;

impl SpecLinter {
    /// Runs `LINT-001`..`LINT-007` against an in-memory Markdown string.
    pub fn lint_markdown(
        content: &str,
        source_label: &str,
        expected_phase: Option<Phase>,
        upstream: &UpstreamContext,
    ) -> LintReport {
        let mut diagnostics = Vec::new();

        // LINT-001: Frontmatter YAML
        let Some(doc) = frontmatter::check_frontmatter(
            content,
            source_label,
            expected_phase,
            upstream.profile,
            &mut diagnostics,
        ) else {
            // Even when frontmatter fails, check Mermaid fences so auto-repair gets complete feedback.
            mermaid::check_mermaid_blocks(content, source_label, 0, &mut diagnostics);
            return LintReport { diagnostics };
        };

        Self::lint_parsed_document(&doc, source_label, upstream, &mut diagnostics);
        LintReport { diagnostics }
    }

    /// Runs `LINT-001`..`LINT-007` against an artifact file on disk.
    pub fn lint_file(
        path: impl AsRef<Path>,
        expected_phase: Option<Phase>,
        upstream: &UpstreamContext,
    ) -> Result<LintReport> {
        let path = path.as_ref();
        let content = fs::read_to_string(path).map_err(|err| OkspecError::io_with_path(path, err))?;
        let label = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("<artifact.md>");
        Ok(Self::lint_markdown(&content, label, expected_phase, upstream))
    }

    /// Runs the full cross-phase lint suite across an entire `docs/sdd/` directory
    /// (`00-intent.md`, `01-spec.md`, `02-architecture.md` + `adrs/ADR-*.md`, `03-plan.md`),
    /// propagating upstream IDs automatically from earlier gates to later gates.
    pub fn lint_sdd_directory(project_root: impl AsRef<Path>, profile: Profile) -> Result<LintReport> {
        let root = project_root.as_ref();
        let mut all_diagnostics = Vec::new();
        let mut upstream = UpstreamContext::new(profile);

        for &phase in Phase::for_profile(profile) {
            let rel = phase.artifact_rel_path();
            let full_path = root.join(rel);
            if !full_path.exists() {
                continue;
            }

            let content =
                fs::read_to_string(&full_path).map_err(|err| OkspecError::io_with_path(&full_path, err))?;
            let report = Self::lint_markdown(&content, rel, Some(phase), &upstream);
            all_diagnostics.extend(report.diagnostics);

            if let Ok(doc) = ArtifactDocument::parse(&content, Some(full_path)) {
                upstream.register_document(&doc);
            }

            // For G2Arch, also lint and register every ADR under docs/sdd/adrs/.
            if phase == Phase::G2Arch {
                let adrs_dir = root.join("docs").join("sdd").join("adrs");
                if adrs_dir.exists() {
                    let mut adr_paths = Vec::new();
                    for entry in fs::read_dir(&adrs_dir)
                        .map_err(|err| OkspecError::io_with_path(&adrs_dir, err))?
                    {
                        let entry =
                            entry.map_err(|err| OkspecError::io_with_path(&adrs_dir, err))?;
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
                        let adr_label = adr_path
                            .file_name()
                            .and_then(|n| n.to_str())
                            .map(|n| format!("docs/sdd/adrs/{n}"))
                            .unwrap_or_else(|| adr_path.display().to_string());
                        let adr_content = fs::read_to_string(&adr_path)
                            .map_err(|err| OkspecError::io_with_path(&adr_path, err))?;

                        let adr_report = Self::lint_markdown(
                            &adr_content,
                            &adr_label,
                            Some(Phase::G2Arch),
                            &upstream,
                        );
                        all_diagnostics.extend(adr_report.diagnostics);

                        if let Ok(adr_doc) = ArtifactDocument::parse(&adr_content, Some(adr_path)) {
                            upstream.register_document(&adr_doc);
                        }
                    }
                }
            }
        }

        Ok(LintReport {
            diagnostics: all_diagnostics,
        })
    }

    fn lint_parsed_document(
        doc: &ArtifactDocument,
        source_label: &str,
        upstream: &UpstreamContext,
        diagnostics: &mut Vec<LintDiagnostic>,
    ) {
        // LINT-002: ID format & declaration uniqueness
        frontmatter::check_ids(doc, source_label, diagnostics);

        // LINT-003 & LINT-004: Connextra user story & Dado/Cuando/Entonces criteria in G1
        traceability::check_spec_stories_and_criteria(doc, source_label, diagnostics);

        // LINT-005: Out of Scope / Fuera de Alcance section in G0 & G1
        frontmatter::check_out_of_scope(doc, source_label, diagnostics);

        // LINT-006: Referential integrity & orphan-free REQ -> TASK coverage
        traceability::check_traceability(doc, source_label, upstream, diagnostics);

        // LINT-007: Balanced Mermaid fences & supported diagram types
        mermaid::check_mermaid_blocks(&doc.body, source_label, doc.body_line_offset, diagnostics);
    }
}
