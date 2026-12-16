//! Read-only JSON API handlers for the embedded `okspec` Web Viewer (`REQ-010`, `ADR-001`).
//!
//! Endpoints:
//! - `GET /api/health`    — Liveness probe.
//! - `GET /api/status`    — Gate lifecycle states, `SHA-256` hashes, `Stale` flags, drift reports.
//! - `GET /api/artifacts` — Markdown of `docs/sdd/*.md` + `docs/sdd/adrs/ADR-*.md` and extracted Mermaid blocks.
//! - `GET /api/trace`     — `INT -> REQ -> ADR -> TASK` graph nodes/edges, `Stale` state, and MCP `task_progress`.
//! - `GET /api/metrics`   — Aggregated `routing_decisions` telemetry and cost savings summary.

use crate::config::{Config, Profile};
use crate::domain::artifact::{ArtifactDocument, IdPrefix, sha256_str};
use crate::domain::export::SddBundle;
use crate::domain::state_machine::StateMachine;
use crate::error::{OkspecError, StateError};
use crate::linter::traceability::{extract_heading_sections, extract_trace_edges};
use crate::proxy::router::{ProxyMetricsSummary, load_metrics_summary};
use crate::storage::{
    DriftReportRecord, GateStatus, Phase, ProjectMode, RoutingDecisionRecord, TaskProgressRecord,
    TaskStatus,
};
use axum::Json;
use axum::extract::{Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::PathBuf;

/// Shared immutable configuration injected into every `axum` handler.
#[derive(Debug, Clone)]
pub struct WebAppState {
    pub project_root: PathBuf,
    pub config: Config,
}

impl WebAppState {
    pub fn new(project_root: impl Into<PathBuf>, config: Config) -> Self {
        Self {
            project_root: project_root.into(),
            config,
        }
    }
}

/// Structured JSON error response returned by `/api/*` handlers (never leaks secrets).
#[derive(Debug)]
pub struct ApiError {
    status: StatusCode,
    message: String,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct ErrorBody {
    pub error: String,
}

impl From<OkspecError> for ApiError {
    fn from(err: OkspecError) -> Self {
        let status = match &err {
            OkspecError::State(StateError::NotInitialized { .. }) => StatusCode::NOT_FOUND,
            OkspecError::Io { source, .. } if source.kind() == std::io::ErrorKind::NotFound => {
                StatusCode::NOT_FOUND
            }
            _ => StatusCode::INTERNAL_SERVER_ERROR,
        };
        Self {
            status,
            message: err.to_string(),
        }
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (self.status, Json(ErrorBody { error: self.message })).into_response()
    }
}

// =============================================================================
// Response DTOs
// =============================================================================

/// `GET /api/health` payload.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct HealthResponse {
    pub status: String,
    pub version: String,
}

/// Per-gate status item returned inside [`StatusResponse`].
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct GateStatusItem {
    pub phase: Phase,
    pub status: GateStatus,
    pub stale: bool,
    pub approved_hash: Option<String>,
    pub short_hash: Option<String>,
    pub approved_at: Option<String>,
    pub artifact_path: String,
    pub artifact_exists: bool,
}

/// Live SHA-256 mismatch reported by `StateMachine::sync_with_disk`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct HashMismatchItem {
    pub phase: Phase,
    pub file_path: String,
    pub expected_sha256: String,
    pub actual_sha256: Option<String>,
}

/// `GET /api/status` payload.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct StatusResponse {
    pub project: String,
    pub run_id: String,
    pub mode: ProjectMode,
    pub profile: Profile,
    pub gates: Vec<GateStatusItem>,
    pub stale_phases: Vec<Phase>,
    pub has_stale: bool,
    pub next_actionable_phase: Option<Phase>,
    pub sync_mismatches: Vec<HashMismatchItem>,
    pub drift_reports: Vec<DriftReportRecord>,
}

/// Gate Markdown document item returned inside [`ArtifactsResponse`].
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ArtifactItem {
    pub id: String,
    pub phase: Phase,
    pub title: String,
    pub rel_path: String,
    pub status: GateStatus,
    pub stale: bool,
    pub sha256: String,
    pub markdown: String,
    pub body: String,
    pub declared_ids: Vec<String>,
    pub mermaid_blocks: Vec<String>,
}

/// Individual ADR Markdown document item returned inside [`ArtifactsResponse`].
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AdrArtifactItem {
    pub id: String,
    pub title: String,
    pub rel_path: String,
    pub sha256: String,
    pub inviolable_rule: String,
    pub derived_from: Vec<String>,
    pub markdown: String,
    pub body: String,
    pub mermaid_blocks: Vec<String>,
}

/// `GET /api/artifacts` payload.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ArtifactsResponse {
    pub project: String,
    pub gates: Vec<ArtifactItem>,
    pub adrs: Vec<AdrArtifactItem>,
}

/// Node in the `INT -> REQ -> ADR -> TASK` traceability graph (`GET /api/trace`).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct TraceNode {
    pub id: String,
    pub kind: String,
    pub label: String,
    pub phase: Phase,
    pub gate_status: GateStatus,
    pub stale: bool,
    pub task_status: Option<TaskStatus>,
    pub task_note: Option<String>,
}

/// Directed edge in the traceability graph (`GET /api/trace`).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
pub struct TraceEdgeItem {
    pub source: String,
    pub target: String,
    pub link_type: String,
}

/// Aggregated traceability & task completion counters (`GET /api/trace`).
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct TraceCoverageSummary {
    pub total_intents: usize,
    pub total_reqs: usize,
    pub covered_reqs: usize,
    pub total_adrs: usize,
    pub total_tasks: usize,
    pub tasks_done: usize,
    pub tasks_in_progress: usize,
    pub tasks_blocked: usize,
    pub tasks_todo: usize,
}

/// `GET /api/trace` payload.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct TraceResponse {
    pub project: String,
    pub nodes: Vec<TraceNode>,
    pub edges: Vec<TraceEdgeItem>,
    pub coverage: TraceCoverageSummary,
}

/// Optional query parameters for `GET /api/metrics`.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct MetricsQuery {
    #[serde(default)]
    pub all_runs: bool,
}

/// `GET /api/metrics` payload.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct MetricsResponse {
    pub project: String,
    pub run_id: String,
    pub all_runs: bool,
    pub summary: ProxyMetricsSummary,
    pub decisions: Vec<RoutingDecisionRecord>,
}

// =============================================================================
// Handlers
// =============================================================================

/// `GET /api/health`
pub async fn get_health() -> Json<HealthResponse> {
    Json(HealthResponse {
        status: "ok".to_string(),
        version: env!("CARGO_PKG_VERSION").to_string(),
    })
}

/// `GET /api/status` — returns live gate statuses, `SHA-256` seals, `Stale` flags, and drift reports.
pub async fn get_status(State(state): State<WebAppState>) -> Result<Json<StatusResponse>, ApiError> {
    let mut sm = StateMachine::open(&state.project_root)?;
    let sync = sm.sync_with_disk()?;

    let gates = sm
        .gates()?
        .into_iter()
        .map(|g| {
            let rel_path = g.phase.artifact_rel_path().to_string();
            let exists = state.project_root.join(&rel_path).exists();
            let short_hash = g
                .approved_hash
                .as_deref()
                .map(|h| h[..h.len().min(12)].to_string());
            GateStatusItem {
                phase: g.phase,
                status: g.status,
                stale: g.status == GateStatus::Stale,
                approved_hash: g.approved_hash,
                short_hash,
                approved_at: g.approved_at,
                artifact_path: rel_path,
                artifact_exists: exists,
            }
        })
        .collect();

    let stale_phases = sm.stale_phases()?;
    let next_actionable_phase = sm.next_actionable_phase()?;
    let drift_reports = sm.store().list_drift_reports(sm.run_id())?;

    let sync_mismatches = sync
        .mismatches
        .into_iter()
        .map(|m| HashMismatchItem {
            phase: m.phase,
            file_path: m.relative_path,
            expected_sha256: m.expected_sha256,
            actual_sha256: m.actual_sha256,
        })
        .collect();

    Ok(Json(StatusResponse {
        project: sm.lockfile().project.clone(),
        run_id: sm.run_id().to_string(),
        mode: sm.mode(),
        profile: sm.profile(),
        gates,
        has_stale: !stale_phases.is_empty(),
        stale_phases,
        next_actionable_phase,
        sync_mismatches,
        drift_reports,
    }))
}

/// `GET /api/artifacts` — returns Markdown content and extracted Mermaid blocks for `docs/sdd/` + ADRs.
pub async fn get_artifacts(
    State(state): State<WebAppState>,
) -> Result<Json<ArtifactsResponse>, ApiError> {
    let mut sm = StateMachine::open(&state.project_root)?;
    let _ = sm.sync_with_disk()?;

    let gate_statuses: BTreeMap<Phase, GateStatus> = sm
        .gates()?
        .into_iter()
        .map(|g| (g.phase, g.status))
        .collect();

    let mut gate_items = Vec::new();
    for &phase in Phase::for_profile(sm.profile()) {
        let rel_path = phase.artifact_rel_path();
        let full_path = state.project_root.join(rel_path);
        if !full_path.exists() {
            continue;
        }

        let markdown = fs::read_to_string(&full_path)
            .map_err(|err| OkspecError::io_with_path(&full_path, err))?;
        let sha256 = sha256_str(&markdown);
        let status = gate_statuses
            .get(&phase)
            .copied()
            .unwrap_or(GateStatus::Pending);

        let (id, body, declared_ids) =
            match ArtifactDocument::parse(&markdown, Some(full_path.clone())) {
                Ok(doc) => {
                    let ids = doc.declared_ids().into_iter().map(|d| d.id.raw).collect();
                    (doc.frontmatter.id, doc.body, ids)
                }
                Err(_) => (phase.as_str().to_string(), markdown.clone(), Vec::new()),
            };

        let title = extract_first_h1(&body).unwrap_or_else(|| rel_path.to_string());
        let mermaid_blocks = extract_mermaid_blocks(&body);

        gate_items.push(ArtifactItem {
            id,
            phase,
            title,
            rel_path: rel_path.to_string(),
            status,
            stale: status == GateStatus::Stale,
            sha256,
            markdown,
            body,
            declared_ids,
            mermaid_blocks,
        });
    }

    let bundle = SddBundle::load(&state.project_root)?;
    let mut adr_items = Vec::new();
    for adr in bundle.adrs.values() {
        let full_path = state.project_root.join(&adr.rel_path);
        if !full_path.exists() {
            continue;
        }
        let markdown = fs::read_to_string(&full_path)
            .map_err(|err| OkspecError::io_with_path(&full_path, err))?;
        let sha256 = sha256_str(&markdown);

        let (body, derived_from) =
            match ArtifactDocument::parse(&markdown, Some(full_path.clone())) {
                Ok(doc) => (doc.body, doc.frontmatter.derived_from),
                Err(_) => (markdown.clone(), Vec::new()),
            };
        let mermaid_blocks = extract_mermaid_blocks(&body);

        adr_items.push(AdrArtifactItem {
            id: adr.id.clone(),
            title: adr.title.clone(),
            rel_path: adr.rel_path.clone(),
            sha256,
            inviolable_rule: adr.inviolable_rule.clone(),
            derived_from,
            markdown,
            body,
            mermaid_blocks,
        });
    }

    Ok(Json(ArtifactsResponse {
        project: sm.lockfile().project.clone(),
        gates: gate_items,
        adrs: adr_items,
    }))
}

/// `GET /api/trace` — returns the `INT -> REQ -> ADR -> TASK` graph with `Stale` flags and MCP task progress.
pub async fn get_trace(State(state): State<WebAppState>) -> Result<Json<TraceResponse>, ApiError> {
    let mut sm = StateMachine::open(&state.project_root)?;
    let _ = sm.sync_with_disk()?;

    let gate_statuses: BTreeMap<Phase, GateStatus> = sm
        .gates()?
        .into_iter()
        .map(|g| (g.phase, g.status))
        .collect();
    let status_of = |phase: Phase| -> GateStatus {
        gate_statuses
            .get(&phase)
            .copied()
            .unwrap_or(GateStatus::Pending)
    };

    let task_progress_map: BTreeMap<String, TaskProgressRecord> = sm
        .store()
        .list_task_progress(sm.run_id())?
        .into_iter()
        .map(|tp| (tp.task_id.clone(), tp))
        .collect();

    let bundle = SddBundle::load(&state.project_root)?;
    let mut nodes: BTreeMap<String, TraceNode> = BTreeMap::new();
    let mut edges: BTreeSet<TraceEdgeItem> = BTreeSet::new();

    // 1. Parse INT nodes from G0
    let g0_path = state.project_root.join(Phase::G0Intent.artifact_rel_path());
    if g0_path.exists()
        && let Ok(doc) = ArtifactDocument::from_file(&g0_path)
    {
        let gs = status_of(Phase::G0Intent);
        let int_labels = extract_bullet_or_heading_labels(&doc.body, "INT-");
        for decl in doc
            .declared_ids()
            .into_iter()
            .filter(|d| d.id.prefix == IdPrefix::Int)
        {
            let label = int_labels
                .get(&decl.id.raw)
                .cloned()
                .unwrap_or_else(|| decl.id.raw.clone());
            nodes.insert(
                decl.id.raw.clone(),
                TraceNode {
                    id: decl.id.raw,
                    kind: "intent".to_string(),
                    label,
                    phase: Phase::G0Intent,
                    gate_status: gs,
                    stale: gs == GateStatus::Stale,
                    task_status: None,
                    task_note: None,
                },
            );
        }
    }

    // 2. Parse REQ nodes and `INT -> REQ` edges from G1
    let g1_path = state.project_root.join(Phase::G1Spec.artifact_rel_path());
    if g1_path.exists()
        && let Ok(doc) = ArtifactDocument::from_file(&g1_path)
    {
        let gs = status_of(Phase::G1Spec);
        for sec in extract_heading_sections(&doc.body, IdPrefix::Req) {
            let label = extract_section_title(&sec.content, &sec.id.raw);
            nodes.insert(
                sec.id.raw.clone(),
                TraceNode {
                    id: sec.id.raw,
                    kind: "req".to_string(),
                    label,
                    phase: Phase::G1Spec,
                    gate_status: gs,
                    stale: gs == GateStatus::Stale,
                    task_status: None,
                    task_note: None,
                },
            );
        }
        for edge in extract_trace_edges(&doc) {
            if edge.link_type == "derives" {
                edges.insert(TraceEdgeItem {
                    source: edge.source_id,
                    target: edge.target_id,
                    link_type: edge.link_type,
                });
            }
        }
    }

    // 3. Parse ADR nodes and `REQ -> ADR` edges from `docs/sdd/adrs/ADR-*.md`
    let g2_status = status_of(Phase::G2Arch);
    for adr in bundle.adrs.values() {
        nodes.insert(
            adr.id.clone(),
            TraceNode {
                id: adr.id.clone(),
                kind: "adr".to_string(),
                label: adr.title.clone(),
                phase: Phase::G2Arch,
                gate_status: g2_status,
                stale: g2_status == GateStatus::Stale,
                task_status: None,
                task_note: None,
            },
        );
        let full_path = state.project_root.join(&adr.rel_path);
        if let Ok(doc) = ArtifactDocument::from_file(&full_path) {
            for edge in extract_trace_edges(&doc) {
                if edge.link_type == "satisfies" && edge.source_id.starts_with("REQ-") {
                    edges.insert(TraceEdgeItem {
                        source: edge.source_id,
                        target: edge.target_id,
                        link_type: edge.link_type,
                    });
                }
            }
        }
    }

    // 4. Parse TASK nodes, `REQ/ADR -> TASK` implements edges, `TASK -> TASK` depends_on edges, and task_progress
    let g3_status = status_of(Phase::G3Plan);
    let mut covered_reqs: BTreeSet<String> = BTreeSet::new();

    for task in &bundle.tasks {
        let progress = task_progress_map.get(&task.id);
        let task_status = progress.map(|p| p.status).unwrap_or(TaskStatus::Todo);
        let task_note = progress.and_then(|p| p.note.clone());

        nodes.insert(
            task.id.clone(),
            TraceNode {
                id: task.id.clone(),
                kind: "task".to_string(),
                label: task.title.clone(),
                phase: Phase::G3Plan,
                gate_status: g3_status,
                stale: g3_status == GateStatus::Stale,
                task_status: Some(task_status),
                task_note,
            },
        );

        for req_id in &task.req_ids {
            covered_reqs.insert(req_id.clone());
            edges.insert(TraceEdgeItem {
                source: req_id.clone(),
                target: task.id.clone(),
                link_type: "implements".to_string(),
            });
        }
        for adr_id in &task.adr_ids {
            edges.insert(TraceEdgeItem {
                source: adr_id.clone(),
                target: task.id.clone(),
                link_type: "implements".to_string(),
            });
        }
        for dep_id in &task.depends_on {
            edges.insert(TraceEdgeItem {
                source: dep_id.clone(),
                target: task.id.clone(),
                link_type: "depends_on".to_string(),
            });
        }
    }

    // Compute coverage and task status breakdown
    let mut coverage = TraceCoverageSummary::default();
    let mut declared_reqs = BTreeSet::new();
    for node in nodes.values() {
        match node.kind.as_str() {
            "intent" => coverage.total_intents += 1,
            "req" => {
                coverage.total_reqs += 1;
                declared_reqs.insert(node.id.clone());
            }
            "adr" => coverage.total_adrs += 1,
            "task" => {
                coverage.total_tasks += 1;
                match node.task_status.unwrap_or(TaskStatus::Todo) {
                    TaskStatus::Done => coverage.tasks_done += 1,
                    TaskStatus::InProgress => coverage.tasks_in_progress += 1,
                    TaskStatus::Blocked => coverage.tasks_blocked += 1,
                    TaskStatus::Todo => coverage.tasks_todo += 1,
                }
            }
            _ => {}
        }
    }
    coverage.covered_reqs = declared_reqs.intersection(&covered_reqs).count();

    // Sort nodes deterministically by phase order then ID
    let mut sorted_nodes: Vec<TraceNode> = nodes.into_values().collect();
    sorted_nodes.sort_by(|a, b| {
        a.phase
            .order_index()
            .cmp(&b.phase.order_index())
            .then_with(|| a.id.cmp(&b.id))
    });

    Ok(Json(TraceResponse {
        project: bundle.project_name,
        nodes: sorted_nodes,
        edges: edges.into_iter().collect(),
        coverage,
    }))
}

/// `GET /api/metrics` — returns aggregated proxy metrics and raw `routing_decisions` history.
pub async fn get_metrics(
    State(state): State<WebAppState>,
    Query(query): Query<MetricsQuery>,
) -> Result<Json<MetricsResponse>, ApiError> {
    let sm = StateMachine::open(&state.project_root)?;
    let filter_run = if query.all_runs {
        None
    } else {
        Some(sm.run_id())
    };
    let summary = load_metrics_summary(sm.store(), &state.config, filter_run)?;
    let decisions = sm.store().list_routing_decisions(filter_run)?;

    Ok(Json(MetricsResponse {
        project: sm.lockfile().project.clone(),
        run_id: sm.run_id().to_string(),
        all_runs: query.all_runs,
        summary,
        decisions,
    }))
}

// =============================================================================
// Markdown / Mermaid extraction helpers
// =============================================================================

/// Extracts all closed ` ```mermaid ` diagram blocks from a Markdown document body.
pub fn extract_mermaid_blocks(markdown_body: &str) -> Vec<String> {
    let mut blocks = Vec::new();
    let mut in_any_fence = false;
    let mut fence_ticks = 0usize;
    let mut in_mermaid = false;
    let mut current_lines: Vec<&str> = Vec::new();

    for line in markdown_body.lines() {
        let trimmed = line.trim();
        if !in_any_fence {
            let ticks = trimmed.bytes().take_while(|&b| b == b'`').count();
            if ticks >= 3 {
                let info = trimmed[ticks..].trim();
                let lang = info.split_whitespace().next().unwrap_or("");
                in_any_fence = true;
                fence_ticks = ticks;
                if lang.eq_ignore_ascii_case("mermaid") {
                    in_mermaid = true;
                    current_lines.clear();
                }
            }
            continue;
        }

        let closing_ticks = trimmed.bytes().take_while(|&b| b == b'`').count();
        let is_closing = closing_ticks >= fence_ticks && trimmed[closing_ticks..].trim().is_empty();
        if is_closing {
            if in_mermaid {
                let content = current_lines.join("\n").trim().to_string();
                if !content.is_empty() {
                    blocks.push(content);
                }
                current_lines.clear();
            }
            in_any_fence = false;
            in_mermaid = false;
            fence_ticks = 0;
            continue;
        }

        if in_mermaid {
            current_lines.push(line);
        }
    }

    blocks
}

fn extract_first_h1(body: &str) -> Option<String> {
    for line in body.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("# ") {
            let title = rest.trim();
            if !title.is_empty() {
                return Some(title.to_string());
            }
        }
    }
    None
}

fn extract_section_title(section_content: &str, fallback_id: &str) -> String {
    let first_line = section_content.lines().next().unwrap_or("").trim();
    let cleaned = first_line
        .trim_start_matches('#')
        .trim()
        .replace('`', "")
        .replace("**", "");
    if cleaned.is_empty() {
        fallback_id.to_string()
    } else {
        cleaned
    }
}

fn extract_bullet_or_heading_labels(body: &str, id_prefix: &str) -> BTreeMap<String, String> {
    let mut map = BTreeMap::new();
    for line in body.lines() {
        let trimmed = line.trim();
        if let Some(pos) = trimmed.find(id_prefix) {
            let rest = &trimmed[pos..];
            let id_len = id_prefix.len() + 3;
            if rest.len() >= id_len
                && rest[id_prefix.len()..id_len]
                    .bytes()
                    .all(|b| b.is_ascii_digit())
            {
                let id = rest[..id_len].to_string();
                if map.contains_key(&id) {
                    continue;
                }
                let cleaned = trimmed
                    .trim_start_matches(['#', '-', '*', ' '])
                    .replace('`', "")
                    .replace("**", "");
                let preview: String = cleaned.chars().take(120).collect();
                map.insert(id, preview);
            }
        }
    }
    map
}
