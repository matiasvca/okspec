//! Embedded personal & project Vector Knowledge Base (`~/.okspec/kb.db`)
//! (`REQ-008`, `NFR-001`, `NFR-002`, `NFR-004`, `ADR-003`).
//!
//! Stores human-promoted ADRs, patterns, and constraints in SQLite (`rusqlite bundled`)
//! with little-endian `f32` embedding `BLOB`s and executes exact Top-K cosine similarity
//! search in pure Rust (`src/kb/vector.rs`).

pub mod vector;

use crate::config::{Config, OllamaConfig};
use crate::domain::artifact::{ArtifactDocument, IdPrefix};
use crate::domain::state_machine::StateMachine;
use crate::error::{OkspecError, Result, StateError, StorageError};
use crate::kb::vector::{decode_f32_le, encode_f32_le, normalize_l2, top_k_search};
use crate::linter::traceability::extract_heading_sections;
use crate::proxy::providers::OllamaClient;
use crate::storage::{GateStatus, Phase};
use chrono::Utc;
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::str::FromStr;
use uuid::Uuid;

struct Migration {
    version: i64,
    name: &'static str,
    sql: &'static str,
}

const KB_MIGRATIONS: &[Migration] = &[Migration {
    version: 1,
    name: "001_initial_kb_schema",
    sql: r#"
CREATE TABLE IF NOT EXISTS kb_entries (
    id TEXT PRIMARY KEY,
    scope TEXT NOT NULL CHECK (scope IN ('global', 'project')),
    source_project TEXT NOT NULL,
    kind TEXT NOT NULL CHECK (kind IN ('adr', 'pattern', 'spec_pattern', 'constraint')),
    title TEXT NOT NULL,
    content TEXT NOT NULL,
    tags_json TEXT NOT NULL DEFAULT '[]',
    embedding_f32 BLOB NOT NULL,
    promoted_at TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_kb_entries_scope_kind ON kb_entries(scope, kind);
CREATE INDEX IF NOT EXISTS idx_kb_entries_source_project ON kb_entries(source_project);
"#,
}];

/// Visibility scope of a curated KB entry (`02-architecture.md` Section 4).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum KbScope {
    Global,
    Project,
}

impl KbScope {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Global => "global",
            Self::Project => "project",
        }
    }
}

impl fmt::Display for KbScope {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for KbScope {
    type Err = OkspecError;

    fn from_str(s: &str) -> std::result::Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "global" => Ok(Self::Global),
            "project" => Ok(Self::Project),
            other => Err(OkspecError::Serialization(format!(
                "Unknown KB scope: '{other}'"
            ))),
        }
    }
}

/// Semantic category of a promoted knowledge chunk (`02-architecture.md` Section 4).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum KbKind {
    Adr,
    Pattern,
    SpecPattern,
    Constraint,
}

impl KbKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Adr => "adr",
            Self::Pattern => "pattern",
            Self::SpecPattern => "spec_pattern",
            Self::Constraint => "constraint",
        }
    }
}

impl fmt::Display for KbKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for KbKind {
    type Err = OkspecError;

    fn from_str(s: &str) -> std::result::Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "adr" => Ok(Self::Adr),
            "pattern" => Ok(Self::Pattern),
            "spec_pattern" => Ok(Self::SpecPattern),
            "constraint" => Ok(Self::Constraint),
            other => Err(OkspecError::Serialization(format!(
                "Unknown KB entry kind: '{other}'"
            ))),
        }
    }
}

/// Input payload to promote a new approved artifact chunk into `~/.okspec/kb.db`.
#[derive(Debug, Clone)]
pub struct NewKbEntry {
    pub scope: KbScope,
    pub source_project: String,
    pub kind: KbKind,
    pub title: String,
    pub content: String,
    pub tags: Vec<String>,
    pub embedding: Vec<f32>,
}

/// Persisted knowledge chunk stored in `kb_entries`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct KbEntry {
    pub id: String,
    pub scope: KbScope,
    pub source_project: String,
    pub kind: KbKind,
    pub title: String,
    pub content: String,
    pub tags: Vec<String>,
    pub embedding: Vec<f32>,
    pub promoted_at: String,
}

/// Scored semantic search match returned by [`KbStore::search_similar`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct KbMatch {
    pub entry: KbEntry,
    pub similarity: f32,
}

/// Optional metadata pre-filters applied before pure-Rust cosine ranking.
#[derive(Debug, Clone, Default)]
pub struct KbSearchFilter {
    pub scope: Option<KbScope>,
    pub kind: Option<KbKind>,
    pub source_project: Option<String>,
    pub tag: Option<String>,
}

/// Embedded SQLite vector knowledge base (`~/.okspec/kb.db`).
pub struct KbStore {
    conn: Connection,
}

impl KbStore {
    /// Returns the default global KB path (`~/.okspec/kb.db`).
    pub fn default_path() -> Result<PathBuf> {
        Config::default_kb_path()
    }

    /// Opens (or creates) `~/.okspec/kb.db` at the default location.
    pub fn open_default() -> Result<Self> {
        let path = Self::default_path()?;
        Self::open(path)
    }

    /// Opens (or creates) a file-backed vector KB database and applies pending migrations.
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

    /// Opens an isolated in-memory vector KB database (`:memory:`) for offline tests.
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

    fn configure_connection(&self, enable_wal: bool) -> Result<()> {
        self.conn
            .execute_batch("PRAGMA busy_timeout = 5000;")
            .map_err(|err| StorageError::QueryFailed {
                operation: "kb_configure_pragmas".to_string(),
                detail: err.to_string(),
            })?;

        if enable_wal {
            self.conn
                .pragma_update(None, "journal_mode", "WAL")
                .map_err(|err| StorageError::QueryFailed {
                    operation: "kb_enable_wal".to_string(),
                    detail: err.to_string(),
                })?;
        }

        Ok(())
    }

    /// Applies embedded KB schema migrations idempotently inside atomic transactions.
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

        for migration in KB_MIGRATIONS {
            let applied: bool = self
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

            if applied {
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

    /// Inserts a newly promoted knowledge entry along with its little-endian `f32` embedding `BLOB`.
    pub fn insert_entry(&self, input: NewKbEntry) -> Result<KbEntry> {
        if input.embedding.is_empty() {
            return Err(OkspecError::Serialization(
                "Cannot insert an entry into kb.db with an empty embedding".to_string(),
            ));
        }

        let id = Uuid::new_v4().to_string();
        let promoted_at = Utc::now().to_rfc3339();
        let tags_json = serde_json::to_string(&input.tags)
            .map_err(|err| OkspecError::Serialization(err.to_string()))?;
        let blob = encode_f32_le(&input.embedding);

        self.conn
            .execute(
                r#"
INSERT INTO kb_entries (
    id, scope, source_project, kind, title, content, tags_json, embedding_f32, promoted_at
) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
"#,
                params![
                    id,
                    input.scope.as_str(),
                    input.source_project,
                    input.kind.as_str(),
                    input.title,
                    input.content,
                    tags_json,
                    blob,
                    promoted_at,
                ],
            )
            .map_err(|err| StorageError::QueryFailed {
                operation: "kb_insert_entry".to_string(),
                detail: err.to_string(),
            })?;

        Ok(KbEntry {
            id,
            scope: input.scope,
            source_project: input.source_project,
            kind: input.kind,
            title: input.title,
            content: input.content,
            tags: input.tags,
            embedding: input.embedding,
            promoted_at,
        })
    }

    /// Fetches a single knowledge entry by ID.
    pub fn get_entry(&self, id: &str) -> Result<Option<KbEntry>> {
        let raw = self
            .conn
            .query_row(
                "SELECT id, scope, source_project, kind, title, content, tags_json, embedding_f32, promoted_at \
                 FROM kb_entries WHERE id = ?1",
                params![id],
                extract_raw_row,
            )
            .optional()
            .map_err(|err| StorageError::QueryFailed {
                operation: "kb_get_entry".to_string(),
                detail: err.to_string(),
            })?;

        raw.map(parse_kb_row).transpose()
    }

    /// Lists knowledge entries matching optional metadata filters.
    pub fn list_entries(&self, filter: &KbSearchFilter) -> Result<Vec<KbEntry>> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT id, scope, source_project, kind, title, content, tags_json, embedding_f32, promoted_at \
                 FROM kb_entries \
                 WHERE (?1 IS NULL OR scope = ?1) \
                   AND (?2 IS NULL OR kind = ?2) \
                   AND (?3 IS NULL OR source_project = ?3) \
                 ORDER BY rowid ASC",
            )
            .map_err(|err| StorageError::QueryFailed {
                operation: "kb_list_entries".to_string(),
                detail: err.to_string(),
            })?;

        let scope_param = filter.scope.map(|s| s.as_str());
        let kind_param = filter.kind.map(|k| k.as_str());
        let project_param = filter.source_project.as_deref();

        let rows = stmt
            .query_map(params![scope_param, kind_param, project_param], extract_raw_row)
            .map_err(|err| StorageError::QueryFailed {
                operation: "kb_list_entries".to_string(),
                detail: err.to_string(),
            })?;

        let mut entries = Vec::new();
        for row in rows {
            let raw = row.map_err(|err| StorageError::QueryFailed {
                operation: "kb_list_entries".to_string(),
                detail: err.to_string(),
            })?;
            let entry = parse_kb_row(raw)?;
            if let Some(ref required_tag) = filter.tag
                && !entry
                    .tags
                    .iter()
                    .any(|t| t.eq_ignore_ascii_case(required_tag))
            {
                continue;
            }
            entries.push(entry);
        }

        Ok(entries)
    }

    /// Returns total number of entries stored in `kb_entries`.
    pub fn count(&self) -> Result<usize> {
        let n: i64 = self
            .conn
            .query_row("SELECT COUNT(*) FROM kb_entries", [], |row| row.get(0))
            .map_err(|err| StorageError::QueryFailed {
                operation: "kb_count".to_string(),
                detail: err.to_string(),
            })?;
        Ok(n.max(0) as usize)
    }

    /// Deletes a KB entry by ID. Returns `true` if a row was removed.
    pub fn delete_entry(&self, id: &str) -> Result<bool> {
        let deleted = self
            .conn
            .execute("DELETE FROM kb_entries WHERE id = ?1", params![id])
            .map_err(|err| StorageError::QueryFailed {
                operation: "kb_delete_entry".to_string(),
                detail: err.to_string(),
            })?;
        Ok(deleted > 0)
    }

    /// Executes an exact Top-K pure-Rust cosine similarity search over filtered `kb_entries`.
    ///
    /// Returns an empty `Vec` gracefully when the KB is empty (resulting in `kb_top_similarity = 0.0`).
    pub fn search_similar(
        &self,
        query_embedding: &[f32],
        top_k: usize,
        filter: &KbSearchFilter,
    ) -> Result<Vec<KbMatch>> {
        if top_k == 0 || query_embedding.is_empty() {
            return Ok(Vec::new());
        }

        let candidates = self.list_entries(filter)?;
        if candidates.is_empty() {
            return Ok(Vec::new());
        }

        let ranked = top_k_search(
            query_embedding,
            &candidates,
            |entry| entry.embedding.as_slice(),
            top_k,
        );

        let matches = ranked
            .into_iter()
            .map(|(idx, similarity)| KbMatch {
                entry: candidates[idx].clone(),
                similarity,
            })
            .collect();

        Ok(matches)
    }

    /// Extracts the highest similarity score from a ranked match list (`0.0` if empty).
    pub fn top_similarity(matches: &[KbMatch]) -> f32 {
        matches.first().map(|m| m.similarity).unwrap_or(0.0)
    }
}

// =============================================================================
// Closed Enum Dispatch Embedder (`ADR-002`, `ADR-004`)
// =============================================================================

/// Deterministic offline mock embedder for unit and integration tests (`NFR-005`).
#[derive(Debug, Clone)]
pub struct MockEmbedder {
    dims: usize,
    fixed: Option<Vec<f32>>,
}

impl MockEmbedder {
    /// Feature-hashing bag-of-words embedder: similar texts yield high cosine similarity offline.
    pub fn hashed_bow(dims: usize) -> Self {
        Self {
            dims: dims.max(8),
            fixed: None,
        }
    }

    /// Always returns a fixed vector (useful for exact threshold boundary tests).
    pub fn constant(vec: Vec<f32>) -> Self {
        Self {
            dims: vec.len(),
            fixed: Some(vec),
        }
    }

    /// Computes a deterministic L2-normalized embedding for `text`.
    pub fn embed_sync(&self, text: &str) -> Vec<f32> {
        if let Some(ref v) = self.fixed {
            return normalize_l2(v);
        }

        let mut acc = vec![0.0f32; self.dims];
        let mut tokens = Vec::new();
        let mut current = String::new();
        for ch in text.chars() {
            if ch.is_alphanumeric() {
                for lc in ch.to_lowercase() {
                    current.push(lc);
                }
            } else if !current.is_empty() {
                if current.len() >= 3 {
                    tokens.push(std::mem::take(&mut current));
                } else {
                    current.clear();
                }
            }
        }
        if current.len() >= 3 {
            tokens.push(current);
        }

        for tok in &tokens {
            let h = fnv1a_64(tok.as_bytes());
            let bucket = (h as usize) % self.dims;
            let sign = if (h >> 63) == 0 { 1.0 } else { -1.0 };
            acc[bucket] += sign;
        }

        if tokens.is_empty() {
            acc[0] = 1.0;
        }

        normalize_l2(&acc)
    }
}

fn fnv1a_64(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in bytes {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    hash
}

/// Closed Enum Dispatch embedding client (`ADR-002`, `ADR-004`).
#[derive(Debug, Clone)]
pub enum EmbedderClient {
    Ollama {
        client: OllamaClient,
        model: String,
        /// `0` keeps embeddings on CPU/RAM so `qwen2.5:7b` stays in 6 GB VRAM (`ADR-004`).
        num_gpu: u32,
    },
    Mock(MockEmbedder),
}

impl EmbedderClient {
    /// Constructs an Ollama embedder honoring `embed_model` and `embed_num_gpu` from config.
    pub fn from_ollama_config(cfg: &OllamaConfig) -> Result<Self> {
        let client = OllamaClient::from_config(cfg)?;
        Ok(Self::Ollama {
            client,
            model: cfg.embed_model.clone(),
            num_gpu: cfg.embed_num_gpu,
        })
    }

    /// Generates an L2-normalized embedding vector for `text`.
    pub async fn embed(&self, text: &str) -> Result<Vec<f32>> {
        match self {
            Self::Ollama {
                client,
                model,
                num_gpu,
            } => {
                let raw = client.embed(model, text, *num_gpu).await?;
                Ok(normalize_l2(&raw))
            }
            Self::Mock(mock) => Ok(mock.embed_sync(text)),
        }
    }
}

// =============================================================================
// Knowledge Promotion & RAG Retrieval (`REQ-008`, `TASK-012`)
// =============================================================================

/// An approved ADR, requirement pattern, or constraint eligible for promotion to `~/.okspec/kb.db`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PromotionCandidate {
    pub source_path: PathBuf,
    pub phase: Phase,
    pub kind: KbKind,
    pub title: String,
    pub content: String,
    pub tags: Vec<String>,
    pub source_project: String,
}

impl PromotionCandidate {
    /// Human-readable one-line label for CLI multi-select prompts (`inquire`).
    pub fn display_label(&self) -> String {
        format!("[{}] {}", self.kind, self.title)
    }
}

/// Output of a pre-generation RAG lookup against `~/.okspec/kb.db`.
#[derive(Debug, Clone)]
pub struct RagQueryResult {
    pub matches: Vec<KbMatch>,
    /// Highest cosine similarity found (`0.0` when KB is empty or query is empty).
    pub top_similarity: f32,
    /// Markdown snippets ready for injection into `PromptContext.rag_context`.
    pub formatted_context: Option<String>,
}

/// Minimum cosine similarity for a match to be rendered into prompt RAG snippets.
///
/// Set to `0.75` so unrelated patterns from other projects (which typically score ~0.35–0.65
/// under dense embeddings such as `nomic-embed-text`) do not pollute prompts with unrelated stacks.
pub const DEFAULT_RAG_MIN_SIMILARITY: f32 = 0.75;

/// Extracts promotable knowledge candidates from an **approved** `G1Spec` or `G2Arch` gate.
///
/// Enforces `REQ-008`: rejects any gate that is not currently [`GateStatus::Approved`] so
/// unapproved or rejected drafts can never be promoted to `~/.okspec/kb.db`.
pub fn extract_promotion_candidates(
    sm: &StateMachine,
    phase: Phase,
) -> Result<Vec<PromotionCandidate>> {
    if !matches!(phase, Phase::G1Spec | Phase::G2Arch) {
        return Ok(Vec::new());
    }

    let gate = sm.gate(phase)?;
    if gate.status != GateStatus::Approved {
        return Err(StateError::InvalidTransition {
            phase: phase.to_string(),
            from: gate.status.to_string(),
            to: "knowledge_promotion (solo se pueden promover artefactos aprobados)".to_string(),
        }
        .into());
    }

    let project = sm.lockfile().project.clone();
    let mut candidates = Vec::new();

    match phase {
        Phase::G1Spec => {
            let path = sm.project_root().join(phase.artifact_rel_path());
            if path.exists() {
                let doc = ArtifactDocument::from_file(&path)?;
                if doc.frontmatter.status != GateStatus::Approved {
                    return Err(StateError::InvalidTransition {
                        phase: phase.to_string(),
                        from: doc.frontmatter.status.to_string(),
                        to: "knowledge_promotion (frontmatter no aprobado)".to_string(),
                    }
                    .into());
                }

                for sec in extract_heading_sections(&doc.body, IdPrefix::Req) {
                    let heading = sec
                        .content
                        .lines()
                        .next()
                        .unwrap_or(&sec.id.raw)
                        .trim_start_matches('#')
                        .trim()
                        .replace('`', "");
                    candidates.push(PromotionCandidate {
                        source_path: path.clone(),
                        phase,
                        kind: KbKind::SpecPattern,
                        title: heading,
                        content: sec.content.trim().to_string(),
                        tags: vec![
                            "g1_spec".to_string(),
                            "req".to_string(),
                            sec.id.raw.to_ascii_lowercase(),
                            project.clone(),
                        ],
                        source_project: project.clone(),
                    });
                }
            }
        }
        Phase::G2Arch => {
            // 1. Individual approved ADRs under docs/sdd/adrs/ADR-*.md
            let adrs_dir = sm.project_root().join("docs").join("sdd").join("adrs");
            if adrs_dir.exists() {
                let mut adr_paths = Vec::new();
                for entry in fs::read_dir(&adrs_dir)
                    .map_err(|err| OkspecError::io_with_path(&adrs_dir, err))?
                {
                    let entry = entry.map_err(|err| OkspecError::io_with_path(&adrs_dir, err))?;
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
                    let adr_doc = ArtifactDocument::from_file(&adr_path)?;
                    // Strict per-file check: skip/refuse unapproved ADR drafts.
                    if adr_doc.frontmatter.status != GateStatus::Approved {
                        continue;
                    }
                    let title = adr_doc
                        .body
                        .lines()
                        .find_map(|l| l.trim().strip_prefix("# ").map(str::trim))
                        .map(str::to_string)
                        .unwrap_or_else(|| adr_doc.frontmatter.id.clone());

                    candidates.push(PromotionCandidate {
                        source_path: adr_path,
                        phase,
                        kind: KbKind::Adr,
                        title,
                        content: adr_doc.body.trim().to_string(),
                        tags: vec![
                            "g2_arch".to_string(),
                            "adr".to_string(),
                            adr_doc.frontmatter.id.to_ascii_lowercase(),
                            project.clone(),
                        ],
                        source_project: project.clone(),
                    });
                }
            }

            // 2. Architecture overview pattern from docs/sdd/02-architecture.md
            let arch_path = sm.project_root().join(phase.artifact_rel_path());
            if arch_path.exists() {
                let arch_doc = ArtifactDocument::from_file(&arch_path)?;
                if arch_doc.frontmatter.status == GateStatus::Approved {
                    let title = arch_doc
                        .body
                        .lines()
                        .find_map(|l| l.trim().strip_prefix("# ").map(str::trim))
                        .map(str::to_string)
                        .unwrap_or_else(|| format!("Arquitectura de {project}"));
                    candidates.push(PromotionCandidate {
                        source_path: arch_path,
                        phase,
                        kind: KbKind::Pattern,
                        title,
                        content: truncate_for_kb(&arch_doc.body, 2_400),
                        tags: vec![
                            "g2_arch".to_string(),
                            "architecture".to_string(),
                            project.clone(),
                        ],
                        source_project: project.clone(),
                    });
                }
            }
        }
        Phase::G0Intent | Phase::G3Plan => {}
    }

    Ok(candidates)
}

/// Vectorizes and persists the human-selected approved candidates into `kb`.
///
/// Re-verifies both gate approval in [`StateMachine`] and `status: approved` in each candidate's
/// on-disk frontmatter so an unapproved draft can **never** enter `~/.okspec/kb.db` (`REQ-008`).
pub async fn promote_candidates(
    kb: &KbStore,
    sm: &StateMachine,
    embedder: &EmbedderClient,
    selected: &[PromotionCandidate],
    scope: KbScope,
) -> Result<Vec<KbEntry>> {
    // Pass 1: validate every candidate BEFORE inserting anything (all-or-nothing guard).
    for candidate in selected {
        let gate = sm.gate(candidate.phase)?;
        if gate.status != GateStatus::Approved {
            return Err(StateError::InvalidTransition {
                phase: candidate.phase.to_string(),
                from: gate.status.to_string(),
                to: "knowledge_promotion (gate no aprobado)".to_string(),
            }
            .into());
        }

        let doc = ArtifactDocument::from_file(&candidate.source_path)?;
        if doc.frontmatter.status != GateStatus::Approved {
            return Err(StateError::InvalidTransition {
                phase: candidate.phase.to_string(),
                from: doc.frontmatter.status.to_string(),
                to: "knowledge_promotion (artefacto en disco no aprobado)".to_string(),
            }
            .into());
        }
    }

    // Pass 2: embed and persist verified entries.
    let mut promoted = Vec::with_capacity(selected.len());
    for candidate in selected {
        let text_to_embed = if candidate.content.contains(&candidate.title) {
            candidate.content.clone()
        } else {
            format!("{}\n\n{}", candidate.title, candidate.content)
        };
        let embedding = embedder.embed(&text_to_embed).await?;
        let entry = kb.insert_entry(NewKbEntry {
            scope,
            source_project: candidate.source_project.clone(),
            kind: candidate.kind,
            title: candidate.title.clone(),
            content: candidate.content.clone(),
            tags: candidate.tags.clone(),
            embedding,
        })?;
        promoted.push(entry);
    }

    Ok(promoted)
}

/// Queries `kb` for Top-K semantically similar entries and formats relevant snippets for RAG injection.
///
/// Short-circuits cleanly (0 embedding calls, `top_similarity = 0.0`) when `kb` is empty.
pub async fn retrieve_rag_context(
    kb: &KbStore,
    embedder: &EmbedderClient,
    query_text: &str,
    top_k: usize,
    min_similarity: f32,
    filter: &KbSearchFilter,
) -> Result<RagQueryResult> {
    if top_k == 0 || query_text.trim().is_empty() || kb.count()? == 0 {
        return Ok(RagQueryResult {
            matches: Vec::new(),
            top_similarity: 0.0,
            formatted_context: None,
        });
    }

    let query_embedding = embedder.embed(query_text).await?;
    let matches = kb.search_similar(&query_embedding, top_k, filter)?;
    let top_similarity = KbStore::top_similarity(&matches);

    let relevant: Vec<&KbMatch> = matches
        .iter()
        .filter(|m| m.similarity >= min_similarity)
        .collect();

    let formatted_context = if relevant.is_empty() {
        None
    } else {
        let mut out = String::new();
        for (idx, m) in relevant.iter().enumerate() {
            if idx > 0 {
                out.push('\n');
            }
            let snippet = truncate_for_kb(&m.entry.content, 700);
            out.push_str(&format!(
                "### [{}] {} _(proyecto: `{}`, similitud: {:.2})_\n{}\n",
                m.entry.kind, m.entry.title, m.entry.source_project, m.similarity, snippet
            ));
        }
        Some(out)
    };

    Ok(RagQueryResult {
        matches,
        top_similarity,
        formatted_context,
    })
}

fn truncate_for_kb(text: &str, max_chars: usize) -> String {
    let trimmed = text.trim();
    if trimmed.chars().count() <= max_chars {
        return trimmed.to_string();
    }
    let mut prefix: String = trimmed.chars().take(max_chars).collect();
    prefix.push_str("...");
    prefix
}

type RawKbRow = (
    String,
    String,
    String,
    String,
    String,
    String,
    String,
    Vec<u8>,
    String,
);

fn extract_raw_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<RawKbRow> {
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
    ))
}

fn parse_kb_row(raw: RawKbRow) -> Result<KbEntry> {
    let (id, scope_str, source_project, kind_str, title, content, tags_json, blob, promoted_at) =
        raw;

    let tags: Vec<String> = serde_json::from_str(&tags_json).map_err(|err| {
        OkspecError::Serialization(format!("tags_json inválido en kb_entries: {err}"))
    })?;
    let embedding = decode_f32_le(&blob)?;

    Ok(KbEntry {
        id,
        scope: KbScope::from_str(&scope_str)?,
        source_project,
        kind: KbKind::from_str(&kind_str)?,
        title,
        content,
        tags,
        embedding,
        promoted_at,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vector_kb_store_persists_entries_filters_and_ranks_cosine_similarity() {
        let mut store = KbStore::open_in_memory().expect("open kb :memory:");
        store.run_migrations().expect("idempotent migrations");

        // Empty KB returns 0 matches and similarity 0.0 without error (`01-spec.md` edge case).
        let empty = store
            .search_similar(&[1.0, 0.0, 0.0], 5, &KbSearchFilter::default())
            .expect("empty search");
        assert!(empty.is_empty());
        assert_eq!(KbStore::top_similarity(&empty), 0.0);

        let e1 = store
            .insert_entry(NewKbEntry {
                scope: KbScope::Global,
                source_project: "okspec".to_string(),
                kind: KbKind::Adr,
                title: "ADR-003 SQLite + pure Rust cosine".to_string(),
                content: "Usamos rusqlite bundled y similitud coseno en Rust puro.".to_string(),
                tags: vec!["sqlite".to_string(), "vectors".to_string()],
                embedding: vec![1.0, 0.0, 0.0, 0.0],
            })
            .expect("insert e1");

        store
            .insert_entry(NewKbEntry {
                scope: KbScope::Global,
                source_project: "okspec".to_string(),
                kind: KbKind::Pattern,
                title: "Enum dispatch providers".to_string(),
                content: "Despacho por enum ProviderClient sin async-trait.".to_string(),
                tags: vec!["rust".to_string(), "proxy".to_string()],
                embedding: vec![0.0, 1.0, 0.0, 0.0],
            })
            .expect("insert e2");

        store
            .insert_entry(NewKbEntry {
                scope: KbScope::Project,
                source_project: "billing".to_string(),
                kind: KbKind::Adr,
                title: "SQLite local cache".to_string(),
                content: "Caché SQLite embebida con WAL.".to_string(),
                tags: vec!["sqlite".to_string()],
                embedding: vec![0.9, 0.435_89, 0.0, 0.0],
            })
            .expect("insert e3");

        assert_eq!(store.count().expect("count"), 3);
        assert_eq!(
            store.get_entry(&e1.id).expect("get").expect("exists").title,
            e1.title
        );

        // Query close to e1: should rank e1 (~1.0), then e3 (~0.9), then e2 (0.0).
        let matches = store
            .search_similar(&[1.0, 0.0, 0.0, 0.0], 2, &KbSearchFilter::default())
            .expect("search");
        assert_eq!(matches.len(), 2);
        assert_eq!(matches[0].entry.id, e1.id);
        assert!((matches[0].similarity - 1.0).abs() < 1e-6);
        assert!(matches[1].similarity > 0.85);
        assert!((KbStore::top_similarity(&matches) - 1.0).abs() < 1e-6);

        // Filter by scope = Global & tag = "sqlite" -> only e1 matches.
        let filtered = store
            .search_similar(
                &[1.0, 0.0, 0.0, 0.0],
                5,
                &KbSearchFilter {
                    scope: Some(KbScope::Global),
                    kind: Some(KbKind::Adr),
                    source_project: None,
                    tag: Some("sqlite".to_string()),
                },
            )
            .expect("filtered search");
        assert_eq!(filtered.len(), 1);
        assert_eq!(filtered[0].entry.id, e1.id);

        assert!(store.delete_entry(&e1.id).expect("delete"));
        assert_eq!(store.count().expect("count after delete"), 2);
    }

    #[test]
    fn vector_kb_store_opens_file_backed_db_and_reopens_cleanly() {
        let temp = tempfile::tempdir().expect("tempdir");
        let kb_path = temp.path().join(".okspec").join("kb.db");

        {
            let store = KbStore::open(&kb_path).expect("create kb.db");
            assert!(kb_path.exists());
            store
                .insert_entry(NewKbEntry {
                    scope: KbScope::Global,
                    source_project: "demo".to_string(),
                    kind: KbKind::Adr,
                    title: "Persisted ADR".to_string(),
                    content: "Contenido".to_string(),
                    tags: vec!["adr".to_string()],
                    embedding: vec![0.5, 0.5, 0.5, 0.5],
                })
                .expect("insert");
        }

        let reopened = KbStore::open(&kb_path).expect("reopen kb.db");
        assert_eq!(reopened.count().expect("count"), 1);
    }
}
