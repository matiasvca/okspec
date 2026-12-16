//! Human-in-the-Loop (HITL) SDD State Machine (`REQ-001`, `REQ-002`, `NFR-005`, `ADR-001`).
//!
//! Enforces strict gate transitions (`Pending -> Draft -> Linting -> ReadyForGate -> Approved -> Stale`),
//! `--full` (`G0..G3`) and `--lite` (`G1, G3`) profiles, upstream approval barriers,
//! `SHA-256` sealing across both `.okspec/state.db` and `docs/sdd/lock.json`, and
//! automatic cascading `Stale` propagation whenever an approved artifact (or ADR)
//! is modified on disk.

use crate::config::Profile;
use crate::domain::artifact::{
    AdrLockEntry, ArtifactDocument, GateLockEntry, HashMismatch, LockFile, sha256_file,
};
use crate::error::{LintError, OkspecError, Result, StateError};
use crate::storage::{GateRecord, GateStatus, Phase, ProjectMode, StateStore};
use chrono::Utc;
use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

/// Proof token representing an active `Draft -> Linting` transition.
///
/// Forces callers to pass through [`StateMachine::begin_linting`] before completing
/// linting into `ReadyForGate` or returning to `Draft` for auto-repair.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LintingToken {
    phase: Phase,
}

impl LintingToken {
    /// Returns the gate phase currently undergoing deterministic linting.
    pub fn phase(&self) -> Phase {
        self.phase
    }
}

/// Summary of integrity checks and cascading `Stale` updates performed by [`StateMachine::sync_with_disk`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SyncReport {
    /// Raw file-level `SHA-256` mismatches detected against `docs/sdd/lock.json`.
    pub mismatches: Vec<HashMismatch>,
    /// Approved gates demoted to `Draft` because their sealed file(s) changed on disk.
    pub modified_phases: Vec<Phase>,
    /// Downstream gates transitioned to `Stale` in cascade.
    pub staled_phases: Vec<Phase>,
}

impl SyncReport {
    /// Returns `true` when all sealed gates match disk with zero drift.
    pub fn is_clean(&self) -> bool {
        self.mismatches.is_empty()
            && self.modified_phases.is_empty()
            && self.staled_phases.is_empty()
    }
}

/// Immutable receipt returned when [`StateMachine::approve_gate`] seals a gate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApprovalReceipt {
    pub phase: Phase,
    pub sha256: String,
    pub approved_at: String,
    pub upstream_hash: Option<String>,
    pub ids: Vec<String>,
    pub adrs: Vec<AdrLockEntry>,
    pub staled_downstream: Vec<Phase>,
}

/// Core SDD state machine coordinating `StateStore` (`.okspec/state.db`) and
/// `LockFile` (`docs/sdd/lock.json`).
pub struct StateMachine {
    project_root: PathBuf,
    run_id: String,
    store: StateStore,
    lock: LockFile,
}

impl StateMachine {
    /// Initializes a new SDD workspace under `project_root`, creating `docs/sdd/`,
    /// `.okspec/state.db`, and `docs/sdd/lock.json` (`REQ-001`).
    ///
    /// Fails with [`StateError::AlreadyInitialized`] if `docs/sdd/lock.json` exists and `force` is `false`.
    pub fn init(
        project_root: impl AsRef<Path>,
        project_name: impl Into<String>,
        mode: ProjectMode,
        profile: Profile,
        force: bool,
    ) -> Result<Self> {
        let root = project_root.as_ref();
        let lock_path = LockFile::default_path(root);
        if lock_path.exists() && !force {
            return Err(StateError::AlreadyInitialized { path: lock_path }.into());
        }

        let db_path = StateStore::default_state_db_path(root);
        let store = StateStore::open(&db_path)?;
        Self::init_with_store(root, store, project_name, mode, profile, force)
    }

    /// Initializes a new SDD workspace using a caller-supplied [`StateStore`]
    /// (supports `:memory:` stores for fast offline tests, `NFR-005`).
    pub fn init_with_store(
        project_root: impl AsRef<Path>,
        mut store: StateStore,
        project_name: impl Into<String>,
        mode: ProjectMode,
        profile: Profile,
        force: bool,
    ) -> Result<Self> {
        let root = project_root.as_ref().to_path_buf();
        let lock_path = LockFile::default_path(&root);
        if lock_path.exists() && !force {
            return Err(StateError::AlreadyInitialized { path: lock_path }.into());
        }

        let sdd_dir = root.join("docs").join("sdd");
        fs::create_dir_all(&sdd_dir).map_err(|err| OkspecError::io_with_path(&sdd_dir, err))?;

        let name = project_name.into();
        let run = store.create_run(&name, mode, profile)?;
        store.init_gates_for_run(&run.id, profile)?;

        let lock = LockFile::new(name, mode, profile);
        lock.save(&lock_path)?;

        Ok(Self {
            project_root: root,
            run_id: run.id,
            store,
            lock,
        })
    }

    /// Opens an existing `okspec` workspace from `docs/sdd/lock.json` and `.okspec/state.db`.
    ///
    /// If `.okspec/state.db` does not exist yet (e.g. a fresh Git clone containing only
    /// `docs/sdd/lock.json`), the local SQLite state is automatically hydrated from `lock.json`.
    pub fn open(project_root: impl AsRef<Path>) -> Result<Self> {
        let root = project_root.as_ref();
        let lock_path = LockFile::default_path(root);
        if !lock_path.exists() {
            return Err(StateError::NotInitialized {
                path: root.to_path_buf(),
            }
            .into());
        }

        let db_path = StateStore::default_state_db_path(root);
        let store = StateStore::open(&db_path)?;
        Self::open_with_store(root, store)
    }

    /// Opens an existing `okspec` workspace using a caller-supplied [`StateStore`].
    pub fn open_with_store(project_root: impl AsRef<Path>, store: StateStore) -> Result<Self> {
        let root = project_root.as_ref().to_path_buf();
        let lock_path = LockFile::default_path(&root);
        if !lock_path.exists() {
            return Err(StateError::NotInitialized { path: root }.into());
        }

        let lock = LockFile::load(&lock_path)?;
        let run_id = match store.get_latest_run()? {
            Some(run) => {
                // Ensure every gate present in lock.json exists in state.db.
                for (&phase, entry) in &lock.gates {
                    if store.get_gate(&run.id, phase)?.is_none() {
                        let gate = GateRecord {
                            id: uuid::Uuid::new_v4().to_string(),
                            run_id: run.id.clone(),
                            phase,
                            status: entry.status,
                            approved_hash: entry.sha256.clone(),
                            approved_at: entry.approved_at.clone(),
                        };
                        store.upsert_gate(&gate)?;
                    }
                }
                run.id
            }
            None => {
                // Fresh clone: hydrate SQLite run + gates + sealed artifacts from lock.json.
                let run = store.create_run(&lock.project, lock.mode, lock.profile)?;
                for (&phase, entry) in &lock.gates {
                    let gate = GateRecord {
                        id: uuid::Uuid::new_v4().to_string(),
                        run_id: run.id.clone(),
                        phase,
                        status: entry.status,
                        approved_hash: entry.sha256.clone(),
                        approved_at: entry.approved_at.clone(),
                    };
                    store.upsert_gate(&gate)?;

                    if entry.status == GateStatus::Approved
                        && let Some(hash) = &entry.sha256
                    {
                        store.upsert_artifact(&gate.id, &entry.artifact, hash, true)?;
                    }
                }
                run.id
            }
        };

        Ok(Self {
            project_root: root,
            run_id,
            store,
            lock,
        })
    }

    /// Ensures `.okspec/` is listed in `<project_root>/.gitignore` (creating it if absent).
    /// Returns `Ok(true)` if `.gitignore` was created or updated, `Ok(false)` if already present.
    pub fn ensure_gitignore_ignores_okspec(project_root: impl AsRef<Path>) -> Result<bool> {
        let gitignore_path = project_root.as_ref().join(".gitignore");
        let existing = match fs::read_to_string(&gitignore_path) {
            Ok(content) => content,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => String::new(),
            Err(err) => return Err(OkspecError::io_with_path(&gitignore_path, err)),
        };

        let already_ignored = existing.lines().any(|line| {
            let trimmed = line.trim();
            trimmed == ".okspec/" || trimmed == ".okspec" || trimmed == "/.okspec/"
        });

        if already_ignored {
            return Ok(false);
        }

        let mut updated = existing;
        if !updated.is_empty() && !updated.ends_with('\n') {
            updated.push('\n');
        }
        updated.push_str(".okspec/\n");
        fs::write(&gitignore_path, updated)
            .map_err(|err| OkspecError::io_with_path(&gitignore_path, err))?;
        Ok(true)
    }

    pub fn project_root(&self) -> &Path {
        &self.project_root
    }

    pub fn run_id(&self) -> &str {
        &self.run_id
    }

    pub fn profile(&self) -> Profile {
        self.lock.profile
    }

    pub fn mode(&self) -> ProjectMode {
        self.lock.mode
    }

    pub fn lockfile(&self) -> &LockFile {
        &self.lock
    }

    pub fn store(&self) -> &StateStore {
        &self.store
    }

    pub fn store_mut(&mut self) -> &mut StateStore {
        &mut self.store
    }

    /// Returns all active gates in canonical phase order (`G0 -> G3`).
    pub fn gates(&self) -> Result<Vec<GateRecord>> {
        self.store.list_gates(&self.run_id)
    }

    /// Returns the gate record for `phase`, failing if `phase` is inactive in this profile.
    pub fn gate(&self, phase: Phase) -> Result<GateRecord> {
        self.ensure_phase_in_profile(phase)?;
        self.store
            .get_gate(&self.run_id, phase)?
            .ok_or_else(|| {
                StateError::PhaseNotInProfile {
                    phase: phase.to_string(),
                    profile: self.lock.profile.to_string(),
                }
                .into()
            })
    }

    /// Returns the first active phase in profile order that is not yet `Approved`, if any.
    pub fn next_actionable_phase(&self) -> Result<Option<Phase>> {
        for &phase in self.active_phases() {
            let gate = self.gate(phase)?;
            if gate.status != GateStatus::Approved {
                return Ok(Some(phase));
            }
        }
        Ok(None)
    }

    /// Lists all active phases currently in [`GateStatus::Stale`].
    pub fn stale_phases(&self) -> Result<Vec<Phase>> {
        let mut stale = Vec::new();
        for &phase in self.active_phases() {
            if self.gate(phase)?.status == GateStatus::Stale {
                stale.push(phase);
            }
        }
        Ok(stale)
    }

    /// Recalculates `SHA-256` hashes for every `Approved` gate (and ADR) on disk against
    /// `docs/sdd/lock.json`.
    ///
    /// If an approved artifact was modified outside `okspec`:
    /// 1. That gate is demoted to `Draft` (clearing its approval seal and marking its
    ///    artifact `lint_passed = false` so it must be re-linted and re-approved).
    /// 2. Every downstream active gate in `Approved` or `ReadyForGate` cascades to `Stale`.
    /// 3. Changes are persisted to both `.okspec/state.db` and `docs/sdd/lock.json`.
    pub fn sync_with_disk(&mut self) -> Result<SyncReport> {
        let raw_mismatches = self.lock.verify_hashes(&self.project_root)?;

        // Only consider hash mismatches on gates that are currently `Approved`.
        let mut active_mismatches = Vec::new();
        let mut modified_set = BTreeSet::new();
        for mismatch in raw_mismatches {
            if let Ok(gate) = self.gate(mismatch.phase)
                && gate.status == GateStatus::Approved
            {
                modified_set.insert(mismatch.phase);
                active_mismatches.push(mismatch);
            }
        }

        let mut staled_set = BTreeSet::new();
        let mut changed = false;

        // Demote modified approved gates to Draft and cascade Stale downstream.
        for &phase in &modified_set {
            self.set_gate_state(phase, GateStatus::Draft, None, None)?;
            self.mark_gate_artifacts_unlinted(phase)?;
            changed = true;

            for downstream in self.downstream_phases(phase) {
                let current = self.gate(downstream)?.status;
                if matches!(current, GateStatus::Approved | GateStatus::ReadyForGate) {
                    self.mark_gate_stale(downstream)?;
                    staled_set.insert(downstream);
                }
            }
        }

        // Also guarantee upstream_hash consistency for any remaining Approved downstream gates.
        let active = self.active_phases().to_vec();
        for window in active.windows(2) {
            let upstream = window[0];
            let downstream = window[1];
            let up_gate = self.gate(upstream)?;
            let down_gate = self.gate(downstream)?;

            if down_gate.status == GateStatus::Approved {
                let recorded_upstream_hash = self
                    .lock
                    .gates
                    .get(&downstream)
                    .and_then(|entry| entry.upstream_hash.as_deref());

                let upstream_inconsistent = up_gate.status != GateStatus::Approved
                    || up_gate.approved_hash.as_deref() != recorded_upstream_hash;

                if upstream_inconsistent {
                    self.mark_gate_stale(downstream)?;
                    staled_set.insert(downstream);
                    changed = true;

                    for further in self.downstream_phases(downstream) {
                        let status = self.gate(further)?.status;
                        if matches!(status, GateStatus::Approved | GateStatus::ReadyForGate) {
                            self.mark_gate_stale(further)?;
                            staled_set.insert(further);
                        }
                    }
                }
            }
        }

        if changed {
            self.save_lock()?;
        }

        Ok(SyncReport {
            mismatches: active_mismatches,
            modified_phases: modified_set.into_iter().collect(),
            staled_phases: staled_set.into_iter().collect(),
        })
    }

    /// Transitions a gate into [`GateStatus::Draft`] (`Pending | Draft | ReadyForGate | Approved -> Draft`).
    ///
    /// Blocks if any upstream gate is not `Approved` or is `Stale`. If the gate is currently `Stale`,
    /// rejects the transition and directs the caller to [`Self::refresh_stale`] (`okspec next --refresh`).
    /// Re-opening an `Approved` gate cascades `Stale` to downstream `Approved`/`ReadyForGate` gates.
    pub fn begin_draft(&mut self, phase: Phase) -> Result<GateRecord> {
        self.sync_with_disk()?;
        self.ensure_phase_in_profile(phase)?;
        self.ensure_upstream_approved(phase)?;

        let current = self.gate(phase)?;
        match current.status {
            GateStatus::Pending | GateStatus::Draft | GateStatus::ReadyForGate => {
                let updated = self.set_gate_state(phase, GateStatus::Draft, None, None)?;
                self.save_lock()?;
                Ok(updated)
            }
            GateStatus::Approved => {
                let updated = self.set_gate_state(phase, GateStatus::Draft, None, None)?;
                self.mark_gate_artifacts_unlinted(phase)?;
                self.cascade_stale_downstream(phase)?;
                self.save_lock()?;
                Ok(updated)
            }
            GateStatus::Stale => Err(StateError::InvalidTransition {
                phase: phase.to_string(),
                from: current.status.to_string(),
                to: "draft (usa `okspec next --refresh` para reconciliar un gate Stale)"
                    .to_string(),
            }
            .into()),
        }
    }

    /// Transitions a [`GateStatus::Stale`] gate back to [`GateStatus::Draft`] (`okspec next --refresh`),
    /// provided all upstream gates are currently `Approved`.
    pub fn refresh_stale(&mut self, phase: Phase) -> Result<GateRecord> {
        self.sync_with_disk()?;
        self.ensure_phase_in_profile(phase)?;
        self.ensure_upstream_approved(phase)?;

        let current = self.gate(phase)?;
        if current.status != GateStatus::Stale {
            return Err(StateError::InvalidTransition {
                phase: phase.to_string(),
                from: current.status.to_string(),
                to: "draft (refresh solo aplica a gates en estado stale)".to_string(),
            }
            .into());
        }

        let updated = self.set_gate_state(phase, GateStatus::Draft, None, None)?;
        self.mark_gate_artifacts_unlinted(phase)?;
        self.save_lock()?;
        Ok(updated)
    }

    /// Begins deterministic linting (`Draft -> Linting`), returning a [`LintingToken`] proof.
    ///
    /// Requires the gate to be in `Draft` and its Markdown file to exist on disk.
    pub fn begin_linting(&self, phase: Phase) -> Result<LintingToken> {
        self.ensure_phase_in_profile(phase)?;
        let current = self.gate(phase)?;
        if current.status != GateStatus::Draft {
            return Err(StateError::InvalidTransition {
                phase: phase.to_string(),
                from: current.status.to_string(),
                to: "linting".to_string(),
            }
            .into());
        }

        let artifact_path = self.artifact_full_path(phase);
        if !artifact_path.exists() {
            return Err(OkspecError::io_with_path(
                artifact_path,
                std::io::Error::new(
                    std::io::ErrorKind::NotFound,
                    "Gate draft does not exist on disk yet",
                ),
            ));
        }

        Ok(LintingToken { phase })
    }

    /// Records a failed lint pass during the bounded auto-repair loop (`Linting -> AutoRepair -> Draft`),
    /// leaving the gate in `Draft` with `lint_passed = false`.
    pub fn fail_lint_for_repair(&mut self, token: LintingToken) -> Result<GateRecord> {
        let gate = self.gate(token.phase)?;
        let rel_path = token.phase.artifact_rel_path();
        let hash = sha256_file(self.artifact_full_path(token.phase))?;
        self.store.upsert_artifact(&gate.id, rel_path, &hash, false)?;
        Ok(gate)
    }

    /// Completes linting (`Linting -> ReadyForGate`) and persists `lint_passed` in SQLite.
    ///
    /// When `lint_passed` is `false` (e.g. after exhausting 2 auto-repair retries per `REQ-005`),
    /// the gate still moves to `ReadyForGate` for human inspection, while [`Self::approve_gate`]
    /// remains strictly blocked until the artifact passes linting cleanly.
    pub fn complete_linting(
        &mut self,
        token: LintingToken,
        lint_passed: bool,
    ) -> Result<GateRecord> {
        let gate = self.gate(token.phase)?;
        let rel_path = token.phase.artifact_rel_path();
        let hash = sha256_file(self.artifact_full_path(token.phase))?;

        self.store
            .upsert_artifact(&gate.id, rel_path, &hash, lint_passed)?;

        let updated = self.set_gate_state(token.phase, GateStatus::ReadyForGate, None, None)?;
        self.save_lock()?;
        Ok(updated)
    }

    /// Approves and cryptographically seals a `ReadyForGate` phase (`REQ-002`, `REQ-005`):
    ///
    /// 1. Synchronizes disk hashes and verifies all upstream gates are `Approved` (none `Stale`).
    /// 2. Verifies the gate is `ReadyForGate` and passed the Spec Linter on the exact bytes on disk.
    /// 3. Stamps `status: approved`, `approved_at`, and `upstream_hash` in the artifact frontmatter
    ///    (and in `docs/sdd/adrs/ADR-*.md` when approving `G2Arch`), then computes final `SHA-256`.
    /// 4. Persists the seal in `.okspec/state.db` and `docs/sdd/lock.json`, cascading `Stale` to
    ///    any downstream `Approved`/`ReadyForGate` gates.
    pub fn approve_gate(&mut self, phase: Phase) -> Result<ApprovalReceipt> {
        self.sync_with_disk()?;
        self.ensure_phase_in_profile(phase)?;
        let upstream_hash = self.ensure_upstream_approved(phase)?;

        let current = self.gate(phase)?;
        if current.status == GateStatus::Stale {
            return Err(StateError::StaleGatesPresent {
                phases: vec![phase.to_string()],
            }
            .into());
        }
        if current.status != GateStatus::ReadyForGate {
            return Err(StateError::InvalidTransition {
                phase: phase.to_string(),
                from: current.status.to_string(),
                to: "approved".to_string(),
            }
            .into());
        }

        let rel_path = phase.artifact_rel_path();
        let full_path = self.artifact_full_path(phase);
        let pre_seal_hash = sha256_file(&full_path)?;

        let artifact_row = self.store.get_artifact(&current.id, rel_path)?;
        match artifact_row {
            Some(row) if !row.lint_passed => {
                return Err(LintError::ValidationFailed {
                    count: 1,
                    summary: format!(
                        "Artifact '{rel_path}' has unresolved Spec Linter errors; fix them before approving '{phase}'."
                    ),
                }
                .into());
            }
            Some(row) if row.content_hash != pre_seal_hash => {
                return Err(StateError::ArtifactModifiedOutsideLock {
                    phase: phase.to_string(),
                    expected: row.content_hash,
                    actual: pre_seal_hash,
                }
                .into());
            }
            None => {
                return Err(LintError::ValidationFailed {
                    count: 1,
                    summary: format!(
                        "Artifact '{rel_path}' has not passed the Spec Linter yet; run it before approving '{phase}'."
                    ),
                }
                .into());
            }
            Some(_) => {}
        }

        let approved_at = Utc::now().format("%Y-%m-%d").to_string();

        // Update frontmatter on disk and compute the final sealed SHA-256.
        let mut doc = ArtifactDocument::from_file(&full_path)?;
        doc.frontmatter.status = GateStatus::Approved;
        doc.frontmatter.approved_at = Some(approved_at.clone());
        if let Some(ref up_hash) = upstream_hash {
            doc.frontmatter.upstream_hash = Some(up_hash.clone());
        }

        let rendered = doc.render_markdown()?;
        fs::write(&full_path, rendered.as_bytes())
            .map_err(|err| OkspecError::io_with_path(&full_path, err))?;

        let final_doc = ArtifactDocument::from_file(&full_path)?;
        let final_hash = final_doc.sha256.clone();

        let mut ids: Vec<String> = Vec::new();
        if !final_doc.frontmatter.id.trim().is_empty() && phase == Phase::G2Arch {
            ids.push(final_doc.frontmatter.id.trim().to_string());
        }
        for declared in final_doc.declared_ids() {
            if !ids.contains(&declared.id.raw) {
                ids.push(declared.id.raw);
            }
        }

        // For G2Arch, also seal any ADR Markdown files under docs/sdd/adrs/.
        let mut adr_entries = Vec::new();
        if phase == Phase::G2Arch {
            adr_entries = self.seal_adrs(&current.id, &approved_at, upstream_hash.as_deref())?;
            for adr in &adr_entries {
                if !ids.contains(&adr.id) {
                    ids.push(adr.id.clone());
                }
            }
        }

        // Persist seal in SQLite and lock.json.
        self.store
            .upsert_artifact(&current.id, rel_path, &final_hash, true)?;
        self.store.update_gate_status(
            &self.run_id,
            phase,
            GateStatus::Approved,
            Some(&final_hash),
            Some(&approved_at),
        )?;

        self.lock.gates.insert(
            phase,
            GateLockEntry {
                status: GateStatus::Approved,
                artifact: rel_path.to_string(),
                sha256: Some(final_hash.clone()),
                adrs: adr_entries.clone(),
                upstream_hash: upstream_hash.clone(),
                approved_at: Some(approved_at.clone()),
                ids: ids.clone(),
            },
        );

        let staled_downstream = self.cascade_stale_downstream(phase)?;
        self.save_lock()?;

        Ok(ApprovalReceipt {
            phase,
            sha256: final_hash,
            approved_at,
            upstream_hash,
            ids,
            adrs: adr_entries,
            staled_downstream,
        })
    }

    /// Verifies whether the project is eligible for multi-agent handoff export (`REQ-002`, `REQ-006`).
    ///
    /// Always requires `G3Plan` to have been approved; blocks when any active gate is `Stale`
    /// unless `allow_stale` is `true`.
    pub fn check_export_ready(&mut self, allow_stale: bool) -> Result<()> {
        self.sync_with_disk()?;

        let g3 = self.gate(Phase::G3Plan)?;
        let g3_ever_approved = g3.status == GateStatus::Approved
            || (g3.status == GateStatus::Stale && g3.approved_hash.is_some());

        if !g3_ever_approved {
            return Err(StateError::UpstreamNotApproved {
                target_phase: "export".to_string(),
                blocking_phase: Phase::G3Plan.to_string(),
            }
            .into());
        }

        let stale = self.stale_phases()?;
        if !stale.is_empty() && !allow_stale {
            return Err(StateError::StaleGatesPresent {
                phases: stale.into_iter().map(|p| p.to_string()).collect(),
            }
            .into());
        }

        // Also ensure no upstream gate is sitting unapproved in Pending/Draft/ReadyForGate.
        for &phase in self.active_phases() {
            let status = self.gate(phase)?.status;
            if status != GateStatus::Approved && !(allow_stale && status == GateStatus::Stale) {
                return Err(StateError::UpstreamNotApproved {
                    target_phase: "export".to_string(),
                    blocking_phase: phase.to_string(),
                }
                .into());
            }
        }

        Ok(())
    }

    // -------------------------------------------------------------------------
    // Internal helpers
    // -------------------------------------------------------------------------

    fn active_phases(&self) -> &'static [Phase] {
        Phase::for_profile(self.lock.profile)
    }

    fn ensure_phase_in_profile(&self, phase: Phase) -> Result<()> {
        if self.active_phases().contains(&phase) {
            Ok(())
        } else {
            Err(StateError::PhaseNotInProfile {
                phase: phase.to_string(),
                profile: self.lock.profile.to_string(),
            }
            .into())
        }
    }

    fn upstream_phases(&self, phase: Phase) -> Vec<Phase> {
        self.active_phases()
            .iter()
            .copied()
            .filter(|&p| p.order_index() < phase.order_index())
            .collect()
    }

    fn downstream_phases(&self, phase: Phase) -> Vec<Phase> {
        self.active_phases()
            .iter()
            .copied()
            .filter(|&p| p.order_index() > phase.order_index())
            .collect()
    }

    fn ensure_upstream_approved(&self, phase: Phase) -> Result<Option<String>> {
        let upstream = self.upstream_phases(phase);
        let mut stale_upstream = Vec::new();
        let mut first_unapproved: Option<Phase> = None;
        let mut immediate_hash: Option<String> = None;

        for up in upstream {
            let gate = self.gate(up)?;
            match gate.status {
                GateStatus::Approved => {
                    immediate_hash = gate.approved_hash;
                }
                GateStatus::Stale => {
                    stale_upstream.push(up.to_string());
                }
                _ => {
                    if first_unapproved.is_none() {
                        first_unapproved = Some(up);
                    }
                }
            }
        }

        if !stale_upstream.is_empty() {
            return Err(StateError::StaleGatesPresent {
                phases: stale_upstream,
            }
            .into());
        }

        if let Some(blocking) = first_unapproved {
            return Err(StateError::UpstreamNotApproved {
                target_phase: phase.to_string(),
                blocking_phase: blocking.to_string(),
            }
            .into());
        }

        Ok(immediate_hash)
    }

    fn artifact_full_path(&self, phase: Phase) -> PathBuf {
        self.project_root.join(phase.artifact_rel_path())
    }

    fn set_gate_state(
        &mut self,
        phase: Phase,
        status: GateStatus,
        approved_hash: Option<&str>,
        approved_at: Option<&str>,
    ) -> Result<GateRecord> {
        let updated = self.store.update_gate_status(
            &self.run_id,
            phase,
            status,
            approved_hash,
            approved_at,
        )?;

        let entry = self
            .lock
            .gates
            .entry(phase)
            .or_insert_with(|| GateLockEntry {
                status,
                artifact: phase.artifact_rel_path().to_string(),
                sha256: None,
                adrs: Vec::new(),
                upstream_hash: None,
                approved_at: None,
                ids: Vec::new(),
            });

        entry.status = status;
        entry.sha256 = approved_hash.map(str::to_string);
        entry.approved_at = approved_at.map(str::to_string);
        if status != GateStatus::Approved && status != GateStatus::Stale {
            entry.adrs.clear();
        }

        Ok(updated)
    }

    fn mark_gate_stale(&mut self, phase: Phase) -> Result<()> {
        let existing = self.gate(phase)?;
        self.store.update_gate_status(
            &self.run_id,
            phase,
            GateStatus::Stale,
            existing.approved_hash.as_deref(),
            existing.approved_at.as_deref(),
        )?;

        if let Some(entry) = self.lock.gates.get_mut(&phase) {
            entry.status = GateStatus::Stale;
        }
        Ok(())
    }

    fn cascade_stale_downstream(&mut self, phase: Phase) -> Result<Vec<Phase>> {
        let mut staled = Vec::new();
        for downstream in self.downstream_phases(phase) {
            let status = self.gate(downstream)?.status;
            if matches!(status, GateStatus::Approved | GateStatus::ReadyForGate) {
                self.mark_gate_stale(downstream)?;
                staled.push(downstream);
            }
        }
        Ok(staled)
    }

    fn mark_gate_artifacts_unlinted(&self, phase: Phase) -> Result<()> {
        let gate = self.gate(phase)?;
        for artifact in self.store.list_artifacts_for_gate(&gate.id)? {
            self.store.upsert_artifact(
                &gate.id,
                &artifact.file_path,
                &artifact.content_hash,
                false,
            )?;
        }
        Ok(())
    }

    fn seal_adrs(
        &self,
        gate_id: &str,
        approved_at: &str,
        upstream_hash: Option<&str>,
    ) -> Result<Vec<AdrLockEntry>> {
        let adrs_dir = self.project_root.join("docs").join("sdd").join("adrs");
        if !adrs_dir.exists() {
            return Ok(Vec::new());
        }

        let mut adr_paths = Vec::new();
        for entry in
            fs::read_dir(&adrs_dir).map_err(|err| OkspecError::io_with_path(&adrs_dir, err))?
        {
            let entry = entry.map_err(|err| OkspecError::io_with_path(&adrs_dir, err))?;
            let path = entry.path();
            if path.is_file()
                && path.extension().and_then(|e| e.to_str()) == Some("md")
                && path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|name| name.starts_with("ADR-"))
            {
                adr_paths.push(path);
            }
        }
        adr_paths.sort();

        let mut sealed = Vec::new();
        for path in adr_paths {
            let mut adr_doc = ArtifactDocument::from_file(&path)?;
            adr_doc.frontmatter.status = GateStatus::Approved;
            adr_doc.frontmatter.approved_at = Some(approved_at.to_string());
            if let Some(up) = upstream_hash {
                adr_doc.frontmatter.upstream_hash = Some(up.to_string());
            }

            let rendered = adr_doc.render_markdown()?;
            fs::write(&path, rendered.as_bytes())
                .map_err(|err| OkspecError::io_with_path(&path, err))?;

            let sha256 = sha256_file(&path)?;
            let file_name = path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or_default();
            let rel_path = format!("docs/sdd/adrs/{file_name}");

            self.store
                .upsert_artifact(gate_id, &rel_path, &sha256, true)?;

            sealed.push(AdrLockEntry {
                id: adr_doc.frontmatter.id,
                path: rel_path,
                sha256,
            });
        }

        Ok(sealed)
    }

    fn save_lock(&self) -> Result<()> {
        let lock_path = LockFile::default_path(&self.project_root);
        self.lock.save(&lock_path)
    }
}
