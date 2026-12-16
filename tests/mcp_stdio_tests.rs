//! Subprocess `stdio` integration tests for `okspec mcp` (`TASK-017`, `TASK-018`, `REQ-011`, `ADR-001`).

use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use okspec::config::Config;
use okspec::mcp::rpc_code;
use okspec::storage::TaskStatus;
use okspec::web::{StatusResponse, TraceResponse, WebAppState, build_router};
use serde_json::{Value, json};
use std::fs;
use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};
use tower::ServiceExt;

fn okspec_bin() -> Command {
    Command::new(env!("CARGO_BIN_EXE_okspec"))
}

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

fn setup_cloned_sdd_workspace() -> tempfile::TempDir {
    let repo_root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let temp = tempfile::tempdir().expect("tempdir workspace");
    copy_dir_recursive(&repo_root.join("docs/sdd"), &temp.path().join("docs/sdd"));
    temp
}

/// Spawns the real `okspec mcp` binary against `workspace`, sends `frames`, asserts clean exit 0,
/// verifies `stderr` received tracing logs under `RUST_LOG=debug`, and guarantees EVERY line on
/// `stdout` parses strictly as a JSON-RPC 2.0 object.
fn run_mcp_session(workspace: &Path, config_home: &Path, frames: &[Value]) -> (Vec<Value>, String) {
    let mut child = okspec_bin()
        .env("OKSPEC_HOME", config_home)
        .env("RUST_LOG", "debug")
        .args(["-C"])
        .arg(workspace)
        .arg("mcp")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn okspec mcp");

    {
        let stdin = child.stdin.as_mut().expect("child stdin");
        for frame in frames {
            writeln!(stdin, "{frame}").expect("write json-rpc frame");
        }
        stdin.flush().expect("flush stdin");
    }

    let output = child.wait_with_output().expect("wait okspec mcp");
    assert!(
        output.status.success(),
        "okspec mcp debe terminar con exit 0 al cerrarse stdin; stderr:\n{}",
        String::from_utf8_lossy(&output.stderr)
    );

    let stdout = String::from_utf8(output.stdout).expect("valid utf8 stdout");
    let stderr = String::from_utf8(output.stderr).expect("valid utf8 stderr");

    assert!(
        stderr.contains("MCP") || stderr.contains("stdio"),
        "Esperaba logs de diagnóstico en stderr bajo RUST_LOG=debug, recibido:\n{stderr}"
    );

    let responses: Vec<Value> = stdout
        .lines()
        .map(|line| {
            serde_json::from_str::<Value>(line)
                .unwrap_or_else(|err| panic!("Texto no JSON-RPC en stdout: '{line}' ({err})"))
        })
        .collect();

    for resp in &responses {
        assert_eq!(resp["jsonrpc"], "2.0");
    }

    (responses, stderr)
}

#[test]
fn mcp_resources_real_binary_stdio_keeps_stdout_100_percent_jsonrpc_with_stderr_logs() {
    let repo_root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let config_home = tempfile::tempdir().expect("tempdir home");

    let frames = vec![
        json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": { "protocolVersion": "2024-11-05" }
        }),
        json!({
            "jsonrpc": "2.0",
            "method": "notifications/initialized"
        }),
        json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "resources/list"
        }),
        json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "resources/read",
            "params": { "uri": "okspec://adrs/ADR-002" }
        }),
        json!({
            "jsonrpc": "2.0",
            "id": 4,
            "method": "resources/read",
            "params": { "uri": "okspec://plan" }
        }),
    ];

    let (responses, _stderr) = run_mcp_session(repo_root, config_home.path(), &frames);
    assert_eq!(
        responses.len(),
        4,
        "stdout debe contener exactamente 4 frames JSON-RPC (sin texto extra ni respuesta a notification)"
    );

    assert_eq!(responses[0]["id"], 1);
    assert_eq!(responses[0]["result"]["serverInfo"]["name"], "okspec");
    assert!(responses[0]["result"]["capabilities"]["resources"].is_object());
    assert!(responses[0]["result"]["capabilities"]["tools"].is_object());

    let uris: Vec<&str> = responses[1]["result"]["resources"]
        .as_array()
        .expect("resources array")
        .iter()
        .filter_map(|r| r["uri"].as_str())
        .collect();
    assert!(uris.contains(&"okspec://intent"));
    assert!(uris.contains(&"okspec://spec"));
    assert!(uris.contains(&"okspec://architecture"));
    assert!(uris.contains(&"okspec://adrs/ADR-002"));
    assert!(uris.contains(&"okspec://plan"));

    let adr2_text = responses[2]["result"]["contents"][0]["text"]
        .as_str()
        .expect("ADR-002 text");
    assert!(adr2_text.contains("ProviderClient"));

    let plan_text = responses[3]["result"]["contents"][0]["text"]
        .as_str()
        .expect("plan text");
    assert!(plan_text.contains("TASK-017"));
}

#[tokio::test]
async fn mcp_tools_full_lifecycle_over_stdio_persists_and_reflects_in_status_and_web_api() {
    let workspace = setup_cloned_sdd_workspace();
    let config_home = tempfile::tempdir().expect("tempdir home");

    let frames = vec![
        json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": { "protocolVersion": "2024-11-05" }
        }),
        json!({
            "jsonrpc": "2.0",
            "method": "notifications/initialized"
        }),
        json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/list"
        }),
        json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "tools/call",
            "params": {
                "name": "list_tasks"
            }
        }),
        json!({
            "jsonrpc": "2.0",
            "id": 4,
            "method": "tools/call",
            "params": {
                "name": "get_task_context",
                "arguments": { "task_id": "TASK-001" }
            }
        }),
        json!({
            "jsonrpc": "2.0",
            "id": 5,
            "method": "tools/call",
            "params": {
                "name": "mark_task_status",
                "arguments": {
                    "task_id": "TASK-017",
                    "status": "done",
                    "note": "MCP resources verificados sobre stdio"
                }
            }
        }),
        json!({
            "jsonrpc": "2.0",
            "id": 6,
            "method": "tools/call",
            "params": {
                "name": "mark_task_status",
                "arguments": {
                    "task_id": "TASK-018",
                    "status": "in_progress",
                    "note": "Implementando tools MCP y tracking en state.db"
                }
            }
        }),
        json!({
            "jsonrpc": "2.0",
            "id": 7,
            "method": "tools/call",
            "params": {
                "name": "list_tasks",
                "arguments": { "status": "in_progress" }
            }
        }),
        json!({
            "jsonrpc": "2.0",
            "id": 8,
            "method": "tools/call",
            "params": {
                "name": "report_spec_drift",
                "arguments": {
                    "ref_id": "ADR-001",
                    "description": "Confirmar trazabilidad de logs MCP exclusivamente en stderr"
                }
            }
        }),
        json!({
            "jsonrpc": "2.0",
            "id": 9,
            "method": "tools/call",
            "params": {
                "name": "get_task_context",
                "arguments": { "task_id": "TASK-018" }
            }
        }),
    ];

    let (responses, _stderr) = run_mcp_session(workspace.path(), config_home.path(), &frames);
    // 10 frames minus 1 notification = exactly 9 responses.
    assert_eq!(responses.len(), 9);
    for (idx, resp) in responses.iter().enumerate() {
        assert!(
            resp.get("error").is_none(),
            "Respuesta #{idx} no debía contener error: {resp}"
        );
    }

    // 1) initialize advertises `tools` capability
    assert!(responses[0]["result"]["capabilities"]["tools"].is_object());

    // 2) tools/list exposes the 4 required tools
    let tool_names: Vec<&str> = responses[1]["result"]["tools"]
        .as_array()
        .expect("tools array")
        .iter()
        .filter_map(|t| t["name"].as_str())
        .collect();
    assert_eq!(
        tool_names,
        vec![
            "list_tasks",
            "get_task_context",
            "mark_task_status",
            "report_spec_drift"
        ]
    );

    // 3) list_tasks returns all 20 tasks initially todo
    let initial_list = &responses[2]["result"]["structuredContent"];
    assert_eq!(initial_list["total_tasks"], 20);
    assert_eq!(initial_list["returned_tasks"], 20);
    assert_eq!(initial_list["counts"]["todo"], 20);
    assert_eq!(responses[2]["result"]["isError"], false);

    // 4) get_task_context(TASK-001) contains ONLY its linked REQs/ADRs + Out of Scope
    let ctx01_text = responses[3]["result"]["content"][0]["text"]
        .as_str()
        .expect("TASK-001 markdown");
    let ctx01_struct = &responses[3]["result"]["structuredContent"];
    assert_eq!(ctx01_struct["task_id"], "TASK-001");
    assert!(ctx01_text.contains("REQ-001"));
    assert!(ctx01_text.contains("REQ-007"));
    assert!(ctx01_text.contains("ADR-001"));
    assert!(ctx01_text.contains("ADR-002"));
    assert!(ctx01_text.contains("Out of Scope"));
    assert!(
        !ctx01_text.contains("### `REQ-011`"),
        "TASK-001 no debe incluir REQ-011"
    );
    assert!(
        !ctx01_text.contains("**`ADR-003`"),
        "TASK-001 no debe incluir ADR-003"
    );

    // 5..6) mark_task_status persisted both updates
    assert_eq!(responses[4]["result"]["structuredContent"]["task_id"], "TASK-017");
    assert_eq!(responses[4]["result"]["structuredContent"]["status"], "done");
    assert_eq!(responses[5]["result"]["structuredContent"]["task_id"], "TASK-018");
    assert_eq!(
        responses[5]["result"]["structuredContent"]["status"],
        "in_progress"
    );

    // 7) Filtered list_tasks(status="in_progress") reflects live SQLite persistence
    let filtered = &responses[6]["result"]["structuredContent"];
    assert_eq!(filtered["returned_tasks"], 1);
    assert_eq!(filtered["counts"]["done"], 1);
    assert_eq!(filtered["counts"]["in_progress"], 1);
    assert_eq!(filtered["counts"]["todo"], 18);
    assert_eq!(filtered["tasks"][0]["task_id"], "TASK-018");

    // 8) report_spec_drift persisted ADR-001 drift
    assert_eq!(responses[7]["result"]["structuredContent"]["ref_id"], "ADR-001");

    // 9) get_task_context(TASK-018) reflects live status, done dependency TASK-017, and ADR-001 drift
    let ctx18_struct = &responses[8]["result"]["structuredContent"];
    assert_eq!(ctx18_struct["task_id"], "TASK-018");
    assert_eq!(ctx18_struct["status"], "in_progress");
    assert_eq!(ctx18_struct["drift_reports"].as_array().unwrap().len(), 1);
    assert_eq!(ctx18_struct["drift_reports"][0]["ref_id"], "ADR-001");
    let deps = ctx18_struct["dependencies"].as_array().unwrap();
    let dep17 = deps
        .iter()
        .find(|d| d["task_id"] == "TASK-017")
        .expect("TASK-017 dependency");
    assert_eq!(dep17["status"], "done");
    let ctx18_text = responses[8]["result"]["content"][0]["text"]
        .as_str()
        .expect("TASK-018 markdown");
    assert!(ctx18_text.contains("REQ-011"));
    assert!(ctx18_text.contains("ADR-001"));
    assert!(ctx18_text.contains("ADR-003"));
    assert!(!ctx18_text.contains("### `REQ-001`"));
    assert!(!ctx18_text.contains("**`ADR-002`"));

    // Verify `okspec status` reflects task_progress and drift_reports IMMEDIATELY (`TASK-018`, `REQ-011`)!
    let status_out = okspec_bin()
        .env("OKSPEC_HOME", config_home.path())
        .args(["-C"])
        .arg(workspace.path())
        .arg("status")
        .output()
        .expect("run okspec status");
    assert!(
        status_out.status.success(),
        "okspec status falló: {}",
        String::from_utf8_lossy(&status_out.stderr)
    );
    let status_stdout = String::from_utf8_lossy(&status_out.stdout);
    assert!(
        status_stdout.contains("0 stale"),
        "Gates deben seguir intactos:\n{status_stdout}"
    );
    assert!(
        status_stdout.contains("1/20 done"),
        "okspec status debe mostrar progreso MCP:\n{status_stdout}"
    );
    assert!(
        status_stdout.contains("TASK-017") && status_stdout.contains("done"),
        "okspec status debe reflejar TASK-017 done:\n{status_stdout}"
    );
    assert!(
        status_stdout.contains("TASK-018")
            && status_stdout.contains("in_progress")
            && status_stdout.contains("Implementando tools MCP y tracking en state.db"),
        "okspec status debe reflejar TASK-018 in_progress con nota:\n{status_stdout}"
    );
    assert!(
        status_stdout.contains("Spec Drift Reports (1)")
            && status_stdout.contains("ADR-001")
            && status_stdout
                .contains("Confirmar trazabilidad de logs MCP exclusivamente en stderr"),
        "okspec status debe reflejar inmediatamente el reporte de spec drift:\n{status_stdout}"
    );

    // Also verify `okspec ui` read-only JSON API reflects both changes immediately (`REQ-010`, `REQ-011`)!
    let app = build_router(WebAppState::new(workspace.path(), Config::default()));

    let status_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/status")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .expect("GET /api/status");
    assert_eq!(status_resp.status(), StatusCode::OK);
    let web_status: StatusResponse = serde_json::from_slice(
        &status_resp.into_body().collect().await.unwrap().to_bytes(),
    )
    .expect("parse StatusResponse");
    assert_eq!(web_status.drift_reports.len(), 1);
    assert_eq!(web_status.drift_reports[0].ref_id, "ADR-001");

    let trace_resp = app
        .oneshot(
            Request::builder()
                .uri("/api/trace")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .expect("GET /api/trace");
    assert_eq!(trace_resp.status(), StatusCode::OK);
    let web_trace: TraceResponse =
        serde_json::from_slice(&trace_resp.into_body().collect().await.unwrap().to_bytes())
            .expect("parse TraceResponse");
    assert_eq!(web_trace.coverage.tasks_done, 1);
    assert_eq!(web_trace.coverage.tasks_in_progress, 1);
    assert_eq!(web_trace.coverage.tasks_todo, 18);
    let node_18 = web_trace
        .nodes
        .iter()
        .find(|n| n.id == "TASK-018")
        .expect("TASK-018 node");
    assert_eq!(node_18.task_status, Some(TaskStatus::InProgress));
}

#[test]
fn mcp_tools_nonexistent_task_id_and_invalid_params_return_structured_jsonrpc_errors_without_closing() {
    let workspace = setup_cloned_sdd_workspace();
    let config_home = tempfile::tempdir().expect("tempdir home");

    let frames = vec![
        json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/call",
            "params": {
                "name": "get_task_context",
                "arguments": { "task_id": "TASK-999" }
            }
        }),
        json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/call",
            "params": {
                "name": "mark_task_status",
                "arguments": { "task_id": "TASK-999", "status": "done" }
            }
        }),
        json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "tools/call",
            "params": {
                "name": "mark_task_status",
                "arguments": { "task_id": "TASK-018", "status": "shipped" }
            }
        }),
        json!({
            "jsonrpc": "2.0",
            "id": 4,
            "method": "tools/call",
            "params": {
                "name": "report_spec_drift",
                "arguments": { "ref_id": "REQ-999", "description": "No existe" }
            }
        }),
        json!({
            "jsonrpc": "2.0",
            "id": 5,
            "method": "tools/call",
            "params": {
                "name": "nonexistent_tool",
                "arguments": {}
            }
        }),
        // Follow-up valid request proves the server stays alive and stdout remains clean JSON-RPC.
        json!({
            "jsonrpc": "2.0",
            "id": 6,
            "method": "tools/call",
            "params": {
                "name": "list_tasks",
                "arguments": { "status": "todo" }
            }
        }),
    ];

    let (responses, _stderr) = run_mcp_session(workspace.path(), config_home.path(), &frames);
    assert_eq!(responses.len(), 6);

    // 1) get_task_context TASK-999 -> INVALID_PARAMS + valid_task_ids list
    assert_eq!(responses[0]["id"], 1);
    assert_eq!(responses[0]["error"]["code"], rpc_code::INVALID_PARAMS);
    assert_eq!(responses[0]["error"]["data"]["task_id"], "TASK-999");
    let valid_ids: Vec<&str> = responses[0]["error"]["data"]["valid_task_ids"]
        .as_array()
        .expect("valid_task_ids array")
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert_eq!(valid_ids.len(), 20);
    assert!(valid_ids.contains(&"TASK-001"));
    assert!(valid_ids.contains(&"TASK-018"));

    // 2) mark_task_status TASK-999 -> INVALID_PARAMS + valid_task_ids list
    assert_eq!(responses[1]["error"]["code"], rpc_code::INVALID_PARAMS);
    assert_eq!(responses[1]["error"]["data"]["task_id"], "TASK-999");
    assert_eq!(
        responses[1]["error"]["data"]["valid_task_ids"]
            .as_array()
            .unwrap()
            .len(),
        20
    );

    // 3) invalid status -> INVALID_PARAMS + valid_statuses
    assert_eq!(responses[2]["error"]["code"], rpc_code::INVALID_PARAMS);
    assert_eq!(
        responses[2]["error"]["data"]["valid_statuses"],
        json!(["todo", "in_progress", "done", "blocked"])
    );

    // 4) nonexistent ref_id -> INVALID_PARAMS + valid_ref_ids
    assert_eq!(responses[3]["error"]["code"], rpc_code::INVALID_PARAMS);
    let valid_refs = responses[3]["error"]["data"]["valid_ref_ids"]
        .as_array()
        .expect("valid_ref_ids");
    assert!(valid_refs.iter().any(|v| v == "REQ-011"));
    assert!(valid_refs.iter().any(|v| v == "ADR-001"));

    // 5) unknown tool -> INVALID_PARAMS + available_tools
    assert_eq!(responses[4]["error"]["code"], rpc_code::INVALID_PARAMS);
    assert_eq!(
        responses[4]["error"]["data"]["available_tools"],
        json!([
            "list_tasks",
            "get_task_context",
            "mark_task_status",
            "report_spec_drift"
        ])
    );

    // 6) Server survived all errors cleanly and answered the follow-up call
    assert!(responses[5].get("error").is_none());
    assert_eq!(responses[5]["result"]["structuredContent"]["total_tasks"], 20);
}
