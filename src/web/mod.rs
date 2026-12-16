//! Embedded local Web Viewer server (`axum`, `127.0.0.1:<port>`) (`REQ-010`, `NFR-002`, `ADR-001`).
//!
//! Strictly binds to `127.0.0.1` (loopback only), serves read-only JSON endpoints under `/api/*`,
//! and never writes to `stdout` (`tracing` logs to `stderr` only).

pub mod api;

pub use api::{
    AdrArtifactItem, ArtifactItem, ArtifactsResponse, GateStatusItem, HashMismatchItem,
    HealthResponse, MetricsQuery, MetricsResponse, StatusResponse, TraceCoverageSummary,
    TraceEdgeItem, TraceNode, TraceResponse, WebAppState,
};

use crate::config::Config;
use crate::error::{OkspecError, Result};
use axum::Router;
use axum::http::header;
use axum::response::Html;
use axum::routing::get;
use std::net::{Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use tokio::net::TcpListener;

/// Loopback bind address enforced for Local-First security (`REQ-010`, `NFR-003`).
pub const DEFAULT_WEB_HOST: &str = "127.0.0.1";
/// Default TCP port for `okspec ui` (`REQ-010`).
pub const DEFAULT_WEB_PORT: u16 = 7777;

const INDEX_HTML: &str = include_str!("assets/index.html");
const STYLES_CSS: &str = include_str!("assets/styles.css");
const APP_JS: &str = include_str!("assets/app.js");
const MERMAID_JS: &str = include_str!("assets/mermaid.min.js");

/// Computes the strict loopback [`SocketAddr`] (`127.0.0.1:<port>`).
pub fn bind_addr(port: u16) -> SocketAddr {
    SocketAddr::from((Ipv4Addr::LOCALHOST, port))
}

async fn serve_index() -> Html<&'static str> {
    Html(INDEX_HTML)
}

async fn serve_styles() -> ([(header::HeaderName, &'static str); 1], &'static str) {
    ([(header::CONTENT_TYPE, "text/css; charset=utf-8")], STYLES_CSS)
}

async fn serve_app_js() -> ([(header::HeaderName, &'static str); 1], &'static str) {
    (
        [(header::CONTENT_TYPE, "application/javascript; charset=utf-8")],
        APP_JS,
    )
}

async fn serve_mermaid_js() -> ([(header::HeaderName, &'static str); 2], &'static str) {
    (
        [
            (header::CONTENT_TYPE, "application/javascript; charset=utf-8"),
            (header::CACHE_CONTROL, "public, max-age=86400"),
        ],
        MERMAID_JS,
    )
}

/// Builds the embedded `axum::Router` serving both the offline UI (`include_str!`) and `/api/*`.
pub fn build_router(state: WebAppState) -> Router {
    Router::new()
        .route("/", get(serve_index))
        .route("/assets/styles.css", get(serve_styles))
        .route("/assets/app.js", get(serve_app_js))
        .route("/assets/mermaid.min.js", get(serve_mermaid_js))
        .route("/api/health", get(api::get_health))
        .route("/api/status", get(api::get_status))
        .route("/api/artifacts", get(api::get_artifacts))
        .route("/api/trace", get(api::get_trace))
        .route("/api/metrics", get(api::get_metrics))
        .with_state(state)
}

/// Starts the embedded `axum` server on `127.0.0.1:<port>` until `Ctrl-C`.
pub async fn serve(project_root: PathBuf, config: Config, port: u16) -> Result<()> {
    let addr = bind_addr(port);
    let listener = TcpListener::bind(addr)
        .await
        .map_err(|source| OkspecError::Io { path: None, source })?;
    let app = build_router(WebAppState::new(project_root, config));

    tracing::info!(%addr, "Embedded okspec web server listening on loopback");

    axum::serve(listener, app)
        .with_graceful_shutdown(async {
            let _ = tokio::signal::ctrl_c().await;
        })
        .await
        .map_err(|source| OkspecError::Io { path: None, source })?;

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::state_machine::StateMachine;
    use crate::storage::{
        GateStatus, Phase, RoutingDecisionRecord, RoutingTier, TaskStatus,
    };
    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use chrono::Utc;
    use http_body_util::BodyExt;
    use std::fs;
    use std::path::Path;
    use tower::ServiceExt;
    use uuid::Uuid;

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

    async fn get_json<T: serde::de::DeserializeOwned>(
        app: &Router,
        uri: &str,
    ) -> (StatusCode, T) {
        let req = Request::builder()
            .method("GET")
            .uri(uri)
            .body(Body::empty())
            .expect("build request");
        let resp = app.clone().oneshot(req).await.expect("oneshot request");
        let status = resp.status();
        let bytes = resp
            .into_body()
            .collect()
            .await
            .expect("collect body")
            .to_bytes();
        let parsed: T = serde_json::from_slice(&bytes).unwrap_or_else(|err| {
            panic!(
                "JSON inválido desde {uri} (status {status}): {err}\nbody: {}",
                String::from_utf8_lossy(&bytes)
            )
        });
        (status, parsed)
    }

    fn setup_dogfooding_workspace() -> tempfile::TempDir {
        let repo_root = Path::new(env!("CARGO_MANIFEST_DIR"));
        let temp = tempfile::tempdir().expect("tempdir");
        copy_dir_recursive(&repo_root.join("docs/sdd"), &temp.path().join("docs/sdd"));

        // Hydrate `.okspec/state.db` and seed task progress, drift report, and routing decisions.
        let sm = StateMachine::open(temp.path()).expect("open cloned workspace");
        let run_id = sm.run_id().to_string();

        sm.store()
            .upsert_task_progress(&run_id, "TASK-001", TaskStatus::Done, Some("Scaffolding listo"))
            .expect("mark TASK-001 done");
        sm.store()
            .upsert_task_progress(&run_id, "TASK-015", TaskStatus::InProgress, Some("axum API"))
            .expect("mark TASK-015 in_progress");
        sm.store()
            .insert_drift_report(&run_id, "ADR-001", "Verificar logs solo en stderr")
            .expect("insert drift report");

        let now = Utc::now().to_rfc3339();
        sm.store()
            .insert_routing_decision(&RoutingDecisionRecord {
                id: Uuid::new_v4().to_string(),
                run_id: run_id.clone(),
                phase: "g1_spec".to_string(),
                tier: RoutingTier::LocalFast,
                provider: "ollama".to_string(),
                model: "qwen2.5:3b".to_string(),
                kb_top_similarity: 0.84,
                prompt_tokens: 3_000,
                completion_tokens: 1_000,
                estimated_cost_usd: 0.0,
                latency_ms: 420,
                reason: "hit alto KB".to_string(),
                fallback_from: None,
                created_at: now.clone(),
            })
            .expect("insert local_fast decision");
        sm.store()
            .insert_routing_decision(&RoutingDecisionRecord {
                id: Uuid::new_v4().to_string(),
                run_id,
                phase: "g2_arch".to_string(),
                tier: RoutingTier::CloudByok,
                provider: "gemini".to_string(),
                model: "gemini-2.5-pro".to_string(),
                kb_top_similarity: 0.21,
                prompt_tokens: 10_000,
                completion_tokens: 2_000,
                estimated_cost_usd: 0.0325,
                latency_ms: 1_500,
                reason: "contexto > 8000 tokens".to_string(),
                fallback_from: None,
                created_at: now,
            })
            .expect("insert cloud decision");

        temp
    }

    #[test]
    fn web_bind_addr_strictly_uses_loopback_127_0_0_1() {
        let addr = bind_addr(DEFAULT_WEB_PORT);
        assert_eq!(addr.to_string(), "127.0.0.1:7777");
        assert!(addr.ip().is_loopback());
    }

    #[tokio::test]
    async fn web_serves_embedded_offline_frontend_and_mermaid_bundle() {
        let temp = setup_dogfooding_workspace();
        let app = build_router(WebAppState::new(temp.path(), Config::default()));

        for (uri, expected_ct, expected_snippet) in [
            ("/", "text/html", "/assets/mermaid.min.js"),
            ("/assets/styles.css", "text/css", ".mermaid-card"),
            ("/assets/app.js", "application/javascript", "hydrateMermaidBlocks"),
            ("/assets/mermaid.min.js", "application/javascript", "mermaid"),
        ] {
            let req = Request::builder()
                .method("GET")
                .uri(uri)
                .body(Body::empty())
                .expect("build asset req");
            let resp = app.clone().oneshot(req).await.expect("oneshot asset");
            assert_eq!(resp.status(), StatusCode::OK, "asset {uri} debe responder 200");
            let ct = resp
                .headers()
                .get(header::CONTENT_TYPE)
                .and_then(|v| v.to_str().ok())
                .unwrap_or("");
            assert!(
                ct.contains(expected_ct),
                "Content-Type inesperado en {uri}: '{ct}' (esperado '{expected_ct}')"
            );
            let body = resp
                .into_body()
                .collect()
                .await
                .expect("collect asset body")
                .to_bytes();
            let text = String::from_utf8_lossy(&body);
            assert!(
                text.contains(expected_snippet),
                "Asset {uri} no contiene '{expected_snippet}'"
            );
            if uri == "/" {
                // Local-First guarantee: zero external CDN links in index.html
                assert!(!text.contains("https://"), "index.html no debe cargar CDNs externos");
                assert!(!text.contains("http://"), "index.html no debe cargar URLs externas");
            }
            if uri == "/assets/mermaid.min.js" {
                assert!(
                    body.len() > 1_000_000,
                    "mermaid.min.js debe ser el bundle completo offline"
                );
            }
        }
    }

    #[tokio::test]
    async fn web_api_endpoints_serve_status_artifacts_trace_and_metrics_via_oneshot() {
        let temp = setup_dogfooding_workspace();
        let app = build_router(WebAppState::new(temp.path(), Config::default()));

        // 1) GET /api/health
        let (st_health, health): (StatusCode, HealthResponse) = get_json(&app, "/api/health").await;
        assert_eq!(st_health, StatusCode::OK);
        assert_eq!(health.status, "ok");

        // 2) GET /api/status
        let (st_status, status): (StatusCode, StatusResponse) = get_json(&app, "/api/status").await;
        assert_eq!(st_status, StatusCode::OK);
        assert_eq!(status.project, "okspec");
        assert_eq!(status.gates.len(), 4);
        assert!(!status.has_stale);
        assert!(status.gates.iter().all(|g| g.status == GateStatus::Approved));
        assert!(status.gates.iter().all(|g| g.approved_hash.is_some()));
        assert_eq!(status.drift_reports.len(), 1);
        assert_eq!(status.drift_reports[0].ref_id, "ADR-001");

        // 3) GET /api/artifacts — includes all 4 gates + 4 ADRs + 4 Mermaid diagrams in G2!
        let (st_art, artifacts): (StatusCode, ArtifactsResponse) =
            get_json(&app, "/api/artifacts").await;
        assert_eq!(st_art, StatusCode::OK);
        assert_eq!(artifacts.project, "okspec");
        assert_eq!(artifacts.gates.len(), 4);
        assert_eq!(artifacts.adrs.len(), 4);

        let g2 = artifacts
            .gates
            .iter()
            .find(|g| g.phase == Phase::G2Arch)
            .expect("g2 artifact present");
        assert_eq!(
            g2.mermaid_blocks.len(),
            4,
            "02-architecture.md debe exponer sus 4 diagramas Mermaid embebidos"
        );
        assert!(artifacts.adrs.iter().any(|a| a.id == "ADR-001"));
        assert!(artifacts.adrs.iter().any(|a| a.id == "ADR-004"));

        // 4) GET /api/trace — full INT -> REQ -> ADR -> TASK graph + task_progress
        let (st_trace, trace): (StatusCode, TraceResponse) = get_json(&app, "/api/trace").await;
        assert_eq!(st_trace, StatusCode::OK);
        assert_eq!(trace.coverage.total_intents, 4);
        assert_eq!(trace.coverage.total_reqs, 11);
        assert_eq!(trace.coverage.covered_reqs, 11);
        assert_eq!(trace.coverage.total_adrs, 4);
        assert_eq!(trace.coverage.total_tasks, 20);
        assert_eq!(trace.coverage.tasks_done, 1);
        assert_eq!(trace.coverage.tasks_in_progress, 1);
        assert_eq!(trace.coverage.tasks_todo, 18);
        assert!(trace.edges.iter().any(|e| e.link_type == "derives"));
        assert!(trace.edges.iter().any(|e| e.link_type == "satisfies"));
        assert!(trace.edges.iter().any(|e| e.link_type == "implements"));
        assert!(trace.edges.iter().any(|e| e.link_type == "depends_on"));

        let task_15 = trace
            .nodes
            .iter()
            .find(|n| n.id == "TASK-015")
            .expect("TASK-015 node present");
        assert_eq!(task_15.task_status, Some(TaskStatus::InProgress));
        assert_eq!(task_15.task_note.as_deref(), Some("axum API"));
        assert!(!task_15.stale);

        // 5) GET /api/metrics — summarizes `routing_decisions` accurately
        let (st_metrics, metrics): (StatusCode, MetricsResponse) =
            get_json(&app, "/api/metrics").await;
        assert_eq!(st_metrics, StatusCode::OK);
        assert_eq!(metrics.project, "okspec");
        assert_eq!(metrics.decisions.len(), 2);
        assert_eq!(metrics.summary.total_calls, 2);
        assert_eq!(metrics.summary.local_calls, 1);
        assert_eq!(metrics.summary.cloud_byok_calls, 1);
        assert!((metrics.summary.local_percentage - 50.0).abs() < 1e-6);
        assert!((metrics.summary.kb_hit_rate_pct - 50.0).abs() < 1e-6);
        assert!((metrics.summary.actual_byok_cost_usd - 0.0325).abs() < 1e-9);
        assert!(metrics.summary.estimated_savings_usd > 0.0);
    }

    #[tokio::test]
    async fn web_api_detects_live_stale_propagation_and_returns_404_when_uninitialized() {
        // 1) Uninitialized directory returns 404 JSON error
        let empty = tempfile::tempdir().expect("empty dir");
        let empty_app = build_router(WebAppState::new(empty.path(), Config::default()));
        let (st_404, err_body): (StatusCode, api::ErrorBody) =
            get_json(&empty_app, "/api/status").await;
        assert_eq!(st_404, StatusCode::NOT_FOUND);
        assert!(err_body.error.contains("okspec init"));

        // 2) Tampering with 00-intent.md causes /api/status and /api/trace to immediately flag Stale
        let temp = setup_dogfooding_workspace();
        let g0_path = temp.path().join("docs/sdd/00-intent.md");
        let mut content = fs::read_to_string(&g0_path).expect("read g0");
        content.push_str("\n<!-- manual edit to trigger SHA-256 stale -->\n");
        fs::write(&g0_path, content).expect("tamper g0");

        let app = build_router(WebAppState::new(temp.path(), Config::default()));

        let (st_status, status): (StatusCode, StatusResponse) = get_json(&app, "/api/status").await;
        assert_eq!(st_status, StatusCode::OK);
        assert!(status.has_stale);
        assert_eq!(
            status.stale_phases,
            vec![Phase::G1Spec, Phase::G2Arch, Phase::G3Plan]
        );
        assert!(!status.sync_mismatches.is_empty());

        let (st_trace, trace): (StatusCode, TraceResponse) = get_json(&app, "/api/trace").await;
        assert_eq!(st_trace, StatusCode::OK);
        let req1 = trace
            .nodes
            .iter()
            .find(|n| n.id == "REQ-001")
            .expect("REQ-001");
        assert!(req1.stale, "REQ-001 debe marcarse como stale tras editar G0");
        let task1 = trace
            .nodes
            .iter()
            .find(|n| n.id == "TASK-001")
            .expect("TASK-001");
        assert!(task1.stale, "TASK-001 debe marcarse como stale tras editar G0");
    }
}
