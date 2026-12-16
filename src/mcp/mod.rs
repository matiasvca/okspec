//! Embedded Model Context Protocol (MCP) Server over `stdio` (JSON-RPC 2.0)
//! (`REQ-011`, `NFR-005`, `ADR-001`).
//!
//! Critical transport invariant:
//! - `stdout` is strictly reserved for newline-delimited JSON-RPC 2.0 frames.
//! - All diagnostic logs are emitted exclusively via `tracing` (routed to `stderr` in `src/main.rs`).
//! - Never call `println!` or `print!` anywhere inside `src/mcp/` or core modules.

pub mod resources;
pub mod tools;

pub use resources::{
    MARKDOWN_MIME_TYPE, McpResource, McpResourceContent, McpResourceTemplate, ResourceError,
};
pub use tools::{
    FocusedAdr, FocusedRequirement, ListTasksOutput, MarkTaskStatusOutput, McpTextContent,
    McpToolCallResult, McpToolDefinition, ReportSpecDriftOutput, TaskContextOutput,
    TaskDependencySummary, TaskListItem, TaskStatusCounts, ToolError,
};

use crate::error::{OkspecError, Result};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::io::{self, BufRead, Write};
use std::path::PathBuf;

/// Default MCP protocol revision negotiated during `initialize`.
pub const MCP_PROTOCOL_VERSION: &str = "2024-11-05";
const SUPPORTED_PROTOCOL_VERSIONS: &[&str] = &["2024-11-05", "2025-03-26", "2025-06-18"];

/// Standard JSON-RPC 2.0 & MCP error codes.
pub mod rpc_code {
    pub const PARSE_ERROR: i64 = -32700;
    pub const INVALID_REQUEST: i64 = -32600;
    pub const METHOD_NOT_FOUND: i64 = -32601;
    pub const INVALID_PARAMS: i64 = -32602;
    pub const INTERNAL_ERROR: i64 = -32603;
    /// MCP-defined code for unknown or missing resource URIs.
    pub const RESOURCE_NOT_FOUND: i64 = -32002;
}

/// Incoming JSON-RPC 2.0 request/notification envelope.
#[derive(Debug, Clone, Deserialize)]
struct JsonRpcRequest {
    jsonrpc: Option<String>,
    #[serde(default)]
    id: Option<Value>,
    method: Option<String>,
    #[serde(default)]
    params: Option<Value>,
}

/// Outgoing JSON-RPC 2.0 response envelope.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct JsonRpcResponse {
    pub jsonrpc: String,
    pub id: Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<JsonRpcError>,
}

/// Structured JSON-RPC 2.0 error object.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct JsonRpcError {
    pub code: i64,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
}

impl JsonRpcResponse {
    pub fn ok(id: Value, result: Value) -> Self {
        Self {
            jsonrpc: "2.0".to_string(),
            id,
            result: Some(result),
            error: None,
        }
    }

    pub fn err(id: Value, code: i64, message: impl Into<String>, data: Option<Value>) -> Self {
        Self {
            jsonrpc: "2.0".to_string(),
            id,
            result: None,
            error: Some(JsonRpcError {
                code,
                message: message.into(),
                data,
            }),
        }
    }
}

/// Embedded MCP server bound to a single `okspec` project workspace.
#[derive(Debug, Clone)]
pub struct McpServer {
    project_root: PathBuf,
}

impl McpServer {
    /// Creates an [`McpServer`] serving SDD resources and MCP tools from `project_root`.
    pub fn new(project_root: impl Into<PathBuf>) -> Self {
        Self {
            project_root: project_root.into(),
        }
    }

    pub fn project_root(&self) -> &std::path::Path {
        &self.project_root
    }

    /// Runs the JSON-RPC 2.0 transport loop over process `stdin` / `stdout` until EOF.
    pub fn serve_stdio(&self) -> Result<()> {
        tracing::info!(
            project_root = %self.project_root.display(),
            "okspec MCP server started over stdio (logs strictly to stderr)"
        );
        let stdin = io::stdin();
        let stdout = io::stdout();
        self.serve_io(stdin.lock(), stdout.lock())
    }

    /// Processes newline-delimited JSON-RPC 2.0 frames from `reader`, writing responses to `writer`.
    ///
    /// Guarantees that every line written to `writer` is a single valid JSON-RPC 2.0 object
    /// followed by `\n` and flushed immediately.
    pub fn serve_io<R: BufRead, W: Write>(&self, mut reader: R, mut writer: W) -> Result<()> {
        let mut line = String::new();
        loop {
            line.clear();
            let bytes_read = reader
                .read_line(&mut line)
                .map_err(|source| OkspecError::Io { path: None, source })?;
            if bytes_read == 0 {
                tracing::debug!("EOF received on stdin; shutting down MCP server cleanly");
                break;
            }

            if let Some(response_line) = self.handle_line(&line) {
                writer
                    .write_all(response_line.as_bytes())
                    .map_err(|source| OkspecError::Io { path: None, source })?;
                writer
                    .write_all(b"\n")
                    .map_err(|source| OkspecError::Io { path: None, source })?;
                writer
                    .flush()
                    .map_err(|source| OkspecError::Io { path: None, source })?;
            }
        }
        Ok(())
    }

    /// Processes a single incoming JSON-RPC 2.0 line and returns the serialized single-line response,
    /// or `None` for blank lines and JSON-RPC notifications (no `id`).
    pub fn handle_line(&self, raw_line: &str) -> Option<String> {
        let trimmed = raw_line.trim();
        if trimmed.is_empty() {
            return None;
        }

        let response = self.handle_frame(trimmed)?;
        match serde_json::to_string(&response) {
            Ok(serialized) => Some(serialized),
            Err(err) => {
                tracing::error!(error = %err, "Failed to serialize JSON-RPC response");
                let fallback = JsonRpcResponse::err(
                    Value::Null,
                    rpc_code::INTERNAL_ERROR,
                    "Internal error serializing JSON-RPC response",
                    None,
                );
                serde_json::to_string(&fallback).ok()
            }
        }
    }

    /// Parses and dispatches a JSON-RPC 2.0 message frame into an optional [`JsonRpcResponse`].
    pub fn handle_frame(&self, frame: &str) -> Option<JsonRpcResponse> {
        let parsed: JsonRpcRequest = match serde_json::from_str(frame) {
            Ok(req) => req,
            Err(err) => {
                tracing::warn!(error = %err, "Invalid JSON-RPC frame received");
                return Some(JsonRpcResponse::err(
                    Value::Null,
                    rpc_code::PARSE_ERROR,
                    format!("Parse error: {err}"),
                    None,
                ));
            }
        };

        let is_notification = parsed.id.is_none();
        let req_id = parsed.id.clone().unwrap_or(Value::Null);

        if parsed.jsonrpc.as_deref() != Some("2.0") {
            return Some(JsonRpcResponse::err(
                req_id,
                rpc_code::INVALID_REQUEST,
                "Invalid Request: `jsonrpc` field must be exactly \"2.0\"",
                None,
            ));
        }

        let Some(method) = parsed.method.as_deref().map(str::trim).filter(|m| !m.is_empty())
        else {
            return Some(JsonRpcResponse::err(
                req_id,
                rpc_code::INVALID_REQUEST,
                "Invalid Request: missing `method` field",
                None,
            ));
        };

        // Notifications carry no `id` and MUST NOT produce a response per JSON-RPC 2.0 / MCP.
        if is_notification {
            tracing::debug!(method = method, "MCP notification received");
            return None;
        }

        let params = parsed.params.unwrap_or_else(|| json!({}));
        Some(self.dispatch_method(req_id, method, &params))
    }

    fn dispatch_method(&self, id: Value, method: &str, params: &Value) -> JsonRpcResponse {
        tracing::debug!(method = method, "Dispatching MCP method");

        match method {
            "initialize" => self.handle_initialize(id, params),
            "ping" => JsonRpcResponse::ok(id, json!({})),
            "resources/list" => self.handle_resources_list(id),
            "resources/templates/list" => self.handle_resource_templates_list(id),
            "resources/read" => self.handle_resources_read(id, params),
            "tools/list" => self.handle_tools_list(id),
            "tools/call" => self.handle_tools_call(id, params),
            other => JsonRpcResponse::err(
                id,
                rpc_code::METHOD_NOT_FOUND,
                format!("Method not found: '{other}'"),
                None,
            ),
        }
    }

    fn handle_initialize(&self, id: Value, params: &Value) -> JsonRpcResponse {
        let negotiated_version = params
            .get("protocolVersion")
            .and_then(Value::as_str)
            .filter(|v| SUPPORTED_PROTOCOL_VERSIONS.contains(v))
            .unwrap_or(MCP_PROTOCOL_VERSION);

        JsonRpcResponse::ok(
            id,
            json!({
                "protocolVersion": negotiated_version,
                "capabilities": {
                    "resources": {
                        "subscribe": false,
                        "listChanged": false
                    },
                    "tools": {
                        "listChanged": false
                    }
                },
                "serverInfo": {
                    "name": "okspec",
                    "version": env!("CARGO_PKG_VERSION")
                }
            }),
        )
    }

    fn handle_resources_list(&self, id: Value) -> JsonRpcResponse {
        let list = resources::list_resources(&self.project_root);
        JsonRpcResponse::ok(id, json!({ "resources": list }))
    }

    fn handle_resource_templates_list(&self, id: Value) -> JsonRpcResponse {
        let templates = resources::list_resource_templates();
        JsonRpcResponse::ok(id, json!({ "resourceTemplates": templates }))
    }

    fn handle_resources_read(&self, id: Value, params: &Value) -> JsonRpcResponse {
        let Some(uri) = params
            .get("uri")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            return JsonRpcResponse::err(
                id,
                rpc_code::INVALID_PARAMS,
                "Invalid params: `resources/read` requires string parameter `uri`",
                None,
            );
        };

        match resources::read_resource(&self.project_root, uri) {
            Ok(content) => JsonRpcResponse::ok(id, json!({ "contents": [content] })),
            Err(ResourceError::InvalidUri { uri, reason }) => JsonRpcResponse::err(
                id,
                rpc_code::INVALID_PARAMS,
                format!("Invalid URI '{uri}': {reason}"),
                Some(json!({ "uri": uri })),
            ),
            Err(ResourceError::NotFound {
                uri,
                available_uris,
            }) => JsonRpcResponse::err(
                id,
                rpc_code::RESOURCE_NOT_FOUND,
                format!("MCP resource not found: '{uri}'"),
                Some(json!({
                    "uri": uri,
                    "available_uris": available_uris
                })),
            ),
            Err(ResourceError::Io { uri, detail }) => JsonRpcResponse::err(
                id,
                rpc_code::INTERNAL_ERROR,
                format!("Error reading resource '{uri}': {detail}"),
                Some(json!({ "uri": uri })),
            ),
        }
    }

    fn handle_tools_list(&self, id: Value) -> JsonRpcResponse {
        let listed = tools::list_tools();
        JsonRpcResponse::ok(id, json!({ "tools": listed }))
    }

    fn handle_tools_call(&self, id: Value, params: &Value) -> JsonRpcResponse {
        let Some(tool_name) = params
            .get("name")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            return JsonRpcResponse::err(
                id,
                rpc_code::INVALID_PARAMS,
                "Invalid params: `tools/call` requires string parameter `name`",
                Some(json!({ "available_tools": tools::AVAILABLE_TOOLS })),
            );
        };

        let arguments = match params.get("arguments") {
            None | Some(Value::Null) => json!({}),
            Some(obj) if obj.is_object() => obj.clone(),
            Some(_) => {
                return JsonRpcResponse::err(
                    id,
                    rpc_code::INVALID_PARAMS,
                    format!("Invalid params in `{tool_name}`: `arguments` must be a JSON object"),
                    Some(json!({ "tool": tool_name })),
                );
            }
        };

        match tools::call_tool(&self.project_root, tool_name, &arguments) {
            Ok(result) => match serde_json::to_value(result) {
                Ok(val) => JsonRpcResponse::ok(id, val),
                Err(err) => JsonRpcResponse::err(
                    id,
                    rpc_code::INTERNAL_ERROR,
                    format!("Failed to serialize result for tool '{tool_name}': {err}"),
                    None,
                ),
            },
            Err(ToolError::UnknownTool {
                tool,
                available_tools,
            }) => JsonRpcResponse::err(
                id,
                rpc_code::INVALID_PARAMS,
                format!(
                    "Unknown MCP tool: '{tool}'. Available: {}",
                    available_tools.join(", ")
                ),
                Some(json!({
                    "tool": tool,
                    "available_tools": available_tools
                })),
            ),
            Err(ToolError::InvalidArguments { tool, reason }) => JsonRpcResponse::err(
                id,
                rpc_code::INVALID_PARAMS,
                format!("Invalid arguments for '{tool}': {reason}"),
                Some(json!({
                    "tool": tool,
                    "reason": reason
                })),
            ),
            Err(ToolError::InvalidStatus {
                tool,
                status,
                valid_statuses,
            }) => JsonRpcResponse::err(
                id,
                rpc_code::INVALID_PARAMS,
                format!(
                    "Invalid task status '{status}' in '{tool}'. Valid statuses: {}",
                    valid_statuses.join(", ")
                ),
                Some(json!({
                    "tool": tool,
                    "status": status,
                    "valid_statuses": valid_statuses
                })),
            ),
            Err(ToolError::TaskNotFound {
                tool,
                task_id,
                valid_task_ids,
            }) => JsonRpcResponse::err(
                id,
                rpc_code::INVALID_PARAMS,
                format!(
                    "Task '{task_id}' not found in docs/sdd/03-plan.md. Valid IDs: {}",
                    if valid_task_ids.is_empty() {
                        "(no tasks declared)".to_string()
                    } else {
                        valid_task_ids.join(", ")
                    }
                ),
                Some(json!({
                    "tool": tool,
                    "task_id": task_id,
                    "valid_task_ids": valid_task_ids
                })),
            ),
            Err(ToolError::RefNotFound {
                tool,
                ref_id,
                reason,
                valid_ref_ids,
            }) => JsonRpcResponse::err(
                id,
                rpc_code::INVALID_PARAMS,
                format!("Referencia inválida '{ref_id}' en '{tool}': {reason}"),
                Some(json!({
                    "tool": tool,
                    "ref_id": ref_id,
                    "reason": reason,
                    "valid_ref_ids": valid_ref_ids
                })),
            ),
            Err(ToolError::Internal { detail }) => JsonRpcResponse::err(
                id,
                rpc_code::INTERNAL_ERROR,
                detail,
                None,
            ),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;
    use std::path::Path;

    fn repo_root() -> &'static Path {
        Path::new(env!("CARGO_MANIFEST_DIR"))
    }

    #[test]
    fn mcp_resources_initialize_list_templates_and_read_all_okspec_uris_strict_jsonrpc() {
        let server = McpServer::new(repo_root());

        // Send full MCP session including notification (must emit 0 responses for notification).
        let input_frames = [
            json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "initialize",
                "params": {
                    "protocolVersion": "2024-11-05",
                    "capabilities": {},
                    "clientInfo": { "name": "test-client", "version": "1.0.0" }
                }
            })
            .to_string(),
            json!({
                "jsonrpc": "2.0",
                "method": "notifications/initialized"
            })
            .to_string(),
            json!({ "jsonrpc": "2.0", "id": 2, "method": "ping" }).to_string(),
            json!({ "jsonrpc": "2.0", "id": 3, "method": "resources/list" }).to_string(),
            json!({ "jsonrpc": "2.0", "id": 4, "method": "resources/templates/list" }).to_string(),
            json!({
                "jsonrpc": "2.0",
                "id": 5,
                "method": "resources/read",
                "params": { "uri": "okspec://intent" }
            })
            .to_string(),
            json!({
                "jsonrpc": "2.0",
                "id": 6,
                "method": "resources/read",
                "params": { "uri": "okspec://spec" }
            })
            .to_string(),
            json!({
                "jsonrpc": "2.0",
                "id": 7,
                "method": "resources/read",
                "params": { "uri": "okspec://architecture" }
            })
            .to_string(),
            json!({
                "jsonrpc": "2.0",
                "id": 8,
                "method": "resources/read",
                "params": { "uri": "okspec://adrs/ADR-002" }
            })
            .to_string(),
            json!({
                "jsonrpc": "2.0",
                "id": 9,
                "method": "resources/read",
                "params": { "uri": "okspec://plan" }
            })
            .to_string(),
        ]
        .join("\n")
            + "\n";

        let mut out_buf = Vec::new();
        server
            .serve_io(Cursor::new(input_frames.as_bytes()), &mut out_buf)
            .expect("serve_io must succeed");

        let stdout_str = String::from_utf8(out_buf).expect("valid utf8 stdout");
        let lines: Vec<&str> = stdout_str.lines().collect();
        // 10 input lines minus 1 notification = exactly 9 strict JSON-RPC lines!
        assert_eq!(lines.len(), 9, "stdout debe tener exactamente 9 frames JSON-RPC");

        let parsed: Vec<JsonRpcResponse> = lines
            .iter()
            .map(|l| {
                serde_json::from_str::<JsonRpcResponse>(l)
                    .unwrap_or_else(|e| panic!("Línea no JSON-RPC en stdout: {l}\nerror: {e}"))
            })
            .collect();

        // 1) initialize
        assert_eq!(parsed[0].id, json!(1));
        assert!(parsed[0].error.is_none());
        let init_res = parsed[0].result.as_ref().expect("init result");
        assert_eq!(init_res["protocolVersion"], "2024-11-05");
        assert_eq!(init_res["serverInfo"]["name"], "okspec");
        assert!(init_res["capabilities"]["resources"].is_object());
        assert!(init_res["capabilities"]["tools"].is_object());

        // 2) ping
        assert_eq!(parsed[1].id, json!(2));
        assert_eq!(parsed[1].result, Some(json!({})));

        // 3) resources/list contains 4 gates + 4 ADRs = 8 resources
        assert_eq!(parsed[2].id, json!(3));
        let listed = parsed[2].result.as_ref().expect("list result")["resources"]
            .as_array()
            .expect("resources array");
        let uris: Vec<&str> = listed
            .iter()
            .filter_map(|r| r["uri"].as_str())
            .collect();
        for expected in [
            "okspec://intent",
            "okspec://spec",
            "okspec://architecture",
            "okspec://adrs/ADR-001",
            "okspec://adrs/ADR-002",
            "okspec://adrs/ADR-003",
            "okspec://adrs/ADR-004",
            "okspec://plan",
        ] {
            assert!(uris.contains(&expected), "Falta resource {expected}: {uris:?}");
        }

        // 4) resources/templates/list
        let templates = parsed[3].result.as_ref().expect("templates")["resourceTemplates"]
            .as_array()
            .expect("templates array");
        assert_eq!(templates[0]["uriTemplate"], "okspec://adrs/{id}");

        // 5..9) resources/read contents
        let read_text = |idx: usize| -> &str {
            parsed[idx].result.as_ref().expect("read result")["contents"][0]["text"]
                .as_str()
                .expect("markdown text")
        };
        assert!(read_text(4).contains("INT-001"));
        assert!(read_text(5).contains("REQ-011"));
        assert!(read_text(6).contains("ARCH-001"));
        assert!(read_text(7).contains("Enum Dispatch"));
        assert!(read_text(8).contains("TASK-017"));
    }

    #[test]
    fn mcp_resources_handles_invalid_json_missing_uri_path_traversal_and_unknown_method() {
        let server = McpServer::new(repo_root());

        let frames = [
            "{not valid json".to_string(),
            json!({ "jsonrpc": "2.0", "id": "bad-method", "method": "foo/bar" }).to_string(),
            json!({
                "jsonrpc": "2.0",
                "id": "traversal",
                "method": "resources/read",
                "params": { "uri": "okspec://adrs/../../Cargo.toml" }
            })
            .to_string(),
            json!({
                "jsonrpc": "2.0",
                "id": "missing-adr",
                "method": "resources/read",
                "params": { "uri": "okspec://adrs/ADR-999" }
            })
            .to_string(),
            json!({
                "jsonrpc": "2.0",
                "id": "missing-param",
                "method": "resources/read",
                "params": {}
            })
            .to_string(),
        ]
        .join("\n")
            + "\n";

        let mut out_buf = Vec::new();
        server
            .serve_io(Cursor::new(frames.as_bytes()), &mut out_buf)
            .expect("serve_io error handling must not crash");

        let lines: Vec<JsonRpcResponse> = String::from_utf8(out_buf)
            .expect("utf8")
            .lines()
            .map(|l| serde_json::from_str(l).expect("every stdout line must be valid JSON-RPC"))
            .collect();
        assert_eq!(lines.len(), 5);

        assert_eq!(lines[0].error.as_ref().unwrap().code, rpc_code::PARSE_ERROR);
        assert_eq!(lines[1].error.as_ref().unwrap().code, rpc_code::METHOD_NOT_FOUND);
        assert_eq!(lines[2].error.as_ref().unwrap().code, rpc_code::INVALID_PARAMS);
        assert_eq!(lines[3].error.as_ref().unwrap().code, rpc_code::RESOURCE_NOT_FOUND);
        let available = lines[3].error.as_ref().unwrap().data.as_ref().unwrap()["available_uris"]
            .as_array()
            .expect("available_uris");
        assert!(!available.is_empty());
        assert_eq!(lines[4].error.as_ref().unwrap().code, rpc_code::INVALID_PARAMS);
    }
}
