//! MCP Tools for focused task context and lightweight task/drift tracking
//! (`REQ-011`, `NFR-005`, `ADR-001`, `ADR-003`, `TASK-018`).
//!
//! Exposed tools:
//! - `list_tasks(status?: "todo"|"in_progress"|"done"|"blocked")`
//! - `get_task_context(task_id: string)`
//! - `mark_task_status(task_id: string, status: string, note?: string)`
//! - `report_spec_drift(ref_id: string, description: string)`
//!
//! Transport invariant (`ADR-001`):
//! - Never write to `stdout` (`println!`/`print!` strictly forbidden).
//! - Emit diagnostics exclusively via `tracing` (`stderr`).

use crate::domain::artifact::{ArtifactId, IdPrefix};
use crate::domain::export::{SddBundle, TaskSpec};
use crate::domain::state_machine::StateMachine;
use crate::storage::{DriftReportRecord, StateStore, TaskProgressRecord, TaskStatus};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::str::FromStr;

/// Canonical list of MCP tool names exposed by `okspec mcp`.
pub const AVAILABLE_TOOLS: &[&str] = &[
    "list_tasks",
    "get_task_context",
    "mark_task_status",
    "report_spec_drift",
];

/// Canonical list of valid `task_progress` statuses.
pub const VALID_TASK_STATUSES: &[&str] = &["todo", "in_progress", "done", "blocked"];

/// MCP `Tool` descriptor returned by `tools/list`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct McpToolDefinition {
    pub name: String,
    pub description: String,
    #[serde(rename = "inputSchema")]
    pub input_schema: Value,
}

/// Text content item returned inside an MCP `tools/call` response.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpTextContent {
    #[serde(rename = "type")]
    pub kind: String,
    pub text: String,
}

/// MCP `CallToolResult` envelope returned by `tools/call`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct McpToolCallResult {
    pub content: Vec<McpTextContent>,
    #[serde(rename = "structuredContent", skip_serializing_if = "Option::is_none")]
    pub structured_content: Option<Value>,
    #[serde(rename = "isError")]
    pub is_error: bool,
}

impl McpToolCallResult {
    fn from_text_and_structured(text: String, structured: Value) -> Self {
        Self {
            content: vec![McpTextContent {
                kind: "text".to_string(),
                text,
            }],
            structured_content: Some(structured),
            is_error: false,
        }
    }

    fn from_json<T: Serialize>(payload: &T) -> Result<Self, ToolError> {
        let structured = serde_json::to_value(payload).map_err(|err| ToolError::Internal {
            detail: format!("Error serializando respuesta de herramienta MCP: {err}"),
        })?;
        let pretty = serde_json::to_string_pretty(&structured).map_err(|err| {
            ToolError::Internal {
                detail: format!("Error formateando respuesta JSON de herramienta MCP: {err}"),
            }
        })?;
        Ok(Self::from_text_and_structured(pretty, structured))
    }
}

/// Structured tool execution error mapped by `McpServer` into standard JSON-RPC 2.0 errors.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ToolError {
    UnknownTool {
        tool: String,
        available_tools: Vec<String>,
    },
    InvalidArguments {
        tool: String,
        reason: String,
    },
    InvalidStatus {
        tool: String,
        status: String,
        valid_statuses: Vec<String>,
    },
    TaskNotFound {
        tool: String,
        task_id: String,
        valid_task_ids: Vec<String>,
    },
    RefNotFound {
        tool: String,
        ref_id: String,
        reason: String,
        valid_ref_ids: Vec<String>,
    },
    Internal {
        detail: String,
    },
}

// =============================================================================
// Tool Output Payloads
// =============================================================================

/// Aggregated task status counters returned by `list_tasks`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskStatusCounts {
    pub todo: usize,
    pub in_progress: usize,
    pub done: usize,
    pub blocked: usize,
}

/// Single task entry returned inside [`ListTasksOutput`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskListItem {
    pub task_id: String,
    pub title: String,
    pub status: TaskStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<String>,
    pub depends_on: Vec<String>,
    pub req_ids: Vec<String>,
    pub nfr_ids: Vec<String>,
    pub adr_ids: Vec<String>,
}

/// Structured output of `list_tasks`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ListTasksOutput {
    pub project: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub filter_status: Option<TaskStatus>,
    pub total_tasks: usize,
    pub returned_tasks: usize,
    pub counts: TaskStatusCounts,
    pub tasks: Vec<TaskListItem>,
}

/// Dependency summary included inside [`TaskContextOutput`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskDependencySummary {
    pub task_id: String,
    pub title: String,
    pub status: TaskStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

/// Focused requirement section included inside [`TaskContextOutput`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FocusedRequirement {
    pub id: String,
    pub content: String,
}

/// Focused ADR rule included inside [`TaskContextOutput`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FocusedAdr {
    pub id: String,
    pub title: String,
    pub rel_path: String,
    pub inviolable_rule: String,
}

/// Structured output of `get_task_context` (`REQ-011`).
///
/// Contains exclusively the requested task, its direct dependencies, its linked
/// `REQ`/`NFR`/`ADR` entries, relevant drift reports, and `Out of Scope`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskContextOutput {
    pub project: String,
    pub task_id: String,
    pub title: String,
    pub status: TaskStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<String>,
    pub body: String,
    pub dependencies: Vec<TaskDependencySummary>,
    pub requirements: Vec<FocusedRequirement>,
    pub nfrs: Vec<FocusedRequirement>,
    pub adrs: Vec<FocusedAdr>,
    pub out_of_scope: Vec<String>,
    pub drift_reports: Vec<DriftReportRecord>,
}

/// Structured output of `mark_task_status`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MarkTaskStatusOutput {
    pub project: String,
    pub run_id: String,
    pub task_id: String,
    pub title: String,
    pub status: TaskStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    pub updated_at: String,
}

/// Structured output of `report_spec_drift`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReportSpecDriftOutput {
    pub project: String,
    pub id: String,
    pub run_id: String,
    pub ref_id: String,
    pub description: String,
    pub created_at: String,
}

// =============================================================================
// Public MCP Tool Registry & Dispatcher
// =============================================================================

/// Returns the static MCP tool definitions advertised by `tools/list`.
pub fn list_tools() -> Vec<McpToolDefinition> {
    vec![
        McpToolDefinition {
            name: "list_tasks".to_string(),
            description: "Lists TASK-NNN items from docs/sdd/03-plan.md with dependencies, linked REQ/NFR/ADR IDs, and current status in .okspec/state.db (optional status filter)."
                .to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "status": {
                        "type": "string",
                        "enum": VALID_TASK_STATUSES,
                        "description": "Optional task status filter: todo, in_progress, done, or blocked."
                    }
                },
                "additionalProperties": false
            }),
        },
        McpToolDefinition {
            name: "get_task_context".to_string(),
            description: "Returns a focused context pack for a single TASK-NNN: full task definition, direct dependencies, only linked REQ/NFR/ADR entries, and Out of Scope boundaries."
                .to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "task_id": {
                        "type": "string",
                        "description": "Exact task ID from docs/sdd/03-plan.md (e.g. TASK-001)."
                    }
                },
                "required": ["task_id"],
                "additionalProperties": false
            }),
        },
        McpToolDefinition {
            name: "mark_task_status".to_string(),
            description: "Updates lightweight task progress for a TASK-NNN (todo, in_progress, done, blocked) with an optional note in .okspec/state.db; immediately visible in okspec status and okspec ui."
                .to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "task_id": {
                        "type": "string",
                        "description": "Existing task ID from docs/sdd/03-plan.md (e.g. TASK-018)."
                    },
                    "status": {
                        "type": "string",
                        "enum": VALID_TASK_STATUSES,
                        "description": "New task status: todo, in_progress, done, or blocked."
                    },
                    "note": {
                        "type": "string",
                        "description": "Optional brief progress note, evidence, or blocker reason."
                    }
                },
                "required": ["task_id", "status"],
                "additionalProperties": false
            }),
        },
        McpToolDefinition {
            name: "report_spec_drift".to_string(),
            description: "Records a traceable spec drift report against a REQ-NNN, ADR-NNN, or NFR-NNN in .okspec/state.db; immediately visible in okspec status and okspec ui."
                .to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "ref_id": {
                        "type": "string",
                        "description": "Affected traceable ID (REQ-NNN, ADR-NNN, or NFR-NNN, e.g. REQ-011 or ADR-002)."
                    },
                    "description": {
                        "type": "string",
                        "description": "Clear, actionable description of the detected spec drift."
                    }
                },
                "required": ["ref_id", "description"],
                "additionalProperties": false
            }),
        },
    ]
}

/// Dispatches an MCP `tools/call` invocation against `project_root`.
pub fn call_tool(
    project_root: &Path,
    tool_name: &str,
    arguments: &Value,
) -> Result<McpToolCallResult, ToolError> {
    if !arguments.is_object() {
        return Err(ToolError::InvalidArguments {
            tool: tool_name.to_string(),
            reason: "`arguments` must be a JSON object".to_string(),
        });
    }

    match tool_name {
        "list_tasks" => handle_list_tasks(project_root, arguments),
        "get_task_context" => handle_get_task_context(project_root, arguments),
        "mark_task_status" => handle_mark_task_status(project_root, arguments),
        "report_spec_drift" => handle_report_spec_drift(project_root, arguments),
        other => Err(ToolError::UnknownTool {
            tool: other.to_string(),
            available_tools: AVAILABLE_TOOLS.iter().map(|s| (*s).to_string()).collect(),
        }),
    }
}

// =============================================================================
// Tool Handlers
// =============================================================================

fn handle_list_tasks(project_root: &Path, args: &Value) -> Result<McpToolCallResult, ToolError> {
    let tool = "list_tasks";
    let filter_status = parse_optional_status(tool, args, "status")?;

    let bundle = load_bundle(project_root)?;
    let progress_map = read_optional_task_progress(project_root)?;

    let mut counts = TaskStatusCounts::default();
    let mut items = Vec::with_capacity(bundle.tasks.len());

    for task in &bundle.tasks {
        let progress = progress_map.get(&task.id);
        let status = progress.map(|p| p.status).unwrap_or(TaskStatus::Todo);

        match status {
            TaskStatus::Todo => counts.todo += 1,
            TaskStatus::InProgress => counts.in_progress += 1,
            TaskStatus::Done => counts.done += 1,
            TaskStatus::Blocked => counts.blocked += 1,
        }

        if let Some(wanted) = filter_status
            && status != wanted
        {
            continue;
        }

        items.push(TaskListItem {
            task_id: task.id.clone(),
            title: task.title.clone(),
            status,
            note: progress.and_then(|p| p.note.clone()),
            updated_at: progress.map(|p| p.updated_at.clone()),
            depends_on: task.depends_on.clone(),
            req_ids: task.req_ids.clone(),
            nfr_ids: task.nfr_ids.clone(),
            adr_ids: task.adr_ids.clone(),
        });
    }

    let output = ListTasksOutput {
        project: bundle.project_name,
        filter_status,
        total_tasks: bundle.tasks.len(),
        returned_tasks: items.len(),
        counts,
        tasks: items,
    };

    tracing::debug!(
        returned_tasks = output.returned_tasks,
        total_tasks = output.total_tasks,
        "MCP tool `list_tasks` ejecutada"
    );

    McpToolCallResult::from_json(&output)
}

fn handle_get_task_context(
    project_root: &Path,
    args: &Value,
) -> Result<McpToolCallResult, ToolError> {
    let tool = "get_task_context";
    let raw_task_id = require_non_empty_string(tool, args, "task_id")?;
    let normalized_id = raw_task_id.to_ascii_uppercase();

    let bundle = load_bundle(project_root)?;
    let task = find_task_or_err(&bundle, tool, &normalized_id)?;

    let progress_map = read_optional_task_progress(project_root)?;
    let all_drifts = read_optional_drift_reports(project_root)?;

    let own_progress = progress_map.get(&task.id);
    let own_status = own_progress.map(|p| p.status).unwrap_or(TaskStatus::Todo);
    let own_note = own_progress.and_then(|p| p.note.clone());
    let own_updated_at = own_progress.map(|p| p.updated_at.clone());

    let task_titles: BTreeMap<&str, &str> = bundle
        .tasks
        .iter()
        .map(|t| (t.id.as_str(), t.title.as_str()))
        .collect();

    let dependencies: Vec<TaskDependencySummary> = task
        .depends_on
        .iter()
        .map(|dep_id| {
            let dep_prog = progress_map.get(dep_id);
            TaskDependencySummary {
                task_id: dep_id.clone(),
                title: task_titles
                    .get(dep_id.as_str())
                    .copied()
                    .unwrap_or(dep_id.as_str())
                    .to_string(),
                status: dep_prog.map(|p| p.status).unwrap_or(TaskStatus::Todo),
                note: dep_prog.and_then(|p| p.note.clone()),
            }
        })
        .collect();

    let requirements: Vec<FocusedRequirement> = task
        .req_ids
        .iter()
        .filter_map(|req_id| {
            bundle
                .req_sections
                .get(req_id)
                .map(|content| FocusedRequirement {
                    id: req_id.clone(),
                    content: content.clone(),
                })
        })
        .collect();

    let nfrs: Vec<FocusedRequirement> = task
        .nfr_ids
        .iter()
        .filter_map(|nfr_id| {
            bundle
                .nfr_lines
                .get(nfr_id)
                .map(|content| FocusedRequirement {
                    id: nfr_id.clone(),
                    content: content.clone(),
                })
        })
        .collect();

    let adrs: Vec<FocusedAdr> = task
        .adr_ids
        .iter()
        .filter_map(|adr_id| {
            bundle.adrs.get(adr_id).map(|adr| FocusedAdr {
                id: adr.id.clone(),
                title: adr.title.clone(),
                rel_path: adr.rel_path.clone(),
                inviolable_rule: adr.inviolable_rule.clone(),
            })
        })
        .collect();

    // Surface ONLY drift reports linked to this task's REQ/NFR/ADR IDs so no unrelated IDs leak.
    let linked_refs: BTreeSet<&str> = task
        .req_ids
        .iter()
        .chain(task.nfr_ids.iter())
        .chain(task.adr_ids.iter())
        .map(String::as_str)
        .collect();

    let drift_reports: Vec<DriftReportRecord> = all_drifts
        .into_iter()
        .filter(|d| linked_refs.contains(d.ref_id.as_str()))
        .collect();

    // Reuse SddBundle's focused prompt renderer (`src/domain/export.rs`) and append live state.
    let mut rendered_md = bundle
        .render_task_prompt(&task.id)
        .ok_or_else(|| ToolError::Internal {
            detail: format!("Failed to render focused context for '{}'", task.id),
        })?;

    rendered_md.push_str("\n---\n\n## 5. Current Execution Status (MCP)\n\n");
    rendered_md.push_str(&format!("- **Status:** `{own_status}`\n"));
    if let Some(ref note) = own_note {
        rendered_md.push_str(&format!("- **Note:** {note}\n"));
    }
    if !dependencies.is_empty() {
        rendered_md.push_str("- **Direct dependency status:**\n");
        for dep in &dependencies {
            rendered_md.push_str(&format!(
                "  - `{}` — {} (`{}`)\n",
                dep.task_id, dep.title, dep.status
            ));
        }
    }
    if !drift_reports.is_empty() {
        rendered_md.push_str("- **Linked Spec Drift reports:**\n");
        for drift in &drift_reports {
            rendered_md.push_str(&format!(
                "  - `{}` ({}): {}\n",
                drift.ref_id, drift.created_at, drift.description
            ));
        }
    }

    let output = TaskContextOutput {
        project: bundle.project_name.clone(),
        task_id: task.id.clone(),
        title: task.title.clone(),
        status: own_status,
        note: own_note,
        updated_at: own_updated_at,
        body: task.body.clone(),
        dependencies,
        requirements,
        nfrs,
        adrs,
        out_of_scope: bundle.out_of_scope.clone(),
        drift_reports,
    };

    let structured = serde_json::to_value(&output).map_err(|err| ToolError::Internal {
        detail: format!("Failed to serialize task context: {err}"),
    })?;

    tracing::debug!(
        task_id = %task.id,
        reqs = output.requirements.len(),
        adrs = output.adrs.len(),
        "MCP tool `get_task_context` executed"
    );

    Ok(McpToolCallResult::from_text_and_structured(
        rendered_md,
        structured,
    ))
}

fn handle_mark_task_status(
    project_root: &Path,
    args: &Value,
) -> Result<McpToolCallResult, ToolError> {
    let tool = "mark_task_status";
    let raw_task_id = require_non_empty_string(tool, args, "task_id")?;
    let normalized_id = raw_task_id.to_ascii_uppercase();

    let raw_status = require_non_empty_string(tool, args, "status")?;
    let parsed_status = TaskStatus::from_str(&raw_status).map_err(|_| ToolError::InvalidStatus {
        tool: tool.to_string(),
        status: raw_status,
        valid_statuses: VALID_TASK_STATUSES
            .iter()
            .map(|s| (*s).to_string())
            .collect(),
    })?;

    let note = parse_optional_string(tool, args, "note")?;

    let bundle = load_bundle(project_root)?;
    let task = find_task_or_err(&bundle, tool, &normalized_id)?;

    let sm = StateMachine::open(project_root).map_err(|err| ToolError::Internal {
        detail: format!("Failed to open .okspec/state.db: {err}"),
    })?;

    let record = sm
        .store()
        .upsert_task_progress(sm.run_id(), &task.id, parsed_status, note.as_deref())
        .map_err(|err| ToolError::Internal {
            detail: format!("Failed to persist progress for task '{}': {err}", task.id),
        })?;

    tracing::info!(
        task_id = %record.task_id,
        status = %record.status,
        "MCP tool `mark_task_status` persisted to state.db"
    );

    let output = MarkTaskStatusOutput {
        project: bundle.project_name.clone(),
        run_id: record.run_id,
        task_id: record.task_id,
        title: task.title.clone(),
        status: record.status,
        note: record.note,
        updated_at: record.updated_at,
    };

    McpToolCallResult::from_json(&output)
}

fn handle_report_spec_drift(
    project_root: &Path,
    args: &Value,
) -> Result<McpToolCallResult, ToolError> {
    let tool = "report_spec_drift";
    let raw_ref_id = require_non_empty_string(tool, args, "ref_id")?;
    let normalized_ref = raw_ref_id.to_ascii_uppercase();
    let description = require_non_empty_string(tool, args, "description")?;

    let bundle = load_bundle(project_root)?;
    let valid_ref_ids = collect_valid_drift_ref_ids(&bundle);

    let Some(parsed_id) = ArtifactId::parse(&normalized_ref) else {
        return Err(ToolError::RefNotFound {
            tool: tool.to_string(),
            ref_id: normalized_ref,
            reason: "Invalid `ref_id` format (expected REQ-NNN, ADR-NNN, or NFR-NNN)"
                .to_string(),
            valid_ref_ids,
        });
    };

    if !matches!(
        parsed_id.prefix,
        IdPrefix::Req | IdPrefix::Adr | IdPrefix::Nfr
    ) {
        return Err(ToolError::RefNotFound {
            tool: tool.to_string(),
            ref_id: normalized_ref,
            reason: "Spec drift reports must target a REQ-NNN, ADR-NNN, or NFR-NNN"
                .to_string(),
            valid_ref_ids,
        });
    }

    if !valid_ref_ids.is_empty() && !valid_ref_ids.contains(&normalized_ref) {
        return Err(ToolError::RefNotFound {
            tool: tool.to_string(),
            ref_id: normalized_ref,
            reason: "Reference not found in project SDD artifacts".to_string(),
            valid_ref_ids,
        });
    }

    let sm = StateMachine::open(project_root).map_err(|err| ToolError::Internal {
        detail: format!("Failed to open .okspec/state.db: {err}"),
    })?;

    let record = sm
        .store()
        .insert_drift_report(sm.run_id(), &normalized_ref, &description)
        .map_err(|err| ToolError::Internal {
            detail: format!("Failed to record spec drift for '{normalized_ref}': {err}"),
        })?;

    tracing::info!(
        ref_id = %record.ref_id,
        drift_id = %record.id,
        "MCP tool `report_spec_drift` persisted to state.db"
    );

    let output = ReportSpecDriftOutput {
        project: bundle.project_name,
        id: record.id,
        run_id: record.run_id,
        ref_id: record.ref_id,
        description: record.description,
        created_at: record.created_at,
    };

    McpToolCallResult::from_json(&output)
}

// =============================================================================
// Internal Helpers
// =============================================================================

fn load_bundle(project_root: &Path) -> Result<SddBundle, ToolError> {
    SddBundle::load(project_root).map_err(|err| ToolError::Internal {
        detail: format!("Failed to load project SDD artifacts: {err}"),
    })
}

fn find_task_or_err<'a>(
    bundle: &'a SddBundle,
    tool: &str,
    normalized_task_id: &str,
) -> Result<&'a TaskSpec, ToolError> {
    if let Some(task) = bundle
        .tasks
        .iter()
        .find(|t| t.id.eq_ignore_ascii_case(normalized_task_id))
    {
        return Ok(task);
    }

    let valid_task_ids: Vec<String> = bundle.tasks.iter().map(|t| t.id.clone()).collect();
    Err(ToolError::TaskNotFound {
        tool: tool.to_string(),
        task_id: normalized_task_id.to_string(),
        valid_task_ids,
    })
}

fn collect_valid_drift_ref_ids(bundle: &SddBundle) -> Vec<String> {
    let mut ids = Vec::new();
    ids.extend(bundle.req_sections.keys().cloned());
    ids.extend(bundle.adrs.keys().cloned());
    ids.extend(bundle.nfr_lines.keys().cloned());
    ids
}

/// Reads persisted `task_progress` rows if `.okspec/state.db` already exists, without creating
/// side-effect database files during read-only MCP tool invocations.
fn read_optional_task_progress(
    project_root: &Path,
) -> Result<BTreeMap<String, TaskProgressRecord>, ToolError> {
    let db_path = StateStore::default_state_db_path(project_root);
    if !db_path.is_file() {
        return Ok(BTreeMap::new());
    }

    let store = StateStore::open(&db_path).map_err(|err| ToolError::Internal {
        detail: format!("Failed to open .okspec/state.db: {err}"),
    })?;
    let Some(run) = store.get_latest_run().map_err(|err| ToolError::Internal {
        detail: format!("Failed to query active run in state.db: {err}"),
    })?
    else {
        return Ok(BTreeMap::new());
    };

    let rows = store
        .list_task_progress(&run.id)
        .map_err(|err| ToolError::Internal {
            detail: format!("Failed to list task_progress in state.db: {err}"),
        })?;

    Ok(rows
        .into_iter()
        .map(|row| (row.task_id.clone(), row))
        .collect())
}

/// Reads persisted `drift_reports` rows if `.okspec/state.db` already exists.
fn read_optional_drift_reports(project_root: &Path) -> Result<Vec<DriftReportRecord>, ToolError> {
    let db_path = StateStore::default_state_db_path(project_root);
    if !db_path.is_file() {
        return Ok(Vec::new());
    }

    let store = StateStore::open(&db_path).map_err(|err| ToolError::Internal {
        detail: format!("Failed to open .okspec/state.db: {err}"),
    })?;
    let Some(run) = store.get_latest_run().map_err(|err| ToolError::Internal {
        detail: format!("Failed to query active run in state.db: {err}"),
    })?
    else {
        return Ok(Vec::new());
    };

    store
        .list_drift_reports(&run.id)
        .map_err(|err| ToolError::Internal {
            detail: format!("Failed to list drift_reports in state.db: {err}"),
        })
}

fn require_non_empty_string(tool: &str, args: &Value, field: &str) -> Result<String, ToolError> {
    let Some(raw) = args.get(field) else {
        return Err(ToolError::InvalidArguments {
            tool: tool.to_string(),
            reason: format!("Missing required parameter `{field}`"),
        });
    };
    let Some(s) = raw.as_str() else {
        return Err(ToolError::InvalidArguments {
            tool: tool.to_string(),
            reason: format!("Parameter `{field}` must be a string"),
        });
    };
    let trimmed = s.trim();
    if trimmed.is_empty() {
        return Err(ToolError::InvalidArguments {
            tool: tool.to_string(),
            reason: format!("Parameter `{field}` cannot be empty"),
        });
    }
    Ok(trimmed.to_string())
}

fn parse_optional_string(
    tool: &str,
    args: &Value,
    field: &str,
) -> Result<Option<String>, ToolError> {
    match args.get(field) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                Ok(None)
            } else {
                Ok(Some(trimmed.to_string()))
            }
        }
        Some(_) => Err(ToolError::InvalidArguments {
            tool: tool.to_string(),
            reason: format!("Optional parameter `{field}` must be a string or null"),
        }),
    }
}

fn parse_optional_status(
    tool: &str,
    args: &Value,
    field: &str,
) -> Result<Option<TaskStatus>, ToolError> {
    let Some(raw_str) = parse_optional_string(tool, args, field)? else {
        return Ok(None);
    };

    TaskStatus::from_str(&raw_str)
        .map(Some)
        .map_err(|_| ToolError::InvalidStatus {
            tool: tool.to_string(),
            status: raw_str,
            valid_statuses: VALID_TASK_STATUSES
                .iter()
                .map(|s| (*s).to_string())
                .collect(),
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn copy_dir_recursive(src: &Path, dst: &Path) {
        fs::create_dir_all(dst).expect("mkdir dst");
        for entry in fs::read_dir(src).expect("read_dir") {
            let entry = entry.expect("dir entry");
            let ty = entry.file_type().expect("file_type");
            let dest_path = dst.join(entry.file_name());
            if ty.is_dir() {
                copy_dir_recursive(&entry.path(), &dest_path);
            } else {
                fs::copy(entry.path(), dest_path).expect("copy file");
            }
        }
    }

    fn setup_cloned_repo() -> tempfile::TempDir {
        let repo_root = Path::new(env!("CARGO_MANIFEST_DIR"));
        let temp = tempfile::tempdir().expect("tempdir");
        copy_dir_recursive(&repo_root.join("docs/sdd"), &temp.path().join("docs/sdd"));
        temp
    }

    #[test]
    fn mcp_tools_list_advertises_all_four_required_tools() {
        let tools = list_tools();
        let names: Vec<&str> = tools.iter().map(|t| t.name.as_str()).collect();
        assert_eq!(
            names,
            vec![
                "list_tasks",
                "get_task_context",
                "mark_task_status",
                "report_spec_drift"
            ]
        );
        for tool in tools {
            assert_eq!(tool.input_schema["type"], "object");
        }
    }

    #[test]
    fn mcp_tools_get_task_context_is_strictly_focused_on_linked_reqs_adrs_and_out_of_scope() {
        let temp = setup_cloned_repo();

        let res = call_tool(
            temp.path(),
            "get_task_context",
            &json!({ "task_id": "TASK-018" }),
        )
        .expect("get_task_context TASK-018");
        assert!(!res.is_error);

        let text = &res.content[0].text;
        let structured: TaskContextOutput =
            serde_json::from_value(res.structured_content.expect("structured"))
                .expect("deserialize TaskContextOutput");

        assert_eq!(structured.task_id, "TASK-018");
        assert_eq!(structured.status, TaskStatus::Todo);
        assert_eq!(
            structured
                .dependencies
                .iter()
                .map(|d| d.task_id.as_str())
                .collect::<Vec<_>>(),
            vec!["TASK-017", "TASK-002"]
        );
        assert_eq!(
            structured
                .requirements
                .iter()
                .map(|r| r.id.as_str())
                .collect::<Vec<_>>(),
            vec!["REQ-011"]
        );
        assert_eq!(
            structured
                .nfrs
                .iter()
                .map(|n| n.id.as_str())
                .collect::<Vec<_>>(),
            vec!["NFR-005"]
        );
        assert_eq!(
            structured
                .adrs
                .iter()
                .map(|a| a.id.as_str())
                .collect::<Vec<_>>(),
            vec!["ADR-001", "ADR-003"]
        );
        assert!(!structured.out_of_scope.is_empty());

        // Strictly no unrelated REQs or ADRs leaked into the Markdown package.
        assert!(text.contains("REQ-011"));
        assert!(text.contains("ADR-001"));
        assert!(text.contains("ADR-003"));
        assert!(text.contains("Out of Scope"));
        assert!(!text.contains("### `REQ-001`"));
        assert!(!text.contains("### `REQ-007`"));
        assert!(!text.contains("**`ADR-002`"));
        assert!(!text.contains("**`ADR-004`"));
    }

    #[test]
    fn mcp_tools_nonexistent_task_id_returns_structured_error_with_valid_ids() {
        let temp = setup_cloned_repo();

        let err = call_tool(
            temp.path(),
            "get_task_context",
            &json!({ "task_id": "TASK-999" }),
        )
        .expect_err("TASK-999 must fail");

        match err {
            ToolError::TaskNotFound {
                tool,
                task_id,
                valid_task_ids,
            } => {
                assert_eq!(tool, "get_task_context");
                assert_eq!(task_id, "TASK-999");
                assert_eq!(valid_task_ids.len(), 20);
                assert!(valid_task_ids.contains(&"TASK-001".to_string()));
                assert!(valid_task_ids.contains(&"TASK-018".to_string()));
            }
            other => panic!("Error inesperado: {other:?}"),
        }
    }

    #[test]
    fn mcp_tools_mark_task_status_list_filter_and_report_spec_drift_persist_to_sqlite() {
        let temp = setup_cloned_repo();

        // Mark TASK-017 done and TASK-018 in_progress
        let m1 = call_tool(
            temp.path(),
            "mark_task_status",
            &json!({
                "task_id": "task-017",
                "status": "done",
                "note": "MCP resources verificados"
            }),
        )
        .expect("mark TASK-017 done");
        let m1_out: MarkTaskStatusOutput =
            serde_json::from_value(m1.structured_content.expect("structured")).unwrap();
        assert_eq!(m1_out.task_id, "TASK-017");
        assert_eq!(m1_out.status, TaskStatus::Done);
        assert_eq!(m1_out.note.as_deref(), Some("MCP resources verificados"));

        let _ = call_tool(
            temp.path(),
            "mark_task_status",
            &json!({
                "task_id": "TASK-018",
                "status": "in_progress",
                "note": "Implementando tools MCP"
            }),
        )
        .expect("mark TASK-018 in_progress");

        // Filter `list_tasks` by status = "in_progress"
        let listed = call_tool(
            temp.path(),
            "list_tasks",
            &json!({ "status": "in_progress" }),
        )
        .expect("list_tasks filtered");
        let listed_out: ListTasksOutput =
            serde_json::from_value(listed.structured_content.expect("structured")).unwrap();
        assert_eq!(listed_out.total_tasks, 20);
        assert_eq!(listed_out.returned_tasks, 1);
        assert_eq!(listed_out.counts.done, 1);
        assert_eq!(listed_out.counts.in_progress, 1);
        assert_eq!(listed_out.counts.todo, 18);
        assert_eq!(listed_out.tasks[0].task_id, "TASK-018");

        // Report spec drift against REQ-011 and verify get_task_context surfaces it ONLY for linked tasks
        let drift_res = call_tool(
            temp.path(),
            "report_spec_drift",
            &json!({
                "ref_id": "REQ-011",
                "description": "Cliente MCP antiguo ignora structuredContent; se incluye también en content.text"
            }),
        )
        .expect("report_spec_drift REQ-011");
        let drift_out: ReportSpecDriftOutput =
            serde_json::from_value(drift_res.structured_content.expect("structured")).unwrap();
        assert_eq!(drift_out.ref_id, "REQ-011");

        // TASK-018 links REQ-011 -> sees the drift report AND updated dependency TASK-017=done!
        let ctx_18 = call_tool(
            temp.path(),
            "get_task_context",
            &json!({ "task_id": "TASK-018" }),
        )
        .expect("get_task_context TASK-018");
        let ctx_18_out: TaskContextOutput =
            serde_json::from_value(ctx_18.structured_content.expect("structured")).unwrap();
        assert_eq!(ctx_18_out.status, TaskStatus::InProgress);
        assert_eq!(ctx_18_out.drift_reports.len(), 1);
        assert_eq!(ctx_18_out.drift_reports[0].ref_id, "REQ-011");
        let dep_17 = ctx_18_out
            .dependencies
            .iter()
            .find(|d| d.task_id == "TASK-017")
            .expect("dep TASK-017");
        assert_eq!(dep_17.status, TaskStatus::Done);

        // TASK-001 does NOT link REQ-011 -> zero drift reports leaked!
        let ctx_01 = call_tool(
            temp.path(),
            "get_task_context",
            &json!({ "task_id": "TASK-001" }),
        )
        .expect("get_task_context TASK-001");
        let ctx_01_out: TaskContextOutput =
            serde_json::from_value(ctx_01.structured_content.expect("structured")).unwrap();
        assert!(ctx_01_out.drift_reports.is_empty());

        // Invalid ref_id returns RefNotFound with valid_ref_ids
        let bad_ref = call_tool(
            temp.path(),
            "report_spec_drift",
            &json!({ "ref_id": "REQ-999", "description": "no existe" }),
        )
        .expect_err("REQ-999 must fail");
        assert!(matches!(bad_ref, ToolError::RefNotFound { .. }));
    }
}
