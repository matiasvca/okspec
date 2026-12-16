//! Embedded SQLite persistence layer for project operational state (`.okspec/state.db`)
//! (`REQ-002`, `NFR-002`, `NFR-005`, `ADR-003`).
//!
//! Uses `rusqlite` with the `bundled` feature so SQLite compiles statically into the
//! single `okspec` binary with zero external DLLs or database servers, while supporting
//! `:memory:` databases for fast offline unit and integration tests.

pub mod sqlite;

pub use sqlite::StateStore;

use crate::config::Profile;
use crate::error::{OkspecError, StateError};
use serde::{Deserialize, Serialize};
use std::fmt;
use std::str::FromStr;

/// Detected project lifecycle mode (`REQ-001`, `REQ-004`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProjectMode {
    Greenfield,
    Brownfield,
}

impl ProjectMode {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Greenfield => "greenfield",
            Self::Brownfield => "brownfield",
        }
    }
}

impl fmt::Display for ProjectMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for ProjectMode {
    type Err = OkspecError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "greenfield" => Ok(Self::Greenfield),
            "brownfield" => Ok(Self::Brownfield),
            other => Err(OkspecError::Serialization(format!(
                "Modo de proyecto desconocido: '{other}'"
            ))),
        }
    }
}

/// Ordered SDD pre-code gate phases (`REQ-001`, `REQ-002`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Phase {
    G0Intent,
    G1Spec,
    G2Arch,
    G3Plan,
}

impl Phase {
    /// Returns the ordered sequence of active phases for a given rigor [`Profile`].
    pub fn for_profile(profile: Profile) -> &'static [Phase] {
        match profile {
            Profile::Full => &[Self::G0Intent, Self::G1Spec, Self::G2Arch, Self::G3Plan],
            Profile::Lite => &[Self::G1Spec, Self::G3Plan],
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::G0Intent => "g0_intent",
            Self::G1Spec => "g1_spec",
            Self::G2Arch => "g2_arch",
            Self::G3Plan => "g3_plan",
        }
    }

    /// Canonical sort order across phases (`0..=3`).
    pub fn order_index(&self) -> u8 {
        match self {
            Self::G0Intent => 0,
            Self::G1Spec => 1,
            Self::G2Arch => 2,
            Self::G3Plan => 3,
        }
    }

    /// Canonical relative Markdown artifact path under `docs/sdd/`.
    pub fn artifact_rel_path(&self) -> &'static str {
        match self {
            Self::G0Intent => "docs/sdd/00-intent.md",
            Self::G1Spec => "docs/sdd/01-spec.md",
            Self::G2Arch => "docs/sdd/02-architecture.md",
            Self::G3Plan => "docs/sdd/03-plan.md",
        }
    }
}

impl fmt::Display for Phase {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for Phase {
    type Err = OkspecError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "g0_intent" | "g0" | "intent" => Ok(Self::G0Intent),
            "g1_spec" | "g1" | "spec" => Ok(Self::G1Spec),
            "g2_arch" | "g2" | "arch" | "architecture" => Ok(Self::G2Arch),
            "g3_plan" | "g3" | "plan" => Ok(Self::G3Plan),
            other => Err(StateError::UnknownPhase(other.to_string()).into()),
        }
    }
}

/// Lifecycle state of an individual HITL gate (`REQ-002`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GateStatus {
    Pending,
    Draft,
    ReadyForGate,
    Approved,
    Stale,
}

impl GateStatus {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Draft => "draft",
            Self::ReadyForGate => "ready_for_gate",
            Self::Approved => "approved",
            Self::Stale => "stale",
        }
    }
}

impl fmt::Display for GateStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for GateStatus {
    type Err = OkspecError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "pending" => Ok(Self::Pending),
            "draft" => Ok(Self::Draft),
            "ready_for_gate" => Ok(Self::ReadyForGate),
            "approved" => Ok(Self::Approved),
            "stale" => Ok(Self::Stale),
            other => Err(OkspecError::Serialization(format!(
                "Estado de gate desconocido: '{other}'"
            ))),
        }
    }
}

/// Row representation of the `runs` table.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunRecord {
    pub id: String,
    pub name: String,
    pub mode: ProjectMode,
    pub profile: Profile,
    pub created_at: String,
}

/// Row representation of the `gates` table.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GateRecord {
    pub id: String,
    pub run_id: String,
    pub phase: Phase,
    pub status: GateStatus,
    pub approved_hash: Option<String>,
    pub approved_at: Option<String>,
}

/// Row representation of the `artifacts` table.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArtifactRecord {
    pub id: String,
    pub gate_id: String,
    pub file_path: String,
    pub content_hash: String,
    pub lint_passed: bool,
}

/// Execution tier selected by the Hybrid Proxy Router (`REQ-009`, `ADR-004`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RoutingTier {
    /// Lightweight local model (e.g. `qwen2.5:3b`) for high-KB-similarity or simple/mechanical tasks.
    LocalFast,
    /// Primary local workhorse model (e.g. `qwen2.5:7b` on 6 GB+ VRAM).
    LocalStrong,
    /// External Bring-Your-Own-Key cloud provider gated by `CostPrivacyGuard`.
    CloudByok,
}

impl RoutingTier {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::LocalFast => "local_fast",
            Self::LocalStrong => "local_strong",
            Self::CloudByok => "cloud_byok",
        }
    }

    pub fn is_local(&self) -> bool {
        matches!(self, Self::LocalFast | Self::LocalStrong)
    }
}

impl fmt::Display for RoutingTier {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for RoutingTier {
    type Err = OkspecError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "local_fast" => Ok(Self::LocalFast),
            "local_strong" => Ok(Self::LocalStrong),
            "cloud_byok" => Ok(Self::CloudByok),
            other => Err(OkspecError::Serialization(format!(
                "Tier de enrutamiento desconocido: '{other}'"
            ))),
        }
    }
}

/// Row representation of the `routing_decisions` telemetry table (`REQ-007`, `REQ-009`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RoutingDecisionRecord {
    pub id: String,
    pub run_id: String,
    pub phase: String,
    pub tier: RoutingTier,
    pub provider: String,
    pub model: String,
    pub kb_top_similarity: f64,
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
    pub estimated_cost_usd: f64,
    pub latency_ms: u64,
    pub reason: String,
    pub fallback_from: Option<String>,
    pub created_at: String,
}

/// Lightweight implementation progress status tracked per `TASK-NNN` (`REQ-010`, `REQ-011`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskStatus {
    #[default]
    Todo,
    InProgress,
    Done,
    Blocked,
}

impl TaskStatus {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Todo => "todo",
            Self::InProgress => "in_progress",
            Self::Done => "done",
            Self::Blocked => "blocked",
        }
    }
}

impl fmt::Display for TaskStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for TaskStatus {
    type Err = OkspecError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "todo" => Ok(Self::Todo),
            "in_progress" => Ok(Self::InProgress),
            "done" => Ok(Self::Done),
            "blocked" => Ok(Self::Blocked),
            other => Err(OkspecError::Serialization(format!(
                "Estado de tarea desconocido: '{other}'. Usa: todo, in_progress, done o blocked."
            ))),
        }
    }
}

/// Row representation of the `task_progress` table (`REQ-010`, `REQ-011`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskProgressRecord {
    pub task_id: String,
    pub run_id: String,
    pub status: TaskStatus,
    pub note: Option<String>,
    pub updated_at: String,
}

/// Row representation of the `drift_reports` table (`REQ-010`, `REQ-011`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DriftReportRecord {
    pub id: String,
    pub run_id: String,
    pub ref_id: String,
    pub description: String,
    pub created_at: String,
}
