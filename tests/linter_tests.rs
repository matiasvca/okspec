//! Integration tests for the Deterministic Spec Linter (`TASK-006`, `REQ-005`, `NFR-004`, `NFR-005`).
//!
//! Validates positive and negative cases for every single rule (`LINT-001`..`LINT-007`),
//! including linting `okspec`'s own real dogfooding `docs/sdd/` artifacts with 0 errors in `< 100 ms`.

use okspec::config::Profile;
use okspec::domain::artifact::ArtifactDocument;
use okspec::linter::{SpecLinter, UpstreamContext};
use okspec::storage::Phase;
use std::path::Path;
use std::time::Instant;

fn sample_g0_valid() -> &'static str {
    r#"---
id: INT-001
project: demo
phase: g0_intent
status: draft
---

# G0 — Intent

- **`INT-001`** — Objetivo principal del sistema.

## Fuera de Alcance (Out of Scope)

- No genera código fuente automáticamente.
"#
}

fn sample_g1_valid_spanish() -> &'static str {
    r#"---
id: SPEC-001
project: demo
phase: g1_spec
status: draft
derived_from:
  - INT-001
upstream_hash: abcdef123456
---

# G1 — Spec

### `REQ-001` — Autenticación local
- **Deriva de:** `INT-001`
- **Historia de Usuario:** **Como** desarrollador, **quiero** inicializar el proyecto localmente, **para** trabajar offline sin fricción.
- **Criterios de Aceptación:**
  - **Dado** un directorio vacío, **Cuando** ejecuta `okspec init`, **Entonces** se crea `docs/sdd/lock.json`.

## Out of Scope
- Sin SSO corporativo.
"#
}

fn sample_g1_valid_english() -> &'static str {
    r#"---
id: SPEC-001
project: demo
phase: g1_spec
status: draft
---

# G1 — Lite Spec

### `REQ-001` — Fast local setup
- **User Story:** As a developer, I want to initialize the project locally, so that I can work offline.
- **Acceptance Criteria:**
  - Given an empty directory, when the user runs init, then lock.json is created.

## Out of Scope
- No cloud deployment.
"#
}

#[test]
fn linter_passes_real_okspec_dogfooding_sdd_docs_with_zero_errors_under_100ms() {
    let repo_root = Path::new(env!("CARGO_MANIFEST_DIR"));

    let start = Instant::now();
    let report =
        SpecLinter::lint_sdd_directory(repo_root, Profile::Full).expect("lint real docs/sdd");
    let elapsed = start.elapsed();

    assert!(
        report.is_ok(),
        "Los propios artefactos reales docs/sdd/ de okspec deben pasar con 0 errores, pero reportó:\n{}",
        report.format_for_repair_prompt()
    );
    assert_eq!(report.error_count(), 0);
    assert!(
        elapsed.as_millis() < 100,
        "Spec Linter tomó {} ms sobre docs/sdd/ (límite NFR-004 < 100 ms)",
        elapsed.as_millis()
    );
}

#[test]
fn linter_lint_001_rejects_missing_frontmatter_wrong_phase_and_missing_upstream_hash() {
    let upstream = UpstreamContext::new(Profile::Full);

    // Missing frontmatter
    let no_fm = SpecLinter::lint_markdown(
        "# No frontmatter\n",
        "00-intent.md",
        Some(Phase::G0Intent),
        &upstream,
    );
    assert!(!no_fm.is_ok());
    assert!(no_fm.has_rule("LINT-001"));

    // Wrong phase in frontmatter
    let wrong_phase = SpecLinter::lint_markdown(
        sample_g0_valid(),
        "01-spec.md",
        Some(Phase::G1Spec),
        &upstream,
    );
    assert!(wrong_phase.has_rule("LINT-001"));

    // Missing upstream_hash in G1 under Full profile -> LINT-001
    let g1_missing_upstream = r#"---
id: SPEC-001
project: demo
phase: g1_spec
status: draft
---

### `REQ-001` — Demo
- **Como** usuario, **quiero** probar, **para** validar.
- **Dado** X, **Cuando** Y, **Entonces** Z.

## Out of Scope
- Nada.
"#;
    let rep_full = SpecLinter::lint_markdown(
        g1_missing_upstream,
        "01-spec.md",
        Some(Phase::G1Spec),
        &UpstreamContext::new(Profile::Full),
    );
    assert!(rep_full.has_rule("LINT-001"));

    // Same G1 without upstream_hash is VALID under Lite profile (G1 is the first phase).
    let rep_lite = SpecLinter::lint_markdown(
        sample_g1_valid_english(),
        "01-spec.md",
        Some(Phase::G1Spec),
        &UpstreamContext::new(Profile::Lite),
    );
    assert!(
        rep_lite.is_ok(),
        "G1 en modo --lite no exige upstream_hash: {:?}",
        rep_lite.diagnostics
    );

    // 7B-style mistake: closing `---` placed at EOF instead of right after YAML fields -> actionable LINT-001 hint.
    let eof_fence_mistake = "---\nid: INT-001\nproject: demo\nphase: g0_intent\nstatus: draft\ncreated_at: 2026-12-14\n\n## Problema y Contexto\nTexto.\n---\n";
    let rep_eof = SpecLinter::lint_markdown(
        eof_fence_mistake,
        "00-intent.md",
        Some(Phase::G0Intent),
        &upstream,
    );
    assert!(rep_eof.has_rule("LINT-001"));
    let hint = rep_eof.format_for_repair_prompt();
    assert!(
        hint.contains("Markdown headings") && hint.contains("end of the document"),
        "LINT-001 should emit an actionable hint for closing `---` at EOF: {hint}"
    );
}

#[test]
fn linter_lint_002_detects_malformed_and_duplicate_ids() {
    let upstream = UpstreamContext::new(Profile::Full);

    let malformed_doc = r#"---
id: INT-001
project: demo
phase: g0_intent
status: draft
---

- **`INT-001`** — Objetivo válido.
- **`INT-2`** — ID malformado (1 dígito).
- **`INT-001`** — ID duplicado.

## Out of Scope
- Nada.
"#;

    let report = SpecLinter::lint_markdown(
        malformed_doc,
        "00-intent.md",
        Some(Phase::G0Intent),
        &upstream,
    );
    assert!(!report.is_ok());
    assert!(report.has_rule("LINT-002"));
    let messages: Vec<&str> = report
        .diagnostics
        .iter()
        .map(|d| d.message.as_str())
        .collect();
    assert!(
        messages.iter().any(|m| m.contains("INT-2")),
        "Debe detectar ID malformado INT-2: {messages:?}"
    );
    assert!(
        messages.iter().any(|m| m.contains("Duplicate")),
        "Must detect duplicate ID INT-001: {messages:?}"
    );
}

#[test]
fn linter_lint_003_enforces_connextra_user_story_in_g1() {
    let mut upstream = UpstreamContext::new(Profile::Full);
    upstream.register_document(&ArtifactDocument::parse(sample_g0_valid(), None).expect("g0"));

    // Positive: Spanish Connextra
    let ok_es = SpecLinter::lint_markdown(
        sample_g1_valid_spanish(),
        "01-spec.md",
        Some(Phase::G1Spec),
        &upstream,
    );
    assert!(ok_es.is_ok(), "Connextra español válido: {:?}", ok_es.diagnostics);

    // Negative: Missing "para" clause in Connextra story
    let missing_connextra = r#"---
id: SPEC-001
project: demo
phase: g1_spec
status: draft
derived_from:
  - INT-001
upstream_hash: abcdef123456
---

### `REQ-001` — Historia incompleta
- **Historia de Usuario:** **Como** usuario, **quiero** guardar datos en SQLite.
- **Criterios de Aceptación:**
  - **Dado** una DB, **Cuando** guardo, **Entonces** persiste.

## Out of Scope
- Sin nube.
"#;

    let bad = SpecLinter::lint_markdown(
        missing_connextra,
        "01-spec.md",
        Some(Phase::G1Spec),
        &upstream,
    );
    assert!(!bad.is_ok());
    assert!(bad.has_rule("LINT-003"));
    assert!(!bad.has_rule("LINT-004"));
}

#[test]
fn linter_lint_004_enforces_given_when_then_acceptance_criteria_in_g1() {
    let mut upstream = UpstreamContext::new(Profile::Full);
    upstream.register_document(&ArtifactDocument::parse(sample_g0_valid(), None).expect("g0"));

    let missing_gwt = r#"---
id: SPEC-001
project: demo
phase: g1_spec
status: draft
derived_from:
  - INT-001
upstream_hash: abcdef123456
---

### `REQ-001` — Sin criterios formales
- **Historia de Usuario:** **Como** dev, **quiero** un CLI rápido, **para** ahorrar tiempo.
- **Criterios de Aceptación:**
  - Debe funcionar rápido y sin errores.

## Out of Scope
- Sin GUI de escritorio.
"#;

    let report = SpecLinter::lint_markdown(
        missing_gwt,
        "01-spec.md",
        Some(Phase::G1Spec),
        &upstream,
    );
    assert!(!report.is_ok());
    assert!(report.has_rule("LINT-004"));
    assert!(!report.has_rule("LINT-003"));
}

#[test]
fn linter_lint_005_enforces_non_empty_out_of_scope_in_g0_and_g1() {
    let upstream = UpstreamContext::new(Profile::Full);

    let missing_oos = r#"---
id: INT-001
project: demo
phase: g0_intent
status: draft
---

- **`INT-001`** — Objetivo sin sección Out of Scope.
"#;
    let rep_missing = SpecLinter::lint_markdown(
        missing_oos,
        "00-intent.md",
        Some(Phase::G0Intent),
        &upstream,
    );
    assert!(rep_missing.has_rule("LINT-005"));

    let empty_oos = r#"---
id: INT-001
project: demo
phase: g0_intent
status: draft
---

- **`INT-001`** — Objetivo con Out of Scope vacío.

## Out of Scope

---
## Otra sección
- Algo más.
"#;
    let rep_empty = SpecLinter::lint_markdown(
        empty_oos,
        "00-intent.md",
        Some(Phase::G0Intent),
        &upstream,
    );
    assert!(rep_empty.has_rule("LINT-005"));
}

#[test]
fn linter_lint_006_detects_broken_references_and_orphaned_reqs_in_g3() {
    let g0_doc = ArtifactDocument::parse(sample_g0_valid(), None).expect("g0");
    let g1_with_two_reqs = r#"---
id: SPEC-001
project: demo
phase: g1_spec
status: approved
derived_from:
  - INT-001
upstream_hash: abcdef123456
---

### `REQ-001` — Primero
- **Como** dev, **quiero** A, **para** B.
- **Dado** X, **Cuando** Y, **Entonces** Z.

### `REQ-002` — Segundo (quedará huérfano en G3)
- **Como** dev, **quiero** C, **para** D.
- **Dado** P, **Cuando** Q, **Entonces** R.

## Out of Scope
- Ninguno extra.
"#;
    let g1_doc = ArtifactDocument::parse(g1_with_two_reqs, None).expect("g1");

    let adr_doc = ArtifactDocument::parse(
        "---\nid: ADR-001\nproject: demo\nphase: g2_arch\nstatus: approved\nupstream_hash: deadbeef\n---\n\n# ADR-001\n",
        None,
    )
    .expect("adr");

    let mut upstream = UpstreamContext::new(Profile::Full);
    upstream.register_document(&g0_doc);
    upstream.register_document(&g1_doc);
    upstream.register_document(&adr_doc);

    // G3 cites non-existent REQ-999 and ADR-999, and leaves REQ-002 uncovered!
    let broken_g3 = r#"---
id: PLAN-001
project: demo
phase: g3_plan
status: draft
upstream_hash: deadbeef
---

### `TASK-001` — Implementa solo REQ-001 y cita referencias rotas
- **Cubre:** `REQ-001`, `REQ-999` | **ADRs:** `ADR-001`, `ADR-999`
"#;

    let report = SpecLinter::lint_markdown(
        broken_g3,
        "03-plan.md",
        Some(Phase::G3Plan),
        &upstream,
    );
    assert!(!report.is_ok());
    assert!(report.has_rule("LINT-006"));

    let summary = report.format_for_repair_prompt();
    assert!(summary.contains("REQ-999"), "Debe detectar REQ-999 roto: {summary}");
    assert!(summary.contains("ADR-999"), "Debe detectar ADR-999 roto: {summary}");
    assert!(summary.contains("REQ-002"), "Debe detectar REQ-002 huérfano: {summary}");

    // Now fix G3 to cover both REQ-001 and REQ-002 with valid ADR-001 -> 0 errors.
    let valid_g3 = r#"---
id: PLAN-001
project: demo
phase: g3_plan
status: draft
upstream_hash: deadbeef
---

### `TASK-001` — Cubre todo
- **Cubre:** `REQ-001`, `REQ-002` | **ADRs:** `ADR-001`
"#;
    let ok_report = SpecLinter::lint_markdown(
        valid_g3,
        "03-plan.md",
        Some(Phase::G3Plan),
        &upstream,
    );
    assert!(ok_report.is_ok(), "G3 corregido debe pasar: {:?}", ok_report.diagnostics);
}

#[test]
fn linter_lint_007_validates_mermaid_fences_and_supported_diagram_types() {
    let upstream = UpstreamContext::new(Profile::Full);

    // Valid Mermaid block
    let valid_arch = r#"---
id: ARCH-001
project: demo
phase: g2_arch
status: draft
upstream_hash: abc123
---

# Arquitectura

```mermaid
flowchart TD
    A["CLI"] --> B["Core"]
```
"#;
    let ok = SpecLinter::lint_markdown(
        valid_arch,
        "02-architecture.md",
        Some(Phase::G2Arch),
        &upstream,
    );
    assert!(ok.is_ok(), "Mermaid válido debe pasar: {:?}", ok.diagnostics);

    // Unsupported Mermaid diagram type
    let bad_type = r#"---
id: ARCH-001
project: demo
phase: g2_arch
status: draft
upstream_hash: abc123
---

```mermaid
invalidDiagramType
    A --> B
```
"#;
    let rep_bad_type = SpecLinter::lint_markdown(
        bad_type,
        "02-architecture.md",
        Some(Phase::G2Arch),
        &upstream,
    );
    assert!(rep_bad_type.has_rule("LINT-007"));

    // Unclosed Mermaid fence
    let unclosed = r#"---
id: ARCH-001
project: demo
phase: g2_arch
status: draft
upstream_hash: abc123
---

```mermaid
sequenceDiagram
    Dev->>Core: okspec next
"#;
    let rep_unclosed = SpecLinter::lint_markdown(
        unclosed,
        "02-architecture.md",
        Some(Phase::G2Arch),
        &upstream,
    );
    assert!(rep_unclosed.has_rule("LINT-007"));
}
