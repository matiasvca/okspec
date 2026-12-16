//! Offline integration tests for Hybrid Router, Vector KB routing, Cost & Privacy Gate,
//! monthly budget degradation, VRAM tier affinity, and `okspec metrics`
//! (`TASK-014`, `REQ-009`, `NFR-001`, `NFR-003`, `NFR-005`, `ADR-004`).

use chrono::Utc;
use okspec::config::{Config, PrivacyMode, Profile};
use okspec::domain::state_machine::StateMachine;
use okspec::domain::workflow::{GenerateOptions, WorkflowEngine};
use okspec::error::{OkspecError, ProxyError};
use okspec::kb::{
    EmbedderClient, KbKind, KbScope, KbStore, MockEmbedder, extract_promotion_candidates,
    promote_candidates,
};
use okspec::proxy::guard::{CircuitBreakerConfig, FallbackExecutor, ProviderCandidate};
use okspec::proxy::providers::{ChatMessage, ChatRequest, ChatResponse, MockClient, ProviderClient};
use okspec::proxy::router::{
    HybridRouter, ProxyMetricsSummary, RouteInput, RouterPool, RoutingPolicy, TaskKind,
    load_metrics_summary,
};
use okspec::storage::{Phase, ProjectMode, RoutingDecisionRecord, RoutingTier, StateStore};
use std::fs;
use std::process::Command;
use std::time::Duration;
use uuid::Uuid;

fn okspec_bin() -> Command {
    Command::new(env!("CARGO_BIN_EXE_okspec"))
}

fn mock_response(
    provider: &str,
    model: &str,
    content: &str,
    prompt_tokens: u64,
    completion_tokens: u64,
    latency_ms: u64,
) -> ChatResponse {
    ChatResponse {
        content: content.to_string(),
        model: model.to_string(),
        provider: provider.to_string(),
        prompt_tokens,
        completion_tokens,
        latency_ms,
        finish_reason: Some("stop".to_string()),
    }
}

fn valid_g0_markdown(project: &str) -> String {
    format!(
        "---\nid: INT-001\nproject: {project}\nphase: g0_intent\nprofile: full\n\
         mode: greenfield\nstatus: draft\nversion: 1\ncreated_at: 2026-12-14\n---\n\n\
         # G0 — Intent\n\n\
         - **`INT-001`** — Memoria vectorial embebida offline en SQLite con similitud coseno.\n\n\
         ## Out of Scope\n\
         - Sin Docker ni bases vectoriales externas.\n"
    )
}

fn build_mock_router(
    policy: RoutingPolicy,
    fast_mock: MockClient,
    strong_mock: MockClient,
    cloud_mock: MockClient,
) -> HybridRouter {
    let pool = RouterPool::new(
        vec![ProviderCandidate::local(
            ProviderClient::Mock(fast_mock),
            "qwen2.5:3b",
            Some("5m".to_string()),
        )],
        vec![ProviderCandidate::local(
            ProviderClient::Mock(strong_mock),
            "qwen2.5:7b",
            Some("5m".to_string()),
        )],
        vec![ProviderCandidate::byok(
            ProviderClient::Mock(cloud_mock),
            "gemini-2.5-pro",
            1.25,
            10.0,
        )],
    );
    let executor = FallbackExecutor::with_config(
        CircuitBreakerConfig::default(),
        0,
        Duration::ZERO,
    );
    HybridRouter::new(policy, pool, executor)
}

#[tokio::test]
async fn router_and_kb_high_similarity_hit_routes_to_local_fast_and_persists_decision() {
    let kb = KbStore::open_in_memory().expect("open kb :memory:");
    let embedder = EmbedderClient::Mock(MockEmbedder::hashed_bow(256));

    // --- Project A: approve G0 -> G1 -> G2 with ADR-001 and promote ADR-001 into KB ---
    let proj_a_dir = tempfile::tempdir().expect("tempdir A");
    let mut sm_a = StateMachine::init_with_store(
        proj_a_dir.path(),
        StateStore::open_in_memory().expect("db A"),
        "project-a",
        ProjectMode::Greenfield,
        Profile::Full,
        false,
    )
    .expect("init A");

    sm_a.begin_draft(Phase::G0Intent).expect("g0 draft");
    fs::write(
        proj_a_dir.path().join("docs/sdd/00-intent.md"),
        valid_g0_markdown("project-a"),
    )
    .expect("write g0 A");
    let t0 = sm_a.begin_linting(Phase::G0Intent).expect("lint g0 A");
    sm_a.complete_linting(t0, true).expect("complete g0 A");
    let g0_a = sm_a.approve_gate(Phase::G0Intent).expect("approve g0 A");

    sm_a.begin_draft(Phase::G1Spec).expect("g1 draft");
    fs::write(
        proj_a_dir.path().join("docs/sdd/01-spec.md"),
        format!(
            "---\nid: SPEC-001\nproject: project-a\nphase: g1_spec\nstatus: draft\n\
             derived_from:\n  - INT-001\nupstream_hash: {}\n---\n\n\
             ### `REQ-001` — Persistencia SQLite vectorial embebida\n\
             - **Como** desarrollador, **quiero** buscar embeddings f32 en SQLite con coseno en Rust puro, **para** reutilizar ADRs offline.\n\
             - **Dado** un ADR promovido, **Cuando** busco similitud coseno, **Entonces** obtengo un hit alto.\n\n\
             ## Out of Scope\n- Sin Docker.\n",
            g0_a.sha256
        ),
    )
    .expect("write g1 A");
    let t1 = sm_a.begin_linting(Phase::G1Spec).expect("lint g1 A");
    sm_a.complete_linting(t1, true).expect("complete g1 A");
    let g1_a = sm_a.approve_gate(Phase::G1Spec).expect("approve g1 A");

    sm_a.begin_draft(Phase::G2Arch).expect("g2 draft");
    fs::write(
        proj_a_dir.path().join("docs/sdd/02-architecture.md"),
        format!(
            "---\nid: ARCH-001\nproject: project-a\nphase: g2_arch\nstatus: draft\n\
             derived_from:\n  - REQ-001\nupstream_hash: {}\n---\n\n\
             # Arquitectura\n\n```mermaid\nflowchart TD\n    A[CLI] --> B[SQLite]\n```\n",
            g1_a.sha256
        ),
    )
    .expect("write g2 A");
    let adrs_dir = proj_a_dir.path().join("docs/sdd/adrs");
    fs::create_dir_all(&adrs_dir).expect("mkdir adrs");
    let shared_text = "SQLite embebido rusqlite bundled embeddings f32 little-endian BLOB similitud coseno Rust puro";
    fs::write(
        adrs_dir.join("ADR-001-sqlite-vectors.md"),
        format!(
            "---\nid: ADR-001\nproject: project-a\nphase: g2_arch\nstatus: draft\n\
             derived_from:\n  - REQ-001\nupstream_hash: {}\n---\n\n\
             # ADR-001: {shared_text}\n\n## Decisión\n{shared_text}.\n",
            g1_a.sha256
        ),
    )
    .expect("write ADR-001");
    let t2 = sm_a.begin_linting(Phase::G2Arch).expect("lint g2 A");
    sm_a.complete_linting(t2, true).expect("complete g2 A");
    sm_a.approve_gate(Phase::G2Arch).expect("approve g2 A");

    let candidates: Vec<_> = extract_promotion_candidates(&sm_a, Phase::G2Arch)
        .expect("extract ADRs")
        .into_iter()
        .filter(|c| c.kind == KbKind::Adr)
        .collect();
    assert_eq!(candidates.len(), 1);
    promote_candidates(&kb, &sm_a, &embedder, &candidates, KbScope::Global)
        .await
        .expect("promote ADR-001");

    // --- Project B: query KB with matching architectural topic -> kb_top_similarity >= 0.78 ---
    let proj_b_dir = tempfile::tempdir().expect("tempdir B");
    let mut sm_b = StateMachine::init_with_store(
        proj_b_dir.path(),
        StateStore::open_in_memory().expect("db B"),
        "project-b",
        ProjectMode::Greenfield,
        Profile::Full,
        false,
    )
    .expect("init B");

    let rag = WorkflowEngine::query_kb_for_phase(
        &sm_b,
        &kb,
        &embedder,
        Phase::G0Intent,
        Some(shared_text),
        None,
        5,
    )
    .await
    .expect("query KB for project B");
    assert!(
        rag.top_similarity >= 0.78,
        "Se esperaba kb_top_similarity >= 0.78 tras promover ADR similar, obtenido: {:.4}",
        rag.top_similarity
    );

    let fast_mock = MockClient::from_results(
        "ollama",
        vec![Ok(mock_response(
            "ollama",
            "qwen2.5:3b",
            &valid_g0_markdown("project-b"),
            1_100,
            450,
            320,
        ))],
    )
    .with_is_local(true);
    let strong_mock = MockClient::from_results("ollama", vec![]).with_is_local(true);
    let cloud_mock = MockClient::from_results("gemini", vec![]).with_is_local(false);

    let router = build_mock_router(
        RoutingPolicy::default(),
        fast_mock.clone(),
        strong_mock.clone(),
        cloud_mock.clone(),
    );

    let mut opts = GenerateOptions::new(Phase::G0Intent, "qwen2.5:7b");
    opts.apply_rag(&rag);

    let outcome = WorkflowEngine::generate_phase_routed(
        &mut sm_b,
        &router,
        &opts,
        None,
        None,
        |_| false,
    )
    .await
    .expect("routed generation must succeed on LocalFast");

    assert!(outcome.lint_report.is_ok());
    assert_eq!(outcome.routing_tier, Some(RoutingTier::LocalFast));
    assert_eq!(outcome.model, "qwen2.5:3b");
    assert_eq!(outcome.routing_decisions_recorded, 1);
    assert_eq!(fast_mock.recorded_requests().len(), 1);
    assert_eq!(strong_mock.recorded_requests().len(), 0);
    assert_eq!(cloud_mock.recorded_requests().len(), 0);

    // Verify `routing_decisions` row in SQLite
    let decisions = sm_b
        .store()
        .list_routing_decisions(Some(sm_b.run_id()))
        .expect("list routing_decisions");
    assert_eq!(decisions.len(), 1);
    assert_eq!(decisions[0].tier, RoutingTier::LocalFast);
    assert_eq!(decisions[0].model, "qwen2.5:3b");
    assert!(decisions[0].kb_top_similarity >= 0.78);
    assert!((decisions[0].estimated_cost_usd - 0.0).abs() < f64::EPSILON);
    assert!(decisions[0].reason.contains("Vector KB"));
}

#[tokio::test]
async fn router_and_kb_vram_affinity_prevents_thrashing_during_auto_repair() {
    let dir = tempfile::tempdir().expect("tempdir affinity");
    let mut sm = StateMachine::init_with_store(
        dir.path(),
        StateStore::open_in_memory().expect("mem db"),
        "vram-demo",
        ProjectMode::Greenfield,
        Profile::Full,
        false,
    )
    .expect("init");

    // Attempt 0 (DraftGeneration, low KB) -> `LocalStrong` returns broken G0 (missing Out of Scope).
    // Attempt 1 (AutoRepair) -> MUST stay on `LocalStrong` due to VRAM affinity (ADR-004), 0 calls to `3B`!
    let broken_g0 = "---\nid: INT-001\nproject: vram-demo\nphase: g0_intent\nstatus: draft\n---\n\n- **`INT-001`** — Falta Out of Scope.\n";
    let fixed_g0 = valid_g0_markdown("vram-demo");

    let fast_mock = MockClient::from_results("ollama", vec![]).with_is_local(true);
    let strong_mock = MockClient::from_results(
        "ollama",
        vec![
            Ok(mock_response("ollama", "qwen2.5:7b", broken_g0, 900, 200, 810)),
            Ok(mock_response("ollama", "qwen2.5:7b", &fixed_g0, 1_100, 300, 620)),
        ],
    )
    .with_is_local(true);
    let cloud_mock = MockClient::from_results("gemini", vec![]).with_is_local(false);

    let router = build_mock_router(
        RoutingPolicy::default(),
        fast_mock.clone(),
        strong_mock.clone(),
        cloud_mock.clone(),
    );

    let opts = GenerateOptions::new(Phase::G0Intent, "qwen2.5:7b");
    let outcome = WorkflowEngine::generate_phase_routed(&mut sm, &router, &opts, None, None, |_| false)
        .await
        .expect("routed auto-repair must succeed");

    assert!(outcome.lint_report.is_ok());
    assert_eq!(outcome.repair_attempts, 1);
    assert_eq!(outcome.routing_decisions_recorded, 2);
    assert_eq!(outcome.routing_tier, Some(RoutingTier::LocalStrong));
    assert_eq!(fast_mock.recorded_requests().len(), 0);
    assert_eq!(strong_mock.recorded_requests().len(), 2);
    assert_eq!(cloud_mock.recorded_requests().len(), 0);

    let decisions = sm
        .store()
        .list_routing_decisions(Some(sm.run_id()))
        .expect("list decisions");
    assert_eq!(decisions.len(), 2);
    assert_eq!(decisions[0].tier, RoutingTier::LocalStrong);
    assert_eq!(decisions[1].tier, RoutingTier::LocalStrong);
    assert!(decisions[1].reason.contains("VRAM affinity"));
}

#[tokio::test]
async fn router_and_kb_local_only_blocks_byok_100_percent_even_on_context_overflow() {
    let store = StateStore::open_in_memory().expect("mem db");
    let run = store
        .create_run("private-repo", ProjectMode::Brownfield, Profile::Full)
        .expect("create run");

    let fast_mock = MockClient::from_results("ollama", vec![]).with_is_local(true);
    let strong_mock = MockClient::from_results(
        "ollama",
        vec![Ok(mock_response(
            "ollama",
            "qwen2.5:7b",
            "respuesta 100% local",
            9_500,
            1_200,
            1_400,
        ))],
    )
    .with_is_local(true);
    let cloud_mock = MockClient::from_results(
        "gemini",
        vec![Ok(mock_response(
            "gemini",
            "gemini-2.5-pro",
            "NO DEBE EJECUTARSE",
            9_500,
            1_200,
            500,
        ))],
    )
    .with_is_local(false);

    let router = build_mock_router(
        RoutingPolicy {
            privacy_mode: PrivacyMode::LocalOnly,
            local_context_token_limit: 8_000,
            ..RoutingPolicy::default()
        },
        fast_mock,
        strong_mock.clone(),
        cloud_mock.clone(),
    );

    // 1) Automatic routing with 10,500 tokens (> 8,000 limit) under `local_only` -> LocalStrong, 0 BYOK calls!
    let input = RouteInput::new("g2_arch", TaskKind::DraftGeneration, 10_500);
    let req = ChatRequest::new("", vec![ChatMessage::user("arquitectura privada grande")]);

    let result = router
        .execute_and_record(&req, &input, Some(&store), Some(&run.id), |_| true)
        .await
        .expect("local_only must degrade to LocalStrong cleanly");

    assert_eq!(result.decision.tier, RoutingTier::LocalStrong);
    assert_eq!(result.decision.provider, "ollama");
    assert_eq!(result.decision.estimated_cost_usd, 0.0);
    assert!(result.decision.reason.contains("local_only"));
    assert_eq!(strong_mock.recorded_requests().len(), 1);
    assert_eq!(cloud_mock.recorded_requests().len(), 0);

    // 2) Explicit `--provider gemini` under `local_only` -> hard `PrivacyBlocked` error, 0 BYOK calls!
    let mut explicit_cloud = RouteInput::new("g2_arch", TaskKind::DraftGeneration, 2_000);
    explicit_cloud.explicit_provider = Some("gemini".to_string());
    let blocked = router
        .execute_and_record(&req, &explicit_cloud, Some(&store), Some(&run.id), |_| true)
        .await
        .expect_err("explicit BYOK under local_only must be rejected");
    assert!(matches!(
        blocked,
        OkspecError::Proxy(ProxyError::PrivacyBlocked { ref provider, .. }) if provider == "gemini"
    ));
    assert_eq!(cloud_mock.recorded_requests().len(), 0);
}

#[tokio::test]
async fn router_and_kb_ask_before_cloud_and_exhausted_budget_degrade_to_local_strong() {
    let store = StateStore::open_in_memory().expect("mem db");
    let run = store
        .create_run("hybrid-budget", ProjectMode::Brownfield, Profile::Full)
        .expect("create run");

    let fast_mock = MockClient::from_results("ollama", vec![]).with_is_local(true);
    let strong_mock = MockClient::from_results(
        "ollama",
        vec![
            Ok(mock_response("ollama", "qwen2.5:7b", "degraded-user-deny", 9_200, 900, 1_100)),
            Ok(mock_response("ollama", "qwen2.5:7b", "degraded-budget-cap", 9_200, 900, 1_050)),
        ],
    )
    .with_is_local(true);
    let cloud_mock = MockClient::from_results(
        "gemini",
        vec![Ok(mock_response(
            "gemini",
            "gemini-2.5-pro",
            "approved-cloud-response",
            10_000,
            2_000,
            950,
        ))],
    )
    .with_is_local(false);

    let router = build_mock_router(
        RoutingPolicy {
            privacy_mode: PrivacyMode::AskBeforeCloud,
            monthly_budget_usd: 5.00,
            local_context_token_limit: 8_000,
            kb_similarity_threshold: 0.78,
        },
        fast_mock,
        strong_mock.clone(),
        cloud_mock.clone(),
    );

    let req = ChatRequest::new("", vec![ChatMessage::user("contexto grande > 8k")]);
    let big_input = RouteInput::new("g2_arch", TaskKind::DraftGeneration, 10_000);

    // 1) `ask_before_cloud`: user DENIES -> degrades to `LocalStrong` with `fallback_from = Some("gemini")`
    let mut prompts_seen = 0usize;
    let denied = router
        .execute_and_record(&req, &big_input, Some(&store), Some(&run.id), |prompt| {
            prompts_seen += 1;
            assert_eq!(prompt.provider, "gemini");
            assert!(prompt.estimated_cost_usd > 0.0);
            false
        })
        .await
        .expect("deny in ask_before_cloud must degrade to LocalStrong");

    assert_eq!(prompts_seen, 1);
    assert_eq!(denied.proposed_tier, RoutingTier::CloudByok);
    assert_eq!(denied.decision.tier, RoutingTier::LocalStrong);
    assert_eq!(denied.decision.fallback_from.as_deref(), Some("gemini"));
    assert_eq!(denied.decision.estimated_cost_usd, 0.0);
    assert_eq!(cloud_mock.recorded_requests().len(), 0);

    // 2) `ask_before_cloud`: user APPROVES -> executes on `CloudByok` and persists USD cost
    let approved = router
        .execute_and_record(&req, &big_input, Some(&store), Some(&run.id), |_| true)
        .await
        .expect("approve in ask_before_cloud must call gemini");

    assert_eq!(approved.decision.tier, RoutingTier::CloudByok);
    assert_eq!(approved.decision.provider, "gemini");
    // 10k in @ $1.25/1M + 2k out @ $10/1M = $0.0125 + $0.02 = $0.0325
    assert!((approved.decision.estimated_cost_usd - 0.0325).abs() < 1e-9);
    assert_eq!(cloud_mock.recorded_requests().len(), 1);

    // 3) Exhaust monthly budget in `state.db` ($4.96 + $0.0325 = $4.9925 -> remaining $0.0075 < ~$0.033)
    store
        .insert_routing_decision(&RoutingDecisionRecord {
            id: Uuid::new_v4().to_string(),
            run_id: run.id.clone(),
            phase: "g2_arch".to_string(),
            tier: RoutingTier::CloudByok,
            provider: "gemini".to_string(),
            model: "gemini-2.5-pro".to_string(),
            kb_top_similarity: 0.10,
            prompt_tokens: 100_000,
            completion_tokens: 483_500,
            estimated_cost_usd: 4.96,
            latency_ms: 2_000,
            reason: "consumo previo del mes".to_string(),
            fallback_from: None,
            created_at: Utc::now().to_rfc3339(),
        })
        .expect("seed monthly spend");

    // Next cloud escalation MUST block BYOK without even prompting and degrade to `LocalStrong`!
    let mut prompted_after_budget = false;
    let degraded = router
        .execute_and_record(&req, &big_input, Some(&store), Some(&run.id), |_| {
            prompted_after_budget = true;
            true
        })
        .await
        .expect("exhausted monthly budget must degrade automatically to LocalStrong");

    assert!(!prompted_after_budget);
    assert_eq!(degraded.decision.tier, RoutingTier::LocalStrong);
    assert_eq!(degraded.decision.provider, "ollama");
    assert_eq!(degraded.decision.fallback_from.as_deref(), Some("gemini"));
    assert_eq!(degraded.decision.estimated_cost_usd, 0.0);
    assert_eq!(cloud_mock.recorded_requests().len(), 1);
    assert_eq!(strong_mock.recorded_requests().len(), 2);
}

#[test]
fn router_and_kb_okspec_metrics_computes_savings_and_cli_renders_table_and_json() {
    let project_dir = tempfile::tempdir().expect("tempdir metrics");
    let config_home = tempfile::tempdir().expect("tempdir home");

    // Initialize workspace via StateMachine (creates `.okspec/state.db` + `docs/sdd/lock.json`).
    let sm = StateMachine::init(
        project_dir.path(),
        "metrics-demo",
        ProjectMode::Brownfield,
        Profile::Full,
        false,
    )
    .expect("init metrics workspace");

    let now = Utc::now().to_rfc3339();
    let decisions = [
        // 1) LocalFast with high KB hit (>= 0.78)
        RoutingDecisionRecord {
            id: Uuid::new_v4().to_string(),
            run_id: sm.run_id().to_string(),
            phase: "g0_intent".to_string(),
            tier: RoutingTier::LocalFast,
            provider: "ollama".to_string(),
            model: "qwen2.5:3b".to_string(),
            kb_top_similarity: 0.85,
            prompt_tokens: 4_000,
            completion_tokens: 1_000,
            estimated_cost_usd: 0.0,
            latency_ms: 400,
            reason: "hit alto en KB vectorial".to_string(),
            fallback_from: None,
            created_at: now.clone(),
        },
        // 2) LocalFast mechanical repair with KB hit
        RoutingDecisionRecord {
            id: Uuid::new_v4().to_string(),
            run_id: sm.run_id().to_string(),
            phase: "g1_spec".to_string(),
            tier: RoutingTier::LocalFast,
            provider: "ollama".to_string(),
            model: "qwen2.5:3b".to_string(),
            kb_top_similarity: 0.81,
            prompt_tokens: 3_000,
            completion_tokens: 1_000,
            estimated_cost_usd: 0.0,
            latency_ms: 600,
            reason: "hit alto en KB vectorial".to_string(),
            fallback_from: None,
            created_at: now.clone(),
        },
        // 3) LocalStrong default workhorse (low KB)
        RoutingDecisionRecord {
            id: Uuid::new_v4().to_string(),
            run_id: sm.run_id().to_string(),
            phase: "g2_arch".to_string(),
            tier: RoutingTier::LocalStrong,
            provider: "ollama".to_string(),
            model: "qwen2.5:7b".to_string(),
            kb_top_similarity: 0.35,
            prompt_tokens: 6_000,
            completion_tokens: 2_000,
            estimated_cost_usd: 0.0,
            latency_ms: 1_200,
            reason: "política Local-First".to_string(),
            fallback_from: None,
            created_at: now.clone(),
        },
        // 4) CloudByok escalation with fallback
        RoutingDecisionRecord {
            id: Uuid::new_v4().to_string(),
            run_id: sm.run_id().to_string(),
            phase: "g3_plan".to_string(),
            tier: RoutingTier::CloudByok,
            provider: "gemini".to_string(),
            model: "gemini-2.5-pro".to_string(),
            kb_top_similarity: 0.20,
            prompt_tokens: 10_000,
            completion_tokens: 2_000,
            estimated_cost_usd: 0.0325,
            latency_ms: 1_800,
            reason: "contexto > 8000 tokens".to_string(),
            fallback_from: Some("openrouter".to_string()),
            created_at: now,
        },
    ];

    for d in &decisions {
        sm.store()
            .insert_routing_decision(d)
            .expect("insert routing decision");
    }

    // Verify mathematical metrics directly via `load_metrics_summary`
    let cfg = Config::default();
    let summary =
        load_metrics_summary(sm.store(), &cfg, Some(sm.run_id())).expect("load metrics summary");
    assert_eq!(summary.total_calls, 4);
    assert_eq!(summary.local_calls, 3);
    assert_eq!(summary.local_fast_calls, 2);
    assert_eq!(summary.local_strong_calls, 1);
    assert_eq!(summary.cloud_byok_calls, 1);
    assert!((summary.local_percentage - 75.0).abs() < 1e-6);
    assert!((summary.byok_percentage - 25.0).abs() < 1e-6);
    assert_eq!(summary.kb_hit_count, 2);
    assert!((summary.kb_hit_rate_pct - 50.0).abs() < 1e-6);
    assert_eq!(summary.fallback_count, 1);
    assert_eq!(summary.local_fast_avg_latency_ms, Some(500.0));
    assert_eq!(summary.local_strong_avg_latency_ms, Some(1_200.0));
    assert_eq!(summary.cloud_byok_avg_latency_ms, Some(1_800.0));
    // Total tokens = 23,000 in + 6,000 out -> baseline ($3/1M in, $15/1M out) = $0.069 + $0.090 = $0.159
    // Actual BYOK = $0.0325 -> Savings = $0.1265 (~79.56%)
    assert!((summary.baseline_all_cloud_cost_usd - 0.159).abs() < 1e-9);
    assert!((summary.actual_byok_cost_usd - 0.0325).abs() < 1e-9);
    assert!((summary.estimated_savings_usd - 0.1265).abs() < 1e-9);
    assert!(summary.estimated_savings_pct > 79.0 && summary.estimated_savings_pct < 80.0);

    // Drop StateMachine handle before invoking child CLI binary
    drop(sm);

    // 1) `okspec --help` must advertise `metrics`
    let help_out = okspec_bin().arg("--help").output().expect("run --help");
    assert!(help_out.status.success());
    assert!(String::from_utf8_lossy(&help_out.stdout).contains("metrics"));

    // 2) `okspec metrics` human-readable output
    let cli_out = okspec_bin()
        .env("OKSPEC_HOME", config_home.path())
        .args(["-C"])
        .arg(project_dir.path())
        .arg("metrics")
        .output()
        .expect("run okspec metrics");
    assert!(
        cli_out.status.success(),
        "okspec metrics falló: {}",
        String::from_utf8_lossy(&cli_out.stderr)
    );
    let stdout = String::from_utf8_lossy(&cli_out.stdout);
    assert!(stdout.contains("75.0%"));
    assert!(stdout.contains("25.0%"));
    assert!(stdout.contains("50.0%"));
    assert!(stdout.contains("$0.0325"));
    assert!(stdout.contains("$0.1265"));
    assert!(stdout.contains("openrouter"));

    // 3) `okspec metrics --json` parses cleanly back into `ProxyMetricsSummary`
    let json_out = okspec_bin()
        .env("OKSPEC_HOME", config_home.path())
        .args(["-C"])
        .arg(project_dir.path())
        .args(["metrics", "--json"])
        .output()
        .expect("run okspec metrics --json");
    assert!(json_out.status.success());
    let parsed: ProxyMetricsSummary =
        serde_json::from_slice(&json_out.stdout).expect("parse metrics --json");
    assert_eq!(parsed.total_calls, 4);
    assert_eq!(parsed.local_calls, 3);
    assert!((parsed.estimated_savings_usd - 0.1265).abs() < 1e-9);
}
