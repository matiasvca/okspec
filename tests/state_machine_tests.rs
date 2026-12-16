//! Integration tests for the HITL SDD State Machine (`TASK-004`, `REQ-001`, `REQ-002`, `NFR-005`).

use okspec::config::Profile;
use okspec::domain::artifact::{ArtifactDocument, LockFile, sha256_file};
use okspec::domain::state_machine::StateMachine;
use okspec::error::{LintError, OkspecError, StateError};
use okspec::storage::{GateStatus, Phase, ProjectMode, StateStore};
use std::fs;
use std::path::Path;

fn write_artifact(root: &Path, phase: Phase, body: &str) {
    let rel = phase.artifact_rel_path();
    let full = root.join(rel);
    if let Some(parent) = full.parent() {
        fs::create_dir_all(parent).expect("create docs/sdd");
    }

    let (id, extra_body) = match phase {
        Phase::G0Intent => (
            "INT-001",
            "- **`INT-001`** — Objetivo raíz\n\n## Out of Scope\n- Nada extra.\n",
        ),
        Phase::G1Spec => (
            "SPEC-001",
            "### `REQ-001` — Requisito base\n\n## Out of Scope\n- Fuera.\n",
        ),
        Phase::G2Arch => ("ARCH-001", "# Arquitectura\n"),
        Phase::G3Plan => ("PLAN-001", "### `TASK-001` — Primera tarea\n"),
    };

    let md = format!(
        "---\nid: {id}\nproject: demo\nphase: {phase}\nstatus: draft\n---\n\n{extra_body}\n{body}\n"
    );
    fs::write(&full, md).expect("write draft markdown");
}

fn write_adr(root: &Path, adr_id: &str, slug: &str, body: &str) {
    let dir = root.join("docs").join("sdd").join("adrs");
    fs::create_dir_all(&dir).expect("create adrs dir");
    let path = dir.join(format!("{adr_id}-{slug}.md"));
    let md = format!(
        "---\nid: {adr_id}\nproject: demo\nphase: g2_arch\nstatus: draft\n---\n\n# {adr_id}\n{body}\n"
    );
    fs::write(&path, md).expect("write ADR");
}

fn draft_lint_and_approve(sm: &mut StateMachine, phase: Phase, note: &str) {
    sm.begin_draft(phase).expect("begin_draft");
    write_artifact(sm.project_root(), phase, note);
    let token = sm.begin_linting(phase).expect("begin_linting");
    sm.complete_linting(token, true)
        .expect("complete_linting(true)");
    sm.approve_gate(phase).expect("approve_gate");
}

#[test]
fn state_machine_init_blocks_overwrite_without_force_and_updates_gitignore() {
    let temp = tempfile::tempdir().expect("tempdir");

    let sm = StateMachine::init(
        temp.path(),
        "demo",
        ProjectMode::Greenfield,
        Profile::Full,
        false,
    )
    .expect("first init succeeds");
    assert_eq!(sm.gates().expect("gates").len(), 4);
    assert!(LockFile::default_path(temp.path()).exists());
    assert!(StateStore::default_state_db_path(temp.path()).exists());

    // Second init without --force must fail safely.
    let err = StateMachine::init(
        temp.path(),
        "demo",
        ProjectMode::Greenfield,
        Profile::Full,
        false,
    )
    .err()
    .expect("second init without force must fail");
    assert!(matches!(
        err,
        OkspecError::State(StateError::AlreadyInitialized { .. })
    ));

    // With --force it succeeds cleanly.
    StateMachine::init(
        temp.path(),
        "demo-v2",
        ProjectMode::Brownfield,
        Profile::Lite,
        true,
    )
    .expect("forced re-init succeeds");

    // Helper adds `.okspec/` once and is idempotent on repeat calls.
    assert!(StateMachine::ensure_gitignore_ignores_okspec(temp.path()).expect("add gitignore"));
    assert!(!StateMachine::ensure_gitignore_ignores_okspec(temp.path()).expect("idempotent"));
}

#[test]
fn state_machine_blocks_phase_when_upstream_gate_not_approved() {
    let temp = tempfile::tempdir().expect("tempdir");
    let mut sm = StateMachine::init_with_store(
        temp.path(),
        StateStore::open_in_memory().expect("mem db"),
        "demo",
        ProjectMode::Greenfield,
        Profile::Full,
        false,
    )
    .expect("init");

    // G0 is Pending -> G1 must be blocked.
    let err_pending = sm
        .begin_draft(Phase::G1Spec)
        .expect_err("G1 blocked while G0 Pending");
    assert!(matches!(
        err_pending,
        OkspecError::State(StateError::UpstreamNotApproved {
            ref target_phase,
            ref blocking_phase,
        }) if target_phase == "g1_spec" && blocking_phase == "g0_intent"
    ));

    // Move G0 to Draft -> G1 still blocked.
    sm.begin_draft(Phase::G0Intent).expect("G0 draft");
    write_artifact(temp.path(), Phase::G0Intent, "v1");
    assert!(matches!(
        sm.begin_draft(Phase::G1Spec),
        Err(OkspecError::State(StateError::UpstreamNotApproved { .. }))
    ));

    // Move G0 to ReadyForGate (unapproved) -> G1 still blocked.
    let token = sm.begin_linting(Phase::G0Intent).expect("begin_linting");
    sm.complete_linting(token, true)
        .expect("complete_linting");
    assert_eq!(
        sm.gate(Phase::G0Intent).expect("gate").status,
        GateStatus::ReadyForGate
    );
    assert!(matches!(
        sm.begin_draft(Phase::G1Spec),
        Err(OkspecError::State(StateError::UpstreamNotApproved { .. }))
    ));

    // Approving G0 unblocks G1 immediately.
    sm.approve_gate(Phase::G0Intent).expect("approve G0");
    let g1 = sm.begin_draft(Phase::G1Spec).expect("G1 unblocked");
    assert_eq!(g1.status, GateStatus::Draft);
}

#[test]
fn state_machine_blocks_approval_when_lint_failed_or_edited_after_lint() {
    let temp = tempfile::tempdir().expect("tempdir");
    let mut sm = StateMachine::init_with_store(
        temp.path(),
        StateStore::open_in_memory().expect("mem db"),
        "demo",
        ProjectMode::Greenfield,
        Profile::Full,
        false,
    )
    .expect("init");

    // Cannot approve Pending or Draft directly.
    assert!(matches!(
        sm.approve_gate(Phase::G0Intent),
        Err(OkspecError::State(StateError::InvalidTransition { .. }))
    ));
    sm.begin_draft(Phase::G0Intent).expect("draft");
    write_artifact(temp.path(), Phase::G0Intent, "broken draft");
    assert!(matches!(
        sm.approve_gate(Phase::G0Intent),
        Err(OkspecError::State(StateError::InvalidTransition { .. }))
    ));

    // Failed lint moves gate to ReadyForGate for human review, but blocks approve_gate.
    let token = sm.begin_linting(Phase::G0Intent).expect("lint");
    sm.fail_lint_for_repair(token).expect("repair attempt 1");
    assert_eq!(
        sm.gate(Phase::G0Intent).expect("gate").status,
        GateStatus::Draft
    );

    let token2 = sm.begin_linting(Phase::G0Intent).expect("lint 2");
    sm.complete_linting(token2, false)
        .expect("ready with lint errors");
    assert_eq!(
        sm.gate(Phase::G0Intent).expect("gate").status,
        GateStatus::ReadyForGate
    );

    let lint_block = sm
        .approve_gate(Phase::G0Intent)
        .expect_err("approve blocked when lint_passed=false");
    assert!(matches!(
        lint_block,
        OkspecError::Lint(LintError::ValidationFailed { .. })
    ));

    // Pass lint, then manually tamper before approving -> blocked until re-linted.
    sm.begin_draft(Phase::G0Intent).expect("back to draft");
    write_artifact(temp.path(), Phase::G0Intent, "clean draft");
    let token3 = sm.begin_linting(Phase::G0Intent).expect("lint 3");
    sm.complete_linting(token3, true).expect("lint passed");

    write_artifact(temp.path(), Phase::G0Intent, "tampered after lint");
    let tamper_err = sm
        .approve_gate(Phase::G0Intent)
        .expect_err("tampered after lint must fail approval");
    assert!(matches!(
        tamper_err,
        OkspecError::State(StateError::ArtifactModifiedOutsideLock { .. })
    ));
}

#[test]
fn state_machine_full_pipeline_seals_sha256_and_adrs_cleanly() {
    let temp = tempfile::tempdir().expect("tempdir");
    let mut sm = StateMachine::init(
        temp.path(),
        "okspec-test",
        ProjectMode::Greenfield,
        Profile::Full,
        false,
    )
    .expect("init");

    // Export blocked before G3 is approved.
    assert!(matches!(
        sm.check_export_ready(false),
        Err(OkspecError::State(StateError::UpstreamNotApproved { .. }))
    ));

    draft_lint_and_approve(&mut sm, Phase::G0Intent, "Intent v1");
    draft_lint_and_approve(&mut sm, Phase::G1Spec, "Spec v1");

    // G2 includes an ADR under docs/sdd/adrs/.
    sm.begin_draft(Phase::G2Arch).expect("G2 draft");
    write_artifact(temp.path(), Phase::G2Arch, "Architecture v1");
    write_adr(temp.path(), "ADR-001", "hexagonal", "Decision body");
    let token = sm.begin_linting(Phase::G2Arch).expect("lint G2");
    sm.complete_linting(token, true).expect("complete G2");
    let g2_receipt = sm.approve_gate(Phase::G2Arch).expect("approve G2");

    assert_eq!(g2_receipt.adrs.len(), 1);
    assert_eq!(g2_receipt.adrs[0].id, "ADR-001");
    assert!(g2_receipt.ids.contains(&"ADR-001".to_string()));
    assert_eq!(
        g2_receipt.upstream_hash,
        sm.gate(Phase::G1Spec).expect("g1").approved_hash
    );

    draft_lint_and_approve(&mut sm, Phase::G3Plan, "Plan v1");

    // Reopen from disk and verify 100% SHA-256 consistency across lock.json and state.db.
    let mut reopened = StateMachine::open(temp.path()).expect("reopen");
    let sync = reopened.sync_with_disk().expect("sync");
    assert!(sync.is_clean());
    assert!(reopened.next_actionable_phase().expect("next").is_none());
    reopened
        .check_export_ready(false)
        .expect("export ready after G0..G3 approved");

    // Confirm stamped frontmatter on disk matches lock.json SHA-256.
    let g3_doc =
        ArtifactDocument::from_file(temp.path().join("docs/sdd/03-plan.md")).expect("g3 doc");
    assert_eq!(g3_doc.frontmatter.status, GateStatus::Approved);
    assert!(g3_doc.frontmatter.approved_at.is_some());
    assert_eq!(
        g3_doc.frontmatter.upstream_hash,
        Some(g2_receipt.sha256.clone())
    );
    assert_eq!(
        sha256_file(temp.path().join("docs/sdd/03-plan.md")).expect("sha"),
        reopened.lockfile().gates[&Phase::G3Plan]
            .sha256
            .as_deref()
            .expect("g3 hash")
    );
}

#[test]
fn state_machine_propagates_stale_on_manual_edit_of_g0_g1_and_adrs() {
    let temp = tempfile::tempdir().expect("tempdir");
    let mut sm = StateMachine::init_with_store(
        temp.path(),
        StateStore::open_in_memory().expect("mem db"),
        "demo",
        ProjectMode::Greenfield,
        Profile::Full,
        false,
    )
    .expect("init");

    draft_lint_and_approve(&mut sm, Phase::G0Intent, "Intent v1");
    draft_lint_and_approve(&mut sm, Phase::G1Spec, "Spec v1");
    sm.begin_draft(Phase::G2Arch).expect("G2 draft");
    write_artifact(temp.path(), Phase::G2Arch, "Arch v1");
    write_adr(temp.path(), "ADR-001", "core", "Core ADR v1");
    let t2 = sm.begin_linting(Phase::G2Arch).expect("lint G2");
    sm.complete_linting(t2, true).expect("complete G2");
    sm.approve_gate(Phase::G2Arch).expect("approve G2");
    draft_lint_and_approve(&mut sm, Phase::G3Plan, "Plan v1");

    // 1. Manually edit G0 on disk -> G0 becomes Draft; G1, G2, G3 cascade to Stale.
    let intent_path = temp.path().join("docs/sdd/00-intent.md");
    let mut intent_content = fs::read_to_string(&intent_path).expect("read G0");
    intent_content.push_str("\nManual scope tweak in G0\n");
    fs::write(&intent_path, intent_content).expect("write edited G0");

    let report = sm.sync_with_disk().expect("sync after G0 edit");
    assert_eq!(report.modified_phases, vec![Phase::G0Intent]);
    assert_eq!(
        report.staled_phases,
        vec![Phase::G1Spec, Phase::G2Arch, Phase::G3Plan]
    );
    assert_eq!(
        sm.gate(Phase::G0Intent).expect("g0").status,
        GateStatus::Draft
    );
    assert_eq!(
        sm.gate(Phase::G1Spec).expect("g1").status,
        GateStatus::Stale
    );
    assert_eq!(
        sm.gate(Phase::G2Arch).expect("g2").status,
        GateStatus::Stale
    );
    assert_eq!(
        sm.gate(Phase::G3Plan).expect("g3").status,
        GateStatus::Stale
    );

    // Second sync is idempotent and preserves Stale state.
    assert!(sm.sync_with_disk().expect("second sync").is_clean());

    // Export blocked without --allow-stale, and still blocked because G0 is Draft.
    assert!(matches!(
        sm.check_export_ready(false),
        Err(OkspecError::State(StateError::StaleGatesPresent { .. }))
    ));

    // Re-lint and re-approve G0 -> G1..G3 remain Stale until refreshed!
    let t0 = sm.begin_linting(Phase::G0Intent).expect("lint G0");
    sm.complete_linting(t0, true).expect("complete G0");
    sm.approve_gate(Phase::G0Intent).expect("re-approve G0");
    assert_eq!(
        sm.stale_phases().expect("stale"),
        vec![Phase::G1Spec, Phase::G2Arch, Phase::G3Plan]
    );

    // Export with allow_stale=false is blocked by StaleGatesPresent; allow_stale=true succeeds now that G0 is Approved.
    assert!(matches!(
        sm.check_export_ready(false),
        Err(OkspecError::State(StateError::StaleGatesPresent { .. }))
    ));
    sm.check_export_ready(true)
        .expect("allow_stale=true permits export when all non-stale gates are Approved");

    // Trying to refresh G2 while G1 is still Stale must fail.
    assert!(matches!(
        sm.refresh_stale(Phase::G2Arch),
        Err(OkspecError::State(StateError::StaleGatesPresent { .. }))
    ));

    // Trying begin_draft on Stale G1 must fail (requires refresh_stale / --refresh).
    assert!(matches!(
        sm.begin_draft(Phase::G1Spec),
        Err(OkspecError::State(StateError::InvalidTransition { .. }))
    ));

    // Reconcile G1 -> G2 -> G3 via refresh_stale + lint + approve.
    for phase in [Phase::G1Spec, Phase::G2Arch, Phase::G3Plan] {
        sm.refresh_stale(phase).expect("refresh stale");
        let tok = sm.begin_linting(phase).expect("lint refreshed");
        sm.complete_linting(tok, true).expect("complete refreshed");
        sm.approve_gate(phase).expect("re-approve refreshed");
    }
    assert!(sm.stale_phases().expect("stale").is_empty());

    // 2. Now manually edit G1 -> G0 stays Approved, G1 becomes Draft, G2 and G3 cascade to Stale.
    let spec_path = temp.path().join("docs/sdd/01-spec.md");
    let mut spec_content = fs::read_to_string(&spec_path).expect("read G1");
    spec_content.push_str("\nExtra REQ change in G1\n");
    fs::write(&spec_path, spec_content).expect("edit G1");

    let g1_report = sm.sync_with_disk().expect("sync after G1 edit");
    assert_eq!(g1_report.modified_phases, vec![Phase::G1Spec]);
    assert_eq!(g1_report.staled_phases, vec![Phase::G2Arch, Phase::G3Plan]);
    assert_eq!(
        sm.gate(Phase::G0Intent).expect("g0 stays approved").status,
        GateStatus::Approved
    );

    // Reconcile G1, G2, G3 again, then tamper with ADR-001 -> G2 becomes Draft and G3 cascades to Stale!
    let t1 = sm.begin_linting(Phase::G1Spec).expect("lint G1");
    sm.complete_linting(t1, true).expect("complete G1");
    sm.approve_gate(Phase::G1Spec).expect("re-approve G1");
    for phase in [Phase::G2Arch, Phase::G3Plan] {
        sm.refresh_stale(phase).expect("refresh");
        let tok = sm.begin_linting(phase).expect("lint");
        sm.complete_linting(tok, true).expect("complete");
        sm.approve_gate(phase).expect("approve");
    }

    let adr_path = temp.path().join("docs/sdd/adrs/ADR-001-core.md");
    let mut adr_content = fs::read_to_string(&adr_path).expect("read ADR");
    adr_content.push_str("\nEdited ADR decision\n");
    fs::write(&adr_path, adr_content).expect("tamper ADR");

    let adr_report = sm.sync_with_disk().expect("sync after ADR edit");
    assert_eq!(adr_report.modified_phases, vec![Phase::G2Arch]);
    assert_eq!(adr_report.staled_phases, vec![Phase::G3Plan]);
    assert_eq!(
        sm.gate(Phase::G1Spec).expect("g1 stays approved").status,
        GateStatus::Approved
    );
}

#[test]
fn state_machine_lite_profile_runs_g1_to_g3_and_rejects_g0_and_g2() {
    let temp = tempfile::tempdir().expect("tempdir");
    let mut sm = StateMachine::init_with_store(
        temp.path(),
        StateStore::open_in_memory().expect("mem db"),
        "quick-feature",
        ProjectMode::Brownfield,
        Profile::Lite,
        false,
    )
    .expect("init lite");

    assert_eq!(sm.profile(), Profile::Lite);
    assert_eq!(sm.gates().expect("gates").len(), 2);
    assert_eq!(
        sm.next_actionable_phase().expect("next"),
        Some(Phase::G1Spec)
    );

    // G0 and G2 are inactive in --lite profile.
    assert!(matches!(
        sm.begin_draft(Phase::G0Intent),
        Err(OkspecError::State(StateError::PhaseNotInProfile { .. }))
    ));
    assert!(matches!(
        sm.begin_draft(Phase::G2Arch),
        Err(OkspecError::State(StateError::PhaseNotInProfile { .. }))
    ));

    // G3 is blocked until G1 is approved.
    assert!(matches!(
        sm.begin_draft(Phase::G3Plan),
        Err(OkspecError::State(StateError::UpstreamNotApproved {
            ref target_phase,
            ref blocking_phase,
        })) if target_phase == "g3_plan" && blocking_phase == "g1_spec"
    ));

    // Complete G1 -> G3 in Lite profile.
    draft_lint_and_approve(&mut sm, Phase::G1Spec, "Lite spec with mini-intent");
    assert_eq!(
        sm.next_actionable_phase().expect("next"),
        Some(Phase::G3Plan)
    );
    draft_lint_and_approve(&mut sm, Phase::G3Plan, "Lite plan");
    sm.check_export_ready(false).expect("lite export ready");

    // Editing G1 in Lite cascades Stale directly to G3.
    let spec_path = temp.path().join("docs/sdd/01-spec.md");
    let mut spec = fs::read_to_string(&spec_path).expect("read");
    spec.push_str("\nLite edit\n");
    fs::write(&spec_path, spec).expect("write");

    let report = sm.sync_with_disk().expect("sync lite");
    assert_eq!(report.modified_phases, vec![Phase::G1Spec]);
    assert_eq!(report.staled_phases, vec![Phase::G3Plan]);
}

#[test]
fn state_machine_hydrates_real_okspec_dogfooding_repo_cleanly_from_lockfile() {
    let repo_root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut sm = StateMachine::open_with_store(
        repo_root,
        StateStore::open_in_memory().expect("in-memory state store"),
    )
    .expect("hydrate real okspec repo from docs/sdd/lock.json");

    assert_eq!(sm.profile(), Profile::Full);
    assert_eq!(sm.mode(), ProjectMode::Greenfield);

    let report = sm.sync_with_disk().expect("verify real repo hashes");
    assert!(
        report.is_clean(),
        "Los artefactos sellados reales de okspec deben estar limpios: {report:?}"
    );
    assert!(sm.stale_phases().expect("stale").is_empty());
    assert!(sm.next_actionable_phase().expect("next").is_none());
    sm.check_export_ready(false)
        .expect("el repo real okspec debe estar listo para export");
}
