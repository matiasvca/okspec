//! SQLite storage engine and embedded schema migrations for `.okspec/state.db`
//! (`REQ-002`, `NFR-002`, `NFR-005`, `ADR-003`).

use crate::config::Profile;
use crate::error::{OkspecError, Result, StorageError};
use crate::storage::{
    ArtifactRecord, DriftReportRecord, GateRecord, GateStatus, Phase, ProjectMode,
    RoutingDecisionRecord, RoutingTier, RunRecord, TaskProgressRecord, TaskStatus,
};
use chrono::Utc;
use rusqlite::{Connection, OptionalExtension, params};
use std::fs;
use std::path::{Path, PathBuf};
use std::str::FromStr;
use uuid::Uuid;

struct Migration {
    version: i64,
    name: &'static str,
    sql: &'static str,
}

const MIGRATIONS: &[Migration] = &[Migration {
    version: 1,
    name: "001_initial_state_schema",
    sql: r#"
CREATE TABLE IF NOT EXISTS runs (
    id TEXT PRIMARY KEY,
    name TEXT NOT NULL,
    mode TEXT NOT NULL CHECK (mode IN ('greenfield', 'brownfield')),
    profile TEXT NOT NULL CHECK (profile IN ('full', 'lite')),
    created_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS gates (
    id TEXT PRIMARY KEY,
    run_id TEXT NOT NULL REFERENCES runs(id) ON DELETE CASCADE,
    phase TEXT NOT NULL CHECK (phase IN ('g0_intent', 'g1_spec', 'g2_arch', 'g3_plan')),
    status TEXT NOT NULL CHECK (status IN ('pending', 'draft', 'ready_for_gate', 'approved', 'stale')),
    approved_hash TEXT,
    approved_at TEXT,
    UNIQUE (run_id, phase)
);

CREATE INDEX IF NOT EXISTS idx_gates_run_id ON gates(run_id);

CREATE TABLE IF NOT EXISTS artifacts (
    id TEXT PRIMARY KEY,
    gate_id TEXT NOT NULL REFERENCES gates(id) ON DELETE CASCADE,
    file_path TEXT NOT NULL,
    content_hash TEXT NOT NULL,
    lint_passed INTEGER NOT NULL DEFAULT 0 CHECK (lint_passed IN (0, 1)),
    UNIQUE (gate_id, file_path)
);

CREATE INDEX IF NOT EXISTS idx_artifacts_gate_id ON artifacts(gate_id);

CREATE TABLE IF NOT EXISTS trace_links (
    id TEXT PRIMARY KEY,
    run_id TEXT NOT NULL REFERENCES runs(id) ON DELETE CASCADE,
    source_id TEXT NOT NULL,
    target_id TEXT NOT NULL,
    link_type TEXT NOT NULL CHECK (link_type IN ('derives', 'satisfies', 'implements')),
    UNIQUE (run_id, source_id, target_id, link_type)
);

CREATE INDEX IF NOT EXISTS idx_trace_links_run_id ON trace_links(run_id);

CREATE TABLE IF NOT EXISTS routing_decisions (
    id TEXT PRIMARY KEY,
    run_id TEXT NOT NULL REFERENCES runs(id) ON DELETE CASCADE,
    phase TEXT NOT NULL,
    tier TEXT NOT NULL CHECK (tier IN ('local_fast', 'local_strong', 'cloud_byok')),
    provider TEXT NOT NULL CHECK (length(trim(provider)) > 0),
    model TEXT NOT NULL,
    kb_top_similarity REAL NOT NULL DEFAULT 0.0,
    prompt_tokens INTEGER NOT NULL DEFAULT 0,
    completion_tokens INTEGER NOT NULL DEFAULT 0,
    estimated_cost_usd REAL NOT NULL DEFAULT 0.0,
    latency_ms INTEGER NOT NULL DEFAULT 0,
    reason TEXT NOT NULL,
    fallback_from TEXT,
    created_at TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_routing_decisions_run_id ON routing_decisions(run_id);
CREATE INDEX IF NOT EXISTS idx_routing_decisions_created_at ON routing_decisions(created_at);

CREATE TABLE IF NOT EXISTS task_progress (
    task_id TEXT NOT NULL,
    run_id TEXT NOT NULL REFERENCES runs(id) ON DELETE CASCADE,
    status TEXT NOT NULL CHECK (status IN ('todo', 'in_progress', 'done', 'blocked')),
    note TEXT,
    updated_at TEXT NOT NULL,
    PRIMARY KEY (run_id, task_id)
);

CREATE INDEX IF NOT EXISTS idx_task_progress_status ON task_progress(run_id, status);

CREATE TABLE IF NOT EXISTS drift_reports (
    id TEXT PRIMARY KEY,
    run_id TEXT NOT NULL REFERENCES runs(id) ON DELETE CASCADE,
    ref_id TEXT NOT NULL,
    description TEXT NOT NULL,
    created_at TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_drift_reports_run_id ON drift_reports(run_id);
"#,
}];

/// Embedded SQLite store backing `.okspec/state.db`.
pub struct StateStore {
    conn: Connection,
}

impl StateStore {
    /// Returns the conventional `.okspec/state.db` path inside a project directory.
    pub fn default_state_db_path(project_root: impl AsRef<Path>) -> PathBuf {
        project_root.as_ref().join(".okspec").join("state.db")
    }

    /// Opens (or creates) a file-backed SQLite state database and applies pending migrations.
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref();
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent).map_err(|err| OkspecError::io_with_path(parent, err))?;
        }

        let conn = Connection::open(path).map_err(|err| StorageError::OpenFailed {
            path: path.display().to_string(),
            detail: err.to_string(),
        })?;

        let mut store = Self { conn };
        store.configure_connection(true)?;
        store.run_migrations()?;
        Ok(store)
    }

    /// Opens an isolated in-memory SQLite database (`:memory:`) and applies all migrations.
    pub fn open_in_memory() -> Result<Self> {
        let conn = Connection::open_in_memory().map_err(|err| StorageError::OpenFailed {
            path: ":memory:".to_string(),
            detail: err.to_string(),
        })?;

        let mut store = Self { conn };
        store.configure_connection(false)?;
        store.run_migrations()?;
        Ok(store)
    }

    /// Exposes the underlying `rusqlite::Connection` for integration extensions.
    pub fn connection(&self) -> &Connection {
        &self.conn
    }

    fn configure_connection(&self, enable_wal: bool) -> Result<()> {
        self.conn
            .execute_batch("PRAGMA foreign_keys = ON; PRAGMA busy_timeout = 5000;")
            .map_err(|err| StorageError::QueryFailed {
                operation: "configure_pragmas".to_string(),
                detail: err.to_string(),
            })?;

        if enable_wal {
            self.conn
                .pragma_update(None, "journal_mode", "WAL")
                .map_err(|err| StorageError::QueryFailed {
                    operation: "enable_wal".to_string(),
                    detail: err.to_string(),
                })?;
        }

        Ok(())
    }

    /// Applies any unapplied embedded migrations idempotently inside atomic transactions.
    pub fn run_migrations(&mut self) -> Result<()> {
        self.conn
            .execute_batch(
                r#"
CREATE TABLE IF NOT EXISTS schema_migrations (
    version INTEGER PRIMARY KEY,
    name TEXT NOT NULL,
    applied_at TEXT NOT NULL
);
"#,
            )
            .map_err(|err| StorageError::MigrationFailed {
                version: 0,
                detail: err.to_string(),
            })?;

        for migration in MIGRATIONS {
            let already_applied: bool = self
                .conn
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM schema_migrations WHERE version = ?1)",
                    params![migration.version],
                    |row| row.get::<_, i64>(0),
                )
                .map(|v| v != 0)
                .map_err(|err| StorageError::MigrationFailed {
                    version: migration.version,
                    detail: err.to_string(),
                })?;

            if already_applied {
                continue;
            }

            let tx = self
                .conn
                .transaction()
                .map_err(|err| StorageError::MigrationFailed {
                    version: migration.version,
                    detail: err.to_string(),
                })?;

            tx.execute_batch(migration.sql)
                .map_err(|err| StorageError::MigrationFailed {
                    version: migration.version,
                    detail: err.to_string(),
                })?;

            let now = Utc::now().to_rfc3339();
            tx.execute(
                "INSERT INTO schema_migrations (version, name, applied_at) VALUES (?1, ?2, ?3)",
                params![migration.version, migration.name, now],
            )
            .map_err(|err| StorageError::MigrationFailed {
                version: migration.version,
                detail: err.to_string(),
            })?;

            tx.commit().map_err(|err| StorageError::MigrationFailed {
                version: migration.version,
                detail: err.to_string(),
            })?;
        }

        Ok(())
    }

    /// Returns the sorted list of applied migration version numbers.
    pub fn applied_migration_versions(&self) -> Result<Vec<i64>> {
        let mut stmt = self
            .conn
            .prepare("SELECT version FROM schema_migrations ORDER BY version ASC")
            .map_err(|err| StorageError::QueryFailed {
                operation: "applied_migration_versions".to_string(),
                detail: err.to_string(),
            })?;

        let rows = stmt
            .query_map([], |row| row.get::<_, i64>(0))
            .map_err(|err| StorageError::QueryFailed {
                operation: "applied_migration_versions".to_string(),
                detail: err.to_string(),
            })?;

        let mut versions = Vec::new();
        for row in rows {
            versions.push(row.map_err(|err| StorageError::QueryFailed {
                operation: "applied_migration_versions".to_string(),
                detail: err.to_string(),
            })?);
        }
        Ok(versions)
    }

    /// Lists all user-defined tables currently present in the database.
    pub fn list_tables(&self) -> Result<Vec<String>> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT name FROM sqlite_master WHERE type = 'table' AND name NOT LIKE 'sqlite_%' ORDER BY name ASC",
            )
            .map_err(|err| StorageError::QueryFailed {
                operation: "list_tables".to_string(),
                detail: err.to_string(),
            })?;

        let rows = stmt
            .query_map([], |row| row.get::<_, String>(0))
            .map_err(|err| StorageError::QueryFailed {
                operation: "list_tables".to_string(),
                detail: err.to_string(),
            })?;

        let mut tables = Vec::new();
        for row in rows {
            tables.push(row.map_err(|err| StorageError::QueryFailed {
                operation: "list_tables".to_string(),
                detail: err.to_string(),
            })?);
        }
        Ok(tables)
    }

    // -------------------------------------------------------------------------
    // CRUD: runs
    // -------------------------------------------------------------------------

    /// Creates and persists a new [`RunRecord`] with a generated UUID v4 and UTC timestamp.
    pub fn create_run(
        &self,
        name: impl Into<String>,
        mode: ProjectMode,
        profile: Profile,
    ) -> Result<RunRecord> {
        let record = RunRecord {
            id: Uuid::new_v4().to_string(),
            name: name.into(),
            mode,
            profile,
            created_at: Utc::now().to_rfc3339(),
        };
        self.insert_run(&record)?;
        Ok(record)
    }

    /// Inserts an explicit [`RunRecord`] into `runs`.
    pub fn insert_run(&self, run: &RunRecord) -> Result<()> {
        self.conn
            .execute(
                "INSERT INTO runs (id, name, mode, profile, created_at) VALUES (?1, ?2, ?3, ?4, ?5)",
                params![
                    run.id,
                    run.name,
                    run.mode.as_str(),
                    profile_as_str(run.profile),
                    run.created_at,
                ],
            )
            .map_err(|err| StorageError::QueryFailed {
                operation: "insert_run".to_string(),
                detail: err.to_string(),
            })?;
        Ok(())
    }

    /// Fetches a run by its ID, returning `Ok(None)` if it does not exist.
    pub fn get_run(&self, run_id: &str) -> Result<Option<RunRecord>> {
        let raw = self
            .conn
            .query_row(
                "SELECT id, name, mode, profile, created_at FROM runs WHERE id = ?1",
                params![run_id],
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, String>(2)?,
                        row.get::<_, String>(3)?,
                        row.get::<_, String>(4)?,
                    ))
                },
            )
            .optional()
            .map_err(|err| StorageError::QueryFailed {
                operation: "get_run".to_string(),
                detail: err.to_string(),
            })?;

        raw.map(parse_run_tuple).transpose()
    }

    /// Returns the most recently inserted run, if any.
    pub fn get_latest_run(&self) -> Result<Option<RunRecord>> {
        let raw = self
            .conn
            .query_row(
                "SELECT id, name, mode, profile, created_at FROM runs ORDER BY rowid DESC LIMIT 1",
                [],
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, String>(2)?,
                        row.get::<_, String>(3)?,
                        row.get::<_, String>(4)?,
                    ))
                },
            )
            .optional()
            .map_err(|err| StorageError::QueryFailed {
                operation: "get_latest_run".to_string(),
                detail: err.to_string(),
            })?;

        raw.map(parse_run_tuple).transpose()
    }

    /// Lists all runs ordered from oldest to newest.
    pub fn list_runs(&self) -> Result<Vec<RunRecord>> {
        let mut stmt = self
            .conn
            .prepare("SELECT id, name, mode, profile, created_at FROM runs ORDER BY rowid ASC")
            .map_err(|err| StorageError::QueryFailed {
                operation: "list_runs".to_string(),
                detail: err.to_string(),
            })?;

        let rows = stmt
            .query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, String>(4)?,
                ))
            })
            .map_err(|err| StorageError::QueryFailed {
                operation: "list_runs".to_string(),
                detail: err.to_string(),
            })?;

        let mut runs = Vec::new();
        for row in rows {
            let tuple = row.map_err(|err| StorageError::QueryFailed {
                operation: "list_runs".to_string(),
                detail: err.to_string(),
            })?;
            runs.push(parse_run_tuple(tuple)?);
        }
        Ok(runs)
    }

    /// Updates a run's name, mode, or profile. Returns `StorageError::NotFound` if absent.
    pub fn update_run(
        &self,
        run_id: &str,
        name: &str,
        mode: ProjectMode,
        profile: Profile,
    ) -> Result<RunRecord> {
        let updated = self
            .conn
            .execute(
                "UPDATE runs SET name = ?1, mode = ?2, profile = ?3 WHERE id = ?4",
                params![name, mode.as_str(), profile_as_str(profile), run_id],
            )
            .map_err(|err| StorageError::QueryFailed {
                operation: "update_run".to_string(),
                detail: err.to_string(),
            })?;

        if updated == 0 {
            return Err(StorageError::NotFound {
                entity: "run".to_string(),
                id: run_id.to_string(),
            }
            .into());
        }

        self.get_run(run_id)?.ok_or_else(|| {
            StorageError::NotFound {
                entity: "run".to_string(),
                id: run_id.to_string(),
            }
            .into()
        })
    }

    /// Deletes a run (cascading to its gates, artifacts, trace links, metrics, and drift reports).
    pub fn delete_run(&self, run_id: &str) -> Result<bool> {
        let deleted = self
            .conn
            .execute("DELETE FROM runs WHERE id = ?1", params![run_id])
            .map_err(|err| StorageError::QueryFailed {
                operation: "delete_run".to_string(),
                detail: err.to_string(),
            })?;
        Ok(deleted > 0)
    }

    // -------------------------------------------------------------------------
    // CRUD: gates
    // -------------------------------------------------------------------------

    /// Creates a new gate row for a `(run_id, phase)` pair.
    pub fn create_gate(
        &self,
        run_id: &str,
        phase: Phase,
        status: GateStatus,
    ) -> Result<GateRecord> {
        let gate = GateRecord {
            id: Uuid::new_v4().to_string(),
            run_id: run_id.to_string(),
            phase,
            status,
            approved_hash: None,
            approved_at: None,
        };
        self.upsert_gate(&gate)?;
        Ok(gate)
    }

    /// Initializes all `Pending` gates required by `profile` for a given `run_id` atomically.
    pub fn init_gates_for_run(&mut self, run_id: &str, profile: Profile) -> Result<Vec<GateRecord>> {
        let tx = self
            .conn
            .transaction()
            .map_err(|err| StorageError::QueryFailed {
                operation: "init_gates_for_run".to_string(),
                detail: err.to_string(),
            })?;

        let mut created = Vec::new();
        for &phase in Phase::for_profile(profile) {
            let gate = GateRecord {
                id: Uuid::new_v4().to_string(),
                run_id: run_id.to_string(),
                phase,
                status: GateStatus::Pending,
                approved_hash: None,
                approved_at: None,
            };
            tx.execute(
                "INSERT INTO gates (id, run_id, phase, status, approved_hash, approved_at) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params![
                    gate.id,
                    gate.run_id,
                    gate.phase.as_str(),
                    gate.status.as_str(),
                    gate.approved_hash,
                    gate.approved_at,
                ],
            )
            .map_err(|err| StorageError::QueryFailed {
                operation: "init_gates_for_run".to_string(),
                detail: err.to_string(),
            })?;
            created.push(gate);
        }

        tx.commit().map_err(|err| StorageError::QueryFailed {
            operation: "init_gates_for_run".to_string(),
            detail: err.to_string(),
        })?;

        Ok(created)
    }

    /// Inserts or updates a gate keyed by `(run_id, phase)`.
    pub fn upsert_gate(&self, gate: &GateRecord) -> Result<()> {
        self.conn
            .execute(
                r#"
INSERT INTO gates (id, run_id, phase, status, approved_hash, approved_at)
VALUES (?1, ?2, ?3, ?4, ?5, ?6)
ON CONFLICT(run_id, phase) DO UPDATE SET
    status = excluded.status,
    approved_hash = excluded.approved_hash,
    approved_at = excluded.approved_at
"#,
                params![
                    gate.id,
                    gate.run_id,
                    gate.phase.as_str(),
                    gate.status.as_str(),
                    gate.approved_hash,
                    gate.approved_at,
                ],
            )
            .map_err(|err| StorageError::QueryFailed {
                operation: "upsert_gate".to_string(),
                detail: err.to_string(),
            })?;
        Ok(())
    }

    /// Fetches the gate for a specific `(run_id, phase)`, if present.
    pub fn get_gate(&self, run_id: &str, phase: Phase) -> Result<Option<GateRecord>> {
        let raw = self
            .conn
            .query_row(
                "SELECT id, run_id, phase, status, approved_hash, approved_at \
                 FROM gates WHERE run_id = ?1 AND phase = ?2",
                params![run_id, phase.as_str()],
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, String>(2)?,
                        row.get::<_, String>(3)?,
                        row.get::<_, Option<String>>(4)?,
                        row.get::<_, Option<String>>(5)?,
                    ))
                },
            )
            .optional()
            .map_err(|err| StorageError::QueryFailed {
                operation: "get_gate".to_string(),
                detail: err.to_string(),
            })?;

        raw.map(parse_gate_tuple).transpose()
    }

    /// Lists all gates belonging to `run_id`, sorted in canonical phase order (`G0 -> G3`).
    pub fn list_gates(&self, run_id: &str) -> Result<Vec<GateRecord>> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT id, run_id, phase, status, approved_hash, approved_at \
                 FROM gates WHERE run_id = ?1",
            )
            .map_err(|err| StorageError::QueryFailed {
                operation: "list_gates".to_string(),
                detail: err.to_string(),
            })?;

        let rows = stmt
            .query_map(params![run_id], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, Option<String>>(4)?,
                    row.get::<_, Option<String>>(5)?,
                ))
            })
            .map_err(|err| StorageError::QueryFailed {
                operation: "list_gates".to_string(),
                detail: err.to_string(),
            })?;

        let mut gates = Vec::new();
        for row in rows {
            let tuple = row.map_err(|err| StorageError::QueryFailed {
                operation: "list_gates".to_string(),
                detail: err.to_string(),
            })?;
            gates.push(parse_gate_tuple(tuple)?);
        }

        gates.sort_by_key(|g| g.phase.order_index());
        Ok(gates)
    }

    /// Updates a gate's status and optional approval seal (`approved_hash`, `approved_at`).
    pub fn update_gate_status(
        &self,
        run_id: &str,
        phase: Phase,
        status: GateStatus,
        approved_hash: Option<&str>,
        approved_at: Option<&str>,
    ) -> Result<GateRecord> {
        let updated = self
            .conn
            .execute(
                "UPDATE gates SET status = ?1, approved_hash = ?2, approved_at = ?3 \
                 WHERE run_id = ?4 AND phase = ?5",
                params![
                    status.as_str(),
                    approved_hash,
                    approved_at,
                    run_id,
                    phase.as_str(),
                ],
            )
            .map_err(|err| StorageError::QueryFailed {
                operation: "update_gate_status".to_string(),
                detail: err.to_string(),
            })?;

        if updated == 0 {
            return Err(StorageError::NotFound {
                entity: "gate".to_string(),
                id: format!("{run_id}:{phase}"),
            }
            .into());
        }

        self.get_gate(run_id, phase)?.ok_or_else(|| {
            StorageError::NotFound {
                entity: "gate".to_string(),
                id: format!("{run_id}:{phase}"),
            }
            .into()
        })
    }

    // -------------------------------------------------------------------------
    // CRUD: artifacts
    // -------------------------------------------------------------------------

    /// Inserts or updates an artifact record keyed by `(gate_id, file_path)`.
    pub fn upsert_artifact(
        &self,
        gate_id: &str,
        file_path: &str,
        content_hash: &str,
        lint_passed: bool,
    ) -> Result<ArtifactRecord> {
        let id = Uuid::new_v4().to_string();
        let lint_flag: i64 = i64::from(lint_passed);

        self.conn
            .execute(
                r#"
INSERT INTO artifacts (id, gate_id, file_path, content_hash, lint_passed)
VALUES (?1, ?2, ?3, ?4, ?5)
ON CONFLICT(gate_id, file_path) DO UPDATE SET
    content_hash = excluded.content_hash,
    lint_passed = excluded.lint_passed
"#,
                params![id, gate_id, file_path, content_hash, lint_flag],
            )
            .map_err(|err| StorageError::QueryFailed {
                operation: "upsert_artifact".to_string(),
                detail: err.to_string(),
            })?;

        self.get_artifact(gate_id, file_path)?.ok_or_else(|| {
            StorageError::NotFound {
                entity: "artifact".to_string(),
                id: format!("{gate_id}:{file_path}"),
            }
            .into()
        })
    }

    /// Fetches a specific artifact row by `(gate_id, file_path)`.
    pub fn get_artifact(&self, gate_id: &str, file_path: &str) -> Result<Option<ArtifactRecord>> {
        let row = self
            .conn
            .query_row(
                "SELECT id, gate_id, file_path, content_hash, lint_passed \
                 FROM artifacts WHERE gate_id = ?1 AND file_path = ?2",
                params![gate_id, file_path],
                |row| {
                    Ok(ArtifactRecord {
                        id: row.get(0)?,
                        gate_id: row.get(1)?,
                        file_path: row.get(2)?,
                        content_hash: row.get(3)?,
                        lint_passed: row.get::<_, i64>(4)? != 0,
                    })
                },
            )
            .optional()
            .map_err(|err| StorageError::QueryFailed {
                operation: "get_artifact".to_string(),
                detail: err.to_string(),
            })?;

        Ok(row)
    }

    /// Lists all artifacts tracked under a given `gate_id`, ordered by `file_path`.
    pub fn list_artifacts_for_gate(&self, gate_id: &str) -> Result<Vec<ArtifactRecord>> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT id, gate_id, file_path, content_hash, lint_passed \
                 FROM artifacts WHERE gate_id = ?1 ORDER BY file_path ASC",
            )
            .map_err(|err| StorageError::QueryFailed {
                operation: "list_artifacts_for_gate".to_string(),
                detail: err.to_string(),
            })?;

        let rows = stmt
            .query_map(params![gate_id], |row| {
                Ok(ArtifactRecord {
                    id: row.get(0)?,
                    gate_id: row.get(1)?,
                    file_path: row.get(2)?,
                    content_hash: row.get(3)?,
                    lint_passed: row.get::<_, i64>(4)? != 0,
                })
            })
            .map_err(|err| StorageError::QueryFailed {
                operation: "list_artifacts_for_gate".to_string(),
                detail: err.to_string(),
            })?;

        let mut out = Vec::new();
        for row in rows {
            out.push(row.map_err(|err| StorageError::QueryFailed {
                operation: "list_artifacts_for_gate".to_string(),
                detail: err.to_string(),
            })?);
        }
        Ok(out)
    }

    // -------------------------------------------------------------------------
    // CRUD & Telemetry: routing_decisions (`REQ-007`, `REQ-009`, `ADR-004`)
    // -------------------------------------------------------------------------

    /// Inserts an auditable proxy routing decision row into `routing_decisions`.
    pub fn insert_routing_decision(&self, record: &RoutingDecisionRecord) -> Result<()> {
        self.conn
            .execute(
                r#"
INSERT INTO routing_decisions (
    id, run_id, phase, tier, provider, model, kb_top_similarity,
    prompt_tokens, completion_tokens, estimated_cost_usd, latency_ms,
    reason, fallback_from, created_at
) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)
"#,
                params![
                    record.id,
                    record.run_id,
                    record.phase,
                    record.tier.as_str(),
                    record.provider,
                    record.model,
                    record.kb_top_similarity,
                    record.prompt_tokens as i64,
                    record.completion_tokens as i64,
                    record.estimated_cost_usd,
                    record.latency_ms as i64,
                    record.reason,
                    record.fallback_from,
                    record.created_at,
                ],
            )
            .map_err(|err| StorageError::QueryFailed {
                operation: "insert_routing_decision".to_string(),
                detail: err.to_string(),
            })?;
        Ok(())
    }

    /// Lists recorded routing decisions in chronological order, optionally filtered by `run_id`.
    pub fn list_routing_decisions(
        &self,
        run_id: Option<&str>,
    ) -> Result<Vec<RoutingDecisionRecord>> {
        let sql = match run_id {
            Some(_) => {
                "SELECT id, run_id, phase, tier, provider, model, kb_top_similarity, \
                 prompt_tokens, completion_tokens, estimated_cost_usd, latency_ms, \
                 reason, fallback_from, created_at \
                 FROM routing_decisions WHERE run_id = ?1 ORDER BY rowid ASC"
            }
            None => {
                "SELECT id, run_id, phase, tier, provider, model, kb_top_similarity, \
                 prompt_tokens, completion_tokens, estimated_cost_usd, latency_ms, \
                 reason, fallback_from, created_at \
                 FROM routing_decisions ORDER BY rowid ASC"
            }
        };

        let mut stmt = self
            .conn
            .prepare(sql)
            .map_err(|err| StorageError::QueryFailed {
                operation: "list_routing_decisions".to_string(),
                detail: err.to_string(),
            })?;

        let map_row = |row: &rusqlite::Row<'_>| -> rusqlite::Result<RawRoutingTuple> {
            Ok((
                row.get(0)?,
                row.get(1)?,
                row.get(2)?,
                row.get(3)?,
                row.get(4)?,
                row.get(5)?,
                row.get(6)?,
                row.get(7)?,
                row.get(8)?,
                row.get(9)?,
                row.get(10)?,
                row.get(11)?,
                row.get(12)?,
                row.get(13)?,
            ))
        };

        let raw_rows: Vec<RawRoutingTuple> = match run_id {
            Some(rid) => stmt
                .query_map(params![rid], map_row)
                .map_err(|err| StorageError::QueryFailed {
                    operation: "list_routing_decisions".to_string(),
                    detail: err.to_string(),
                })?
                .collect::<std::result::Result<Vec<_>, _>>()
                .map_err(|err| StorageError::QueryFailed {
                    operation: "list_routing_decisions".to_string(),
                    detail: err.to_string(),
                })?,
            None => stmt
                .query_map([], map_row)
                .map_err(|err| StorageError::QueryFailed {
                    operation: "list_routing_decisions".to_string(),
                    detail: err.to_string(),
                })?
                .collect::<std::result::Result<Vec<_>, _>>()
                .map_err(|err| StorageError::QueryFailed {
                    operation: "list_routing_decisions".to_string(),
                    detail: err.to_string(),
                })?,
        };

        raw_rows.into_iter().map(parse_routing_tuple).collect()
    }

    /// Sums accumulated `cloud_byok` USD spend whose `created_at` starts with `year_month` (e.g. `"2026-12"`).
    pub fn monthly_cloud_spend_usd(&self, year_month: &str) -> Result<f64> {
        let prefix = format!("{year_month}%");
        let total: f64 = self
            .conn
            .query_row(
                "SELECT COALESCE(SUM(estimated_cost_usd), 0.0) \
                 FROM routing_decisions \
                 WHERE tier = 'cloud_byok' AND created_at LIKE ?1",
                params![prefix],
                |row| row.get(0),
            )
            .map_err(|err| StorageError::QueryFailed {
                operation: "monthly_cloud_spend_usd".to_string(),
                detail: err.to_string(),
            })?;
        Ok(total.max(0.0))
    }

    /// Sums accumulated `cloud_byok` USD spend in the current UTC month (`YYYY-MM`).
    pub fn current_month_cloud_spend_usd(&self) -> Result<f64> {
        let ym = Utc::now().format("%Y-%m").to_string();
        self.monthly_cloud_spend_usd(&ym)
    }

    // -------------------------------------------------------------------------
    // CRUD: task_progress & drift_reports (`REQ-010`, `REQ-011`)
    // -------------------------------------------------------------------------

    /// Inserts or updates a task progress record keyed by `(run_id, task_id)`.
    pub fn upsert_task_progress(
        &self,
        run_id: &str,
        task_id: &str,
        status: TaskStatus,
        note: Option<&str>,
    ) -> Result<TaskProgressRecord> {
        let updated_at = Utc::now().to_rfc3339();
        self.conn
            .execute(
                r#"
INSERT INTO task_progress (task_id, run_id, status, note, updated_at)
VALUES (?1, ?2, ?3, ?4, ?5)
ON CONFLICT(run_id, task_id) DO UPDATE SET
    status = excluded.status,
    note = excluded.note,
    updated_at = excluded.updated_at
"#,
                params![task_id, run_id, status.as_str(), note, updated_at],
            )
            .map_err(|err| StorageError::QueryFailed {
                operation: "upsert_task_progress".to_string(),
                detail: err.to_string(),
            })?;

        Ok(TaskProgressRecord {
            task_id: task_id.to_string(),
            run_id: run_id.to_string(),
            status,
            note: note.map(str::to_string),
            updated_at,
        })
    }

    /// Lists all tracked task progress rows for `run_id`, ordered by `task_id`.
    pub fn list_task_progress(&self, run_id: &str) -> Result<Vec<TaskProgressRecord>> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT task_id, run_id, status, note, updated_at \
                 FROM task_progress WHERE run_id = ?1 ORDER BY task_id ASC",
            )
            .map_err(|err| StorageError::QueryFailed {
                operation: "list_task_progress".to_string(),
                detail: err.to_string(),
            })?;

        let rows = stmt
            .query_map(params![run_id], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, Option<String>>(3)?,
                    row.get::<_, String>(4)?,
                ))
            })
            .map_err(|err| StorageError::QueryFailed {
                operation: "list_task_progress".to_string(),
                detail: err.to_string(),
            })?;

        let mut out = Vec::new();
        for row in rows {
            let (task_id, rid, status_str, note, updated_at) =
                row.map_err(|err| StorageError::QueryFailed {
                    operation: "list_task_progress".to_string(),
                    detail: err.to_string(),
                })?;
            out.push(TaskProgressRecord {
                task_id,
                run_id: rid,
                status: TaskStatus::from_str(&status_str)?,
                note,
                updated_at,
            });
        }
        Ok(out)
    }

    /// Inserts a traceable spec drift report against a `REQ-NNN` or `ADR-NNN`.
    pub fn insert_drift_report(
        &self,
        run_id: &str,
        ref_id: &str,
        description: &str,
    ) -> Result<DriftReportRecord> {
        let record = DriftReportRecord {
            id: Uuid::new_v4().to_string(),
            run_id: run_id.to_string(),
            ref_id: ref_id.to_string(),
            description: description.to_string(),
            created_at: Utc::now().to_rfc3339(),
        };
        self.conn
            .execute(
                "INSERT INTO drift_reports (id, run_id, ref_id, description, created_at) \
                 VALUES (?1, ?2, ?3, ?4, ?5)",
                params![
                    record.id,
                    record.run_id,
                    record.ref_id,
                    record.description,
                    record.created_at,
                ],
            )
            .map_err(|err| StorageError::QueryFailed {
                operation: "insert_drift_report".to_string(),
                detail: err.to_string(),
            })?;
        Ok(record)
    }

    /// Lists all drift reports recorded for `run_id` in chronological order.
    pub fn list_drift_reports(&self, run_id: &str) -> Result<Vec<DriftReportRecord>> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT id, run_id, ref_id, description, created_at \
                 FROM drift_reports WHERE run_id = ?1 ORDER BY rowid ASC",
            )
            .map_err(|err| StorageError::QueryFailed {
                operation: "list_drift_reports".to_string(),
                detail: err.to_string(),
            })?;

        let rows = stmt
            .query_map(params![run_id], |row| {
                Ok(DriftReportRecord {
                    id: row.get(0)?,
                    run_id: row.get(1)?,
                    ref_id: row.get(2)?,
                    description: row.get(3)?,
                    created_at: row.get(4)?,
                })
            })
            .map_err(|err| StorageError::QueryFailed {
                operation: "list_drift_reports".to_string(),
                detail: err.to_string(),
            })?;

        let mut out = Vec::new();
        for row in rows {
            out.push(row.map_err(|err| StorageError::QueryFailed {
                operation: "list_drift_reports".to_string(),
                detail: err.to_string(),
            })?);
        }
        Ok(out)
    }
}

type RawRoutingTuple = (
    String,
    String,
    String,
    String,
    String,
    String,
    f64,
    i64,
    i64,
    f64,
    i64,
    String,
    Option<String>,
    String,
);

fn parse_routing_tuple(raw: RawRoutingTuple) -> Result<RoutingDecisionRecord> {
    Ok(RoutingDecisionRecord {
        id: raw.0,
        run_id: raw.1,
        phase: raw.2,
        tier: RoutingTier::from_str(&raw.3)?,
        provider: raw.4,
        model: raw.5,
        kb_top_similarity: raw.6,
        prompt_tokens: raw.7.max(0) as u64,
        completion_tokens: raw.8.max(0) as u64,
        estimated_cost_usd: raw.9.max(0.0),
        latency_ms: raw.10.max(0) as u64,
        reason: raw.11,
        fallback_from: raw.12,
        created_at: raw.13,
    })
}

fn profile_as_str(profile: Profile) -> &'static str {
    match profile {
        Profile::Full => "full",
        Profile::Lite => "lite",
    }
}

fn parse_profile(raw: &str) -> Result<Profile> {
    match raw {
        "full" => Ok(Profile::Full),
        "lite" => Ok(Profile::Lite),
        other => Err(OkspecError::Serialization(format!(
            "Perfil desconocido en SQLite: '{other}'"
        ))),
    }
}

fn parse_run_tuple(
    (id, name, mode, profile, created_at): (String, String, String, String, String),
) -> Result<RunRecord> {
    Ok(RunRecord {
        id,
        name,
        mode: ProjectMode::from_str(&mode)?,
        profile: parse_profile(&profile)?,
        created_at,
    })
}

fn parse_gate_tuple(
    (id, run_id, phase, status, approved_hash, approved_at): (
        String,
        String,
        String,
        String,
        Option<String>,
        Option<String>,
    ),
) -> Result<GateRecord> {
    Ok(GateRecord {
        id,
        run_id,
        phase: Phase::from_str(&phase)?,
        status: GateStatus::from_str(&status)?,
        approved_hash,
        approved_at,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn storage_creates_full_schema_in_memory_and_migrations_are_idempotent() {
        let mut store = StateStore::open_in_memory().expect("abrir :memory:");

        let expected_tables = vec![
            "artifacts",
            "drift_reports",
            "gates",
            "routing_decisions",
            "runs",
            "schema_migrations",
            "task_progress",
            "trace_links",
        ];
        assert_eq!(store.list_tables().expect("list_tables"), expected_tables);
        assert_eq!(
            store.applied_migration_versions().expect("versions"),
            vec![1]
        );

        // Re-running migrations must be a no-op without duplicating rows or failing.
        store
            .run_migrations()
            .expect("segunda ejecución de migraciones debe ser idempotente");
        assert_eq!(
            store.applied_migration_versions().expect("versions"),
            vec![1]
        );
    }

    #[test]
    fn storage_runs_crud_and_latest_run_order() {
        let store = StateStore::open_in_memory().expect("open");

        assert!(store.get_latest_run().expect("latest").is_none());

        let r1 = store
            .create_run("okspec-mvp", ProjectMode::Greenfield, Profile::Full)
            .expect("create r1");
        let r2 = store
            .create_run("feature-auth", ProjectMode::Brownfield, Profile::Lite)
            .expect("create r2");

        let fetched = store.get_run(&r1.id).expect("get_run").expect("exists");
        assert_eq!(fetched, r1);

        let latest = store.get_latest_run().expect("latest").expect("exists");
        assert_eq!(latest.id, r2.id);

        let all = store.list_runs().expect("list_runs");
        assert_eq!(all.len(), 2);
        assert_eq!(all[0].id, r1.id);
        assert_eq!(all[1].id, r2.id);

        let updated = store
            .update_run(
                &r1.id,
                "okspec-v1",
                ProjectMode::Brownfield,
                Profile::Full,
            )
            .expect("update_run");
        assert_eq!(updated.name, "okspec-v1");
        assert_eq!(updated.mode, ProjectMode::Brownfield);

        assert!(store.delete_run(&r2.id).expect("delete r2"));
        assert!(!store.delete_run(&r2.id).expect("delete missing returns false"));
        assert_eq!(store.list_runs().expect("list_runs").len(), 1);
    }

    #[test]
    fn storage_gates_crud_profile_initialization_and_cascade_delete() {
        let mut store = StateStore::open_in_memory().expect("open");

        let full_run = store
            .create_run("full-project", ProjectMode::Greenfield, Profile::Full)
            .expect("create full_run");
        let full_gates = store
            .init_gates_for_run(&full_run.id, Profile::Full)
            .expect("init full gates");
        assert_eq!(full_gates.len(), 4);
        assert_eq!(
            full_gates.iter().map(|g| g.phase).collect::<Vec<_>>(),
            vec![Phase::G0Intent, Phase::G1Spec, Phase::G2Arch, Phase::G3Plan]
        );

        let lite_run = store
            .create_run("lite-feature", ProjectMode::Brownfield, Profile::Lite)
            .expect("create lite_run");
        let lite_gates = store
            .init_gates_for_run(&lite_run.id, Profile::Lite)
            .expect("init lite gates");
        assert_eq!(
            lite_gates.iter().map(|g| g.phase).collect::<Vec<_>>(),
            vec![Phase::G1Spec, Phase::G3Plan]
        );

        let sealed = store
            .update_gate_status(
                &full_run.id,
                Phase::G0Intent,
                GateStatus::Approved,
                Some("fd32b3930c37ecead273c7c67d6bb5b4bd31cecc0a71a4cc056f181e5ee067d7"),
                Some("2026-12-13"),
            )
            .expect("approve G0");
        assert_eq!(sealed.status, GateStatus::Approved);
        assert_eq!(
            sealed.approved_hash.as_deref(),
            Some("fd32b3930c37ecead273c7c67d6bb5b4bd31cecc0a71a4cc056f181e5ee067d7")
        );

        let fetched = store
            .get_gate(&full_run.id, Phase::G0Intent)
            .expect("get_gate")
            .expect("exists");
        assert_eq!(fetched, sealed);

        // Deleting the parent run must cascade-delete its gates (foreign_keys = ON).
        assert!(store.delete_run(&full_run.id).expect("delete run"));
        assert!(store.list_gates(&full_run.id).expect("list_gates").is_empty());
    }

    #[test]
    fn storage_opens_file_backed_db_and_reopens_idempotently() {
        let temp = tempfile::tempdir().expect("tempdir");
        let db_path = StateStore::default_state_db_path(temp.path());

        let run_id = {
            let mut store = StateStore::open(&db_path).expect("create file-backed state.db");
            assert!(db_path.exists());
            let run = store
                .create_run("persisted", ProjectMode::Greenfield, Profile::Full)
                .expect("create run");
            store
                .init_gates_for_run(&run.id, Profile::Full)
                .expect("init gates");
            run.id
        };

        // Re-opening must run migrations idempotently and preserve persisted state.
        let reopened = StateStore::open(&db_path).expect("reopen state.db");
        let loaded = reopened.get_run(&run_id).expect("get_run").expect("exists");
        assert_eq!(loaded.name, "persisted");
        assert_eq!(reopened.list_gates(&run_id).expect("list_gates").len(), 4);
    }

    #[test]
    fn storage_enforces_foreign_key_constraints() {
        let store = StateStore::open_in_memory().expect("open");

        let err = store
            .create_gate("non-existent-run-id", Phase::G0Intent, GateStatus::Pending)
            .expect_err("FK debe rechazar gate huérfano");
        assert!(matches!(
            err,
            OkspecError::Storage(StorageError::QueryFailed { .. })
        ));
    }

    #[test]
    fn storage_update_missing_records_returns_not_found() {
        let store = StateStore::open_in_memory().expect("open");

        let run_err = store
            .update_run("missing", "x", ProjectMode::Greenfield, Profile::Full)
            .expect_err("missing run");
        assert!(matches!(
            run_err,
            OkspecError::Storage(StorageError::NotFound { .. })
        ));

        let gate_err = store
            .update_gate_status("missing", Phase::G1Spec, GateStatus::Draft, None, None)
            .expect_err("missing gate");
        assert!(matches!(
            gate_err,
            OkspecError::Storage(StorageError::NotFound { .. })
        ));
    }

    #[test]
    fn storage_routing_decisions_insert_list_and_monthly_spend() {
        let store = StateStore::open_in_memory().expect("open");
        let run = store
            .create_run("proxy-telemetry", ProjectMode::Greenfield, Profile::Full)
            .expect("create run");

        let d1 = RoutingDecisionRecord {
            id: Uuid::new_v4().to_string(),
            run_id: run.id.clone(),
            phase: "g1_spec".to_string(),
            tier: RoutingTier::LocalFast,
            provider: "ollama".to_string(),
            model: "qwen2.5:3b".to_string(),
            kb_top_similarity: 0.86,
            prompt_tokens: 1_200,
            completion_tokens: 600,
            estimated_cost_usd: 0.0,
            latency_ms: 420,
            reason: "hit alto en KB".to_string(),
            fallback_from: None,
            created_at: "2026-12-14T15:00:00Z".to_string(),
        };
        let d2 = RoutingDecisionRecord {
            id: Uuid::new_v4().to_string(),
            run_id: run.id.clone(),
            phase: "g2_arch".to_string(),
            tier: RoutingTier::CloudByok,
            provider: "gemini".to_string(),
            model: "gemini-2.5-pro".to_string(),
            kb_top_similarity: 0.22,
            prompt_tokens: 10_000,
            completion_tokens: 2_000,
            estimated_cost_usd: 0.0325,
            latency_ms: 1_850,
            reason: "contexto > 8000 tokens".to_string(),
            fallback_from: None,
            created_at: "2026-12-14T15:05:00Z".to_string(),
        };
        let d3_prev_month = RoutingDecisionRecord {
            id: Uuid::new_v4().to_string(),
            run_id: run.id.clone(),
            phase: "g2_arch".to_string(),
            tier: RoutingTier::CloudByok,
            provider: "anthropic".to_string(),
            model: "claude-sonnet-4".to_string(),
            kb_top_similarity: 0.15,
            prompt_tokens: 8_500,
            completion_tokens: 1_500,
            estimated_cost_usd: 1.50,
            latency_ms: 1_900,
            reason: "mes anterior".to_string(),
            fallback_from: Some("gemini".to_string()),
            created_at: "2026-11-28T10:00:00Z".to_string(),
        };

        store.insert_routing_decision(&d1).expect("insert d1");
        store.insert_routing_decision(&d2).expect("insert d2");
        store
            .insert_routing_decision(&d3_prev_month)
            .expect("insert d3");

        let rows = store
            .list_routing_decisions(Some(&run.id))
            .expect("list for run");
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[0].tier, RoutingTier::LocalFast);
        assert_eq!(rows[1].tier, RoutingTier::CloudByok);
        assert_eq!(rows[2].fallback_from.as_deref(), Some("gemini"));

        let dec_spend = store.monthly_cloud_spend_usd("2026-12").expect("dec spend");
        assert!((dec_spend - 0.0325).abs() < 1e-9);

        let nov_spend = store.monthly_cloud_spend_usd("2026-11").expect("nov spend");
        assert!((nov_spend - 1.50).abs() < 1e-9);
    }
}
