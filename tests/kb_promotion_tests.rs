//! Integration tests for Knowledge Promotion & RAG Top-K injection (`TASK-012`, `REQ-008`, `ADR-003`).

use okspec::config::Profile;
use okspec::domain::state_machine::StateMachine;
use okspec::domain::workflow::{GenerateOptions, WorkflowEngine};
use okspec::error::{OkspecError, StateError};
use okspec::kb::{
    EmbedderClient, KbKind, KbScope, KbStore, MockEmbedder, PromotionCandidate,
    extract_promotion_candidates, promote_candidates,
};
use okspec::proxy::providers::{MockClient, ProviderClient};
use okspec::storage::{Phase, ProjectMode, StateStore};
use std::fs;
use std::path::Path;

fn write_and_approve_g0_and_g1(sm: &mut StateMachine) {
    let root = sm.project_root().to_path_buf();

    sm.begin_draft(Phase::G0Intent).expect("g0 draft");
    fs::write(
        root.join("docs/sdd/00-intent.md"),
        "---\nid: INT-001\nproject: project-a\nphase: g0_intent\nstatus: draft\n---\n\n\
         - **`INT-001`** — Memoria vectorial embebida offline en SQLite.\n\n\
         ## Out of Scope\n- Sin Docker.\n",
    )
    .expect("write g0");
    let t0 = sm.begin_linting(Phase::G0Intent).expect("lint g0");
    sm.complete_linting(t0, true).expect("complete g0");
    let g0 = sm.approve_gate(Phase::G0Intent).expect("approve g0");

    sm.begin_draft(Phase::G1Spec).expect("g1 draft");
    fs::write(
        root.join("docs/sdd/01-spec.md"),
        format!(
            "---\nid: SPEC-001\nproject: project-a\nphase: g1_spec\nstatus: draft\n\
             derived_from:\n  - INT-001\nupstream_hash: {}\n---\n\n\
             ### `REQ-001` — Base vectorial SQLite embebida\n\
             - **Como** desarrollador, **quiero** guardar embeddings f32 en SQLite, **para** consultar patrones offline.\n\
             - **Dado** una KB local, **Cuando** busco similitud coseno, **Entonces** obtengo Top-K.\n\n\
             ## Out of Scope\n- Sin servidores externos.\n",
            g0.sha256
        ),
    )
    .expect("write g1");
    let t1 = sm.begin_linting(Phase::G1Spec).expect("lint g1");
    sm.complete_linting(t1, true).expect("complete g1");
    sm.approve_gate(Phase::G1Spec).expect("approve g1");
}

fn write_g2_and_adr_draft(root: &Path, g1_hash: &str) {
    fs::write(
        root.join("docs/sdd/02-architecture.md"),
        format!(
            "---\nid: ARCH-001\nproject: project-a\nphase: g2_arch\nstatus: draft\n\
             derived_from:\n  - REQ-001\nupstream_hash: {g1_hash}\n---\n\n\
             # Arquitectura SQLite Vectorial\n\n\
             ```mermaid\nflowchart TD\n    A[CLI] --> B[SQLite]\n```\n"
        ),
    )
    .expect("write g2");

    let adrs_dir = root.join("docs/sdd/adrs");
    fs::create_dir_all(&adrs_dir).expect("mkdir adrs");
    fs::write(
        adrs_dir.join("ADR-001-sqlite-vectors.md"),
        format!(
            "---\nid: ADR-001\nproject: project-a\nphase: g2_arch\nstatus: draft\n\
             derived_from:\n  - REQ-001\nupstream_hash: {g1_hash}\n---\n\n\
             # ADR-001: SQLite Embebido con Similitud Coseno en Rust Puro\n\n\
             ## Decisión\n\
             Persistir embeddings f32 little-endian como BLOB en rusqlite bundled y calcular \
             similitud coseno en Rust puro sin Docker ni extensiones DLL nativas.\n"
        ),
    )
    .expect("write ADR draft");
}

#[tokio::test]
async fn kb_promotion_never_indexes_unapproved_adr_and_elevates_similarity_for_second_project() {
    let kb = KbStore::open_in_memory().expect("open kb :memory:");
    let embedder = EmbedderClient::Mock(MockEmbedder::hashed_bow(256));

    // --- Project A: G0 & G1 approved, G2 + ADR-001 still UNAPPROVED ---
    let proj_a_dir = tempfile::tempdir().expect("tempdir project-a");
    let mut sm_a = StateMachine::init_with_store(
        proj_a_dir.path(),
        StateStore::open_in_memory().expect("mem db A"),
        "project-a",
        ProjectMode::Greenfield,
        Profile::Full,
        false,
    )
    .expect("init A");

    write_and_approve_g0_and_g1(&mut sm_a);
    let g1_hash = sm_a
        .gate(Phase::G1Spec)
        .expect("g1")
        .approved_hash
        .expect("g1 hash");

    sm_a.begin_draft(Phase::G2Arch).expect("g2 draft");
    write_g2_and_adr_draft(proj_a_dir.path(), &g1_hash);

    // 1) Guardrail: while G2 is Draft (unapproved), extraction MUST fail and kb.db stays empty.
    let err_draft = extract_promotion_candidates(&sm_a, Phase::G2Arch)
        .expect_err("ADR en Draft jamás debe poder extraerse para promoción");
    assert!(matches!(
        err_draft,
        OkspecError::State(StateError::InvalidTransition { .. })
    ));
    assert_eq!(kb.count().expect("kb count"), 0);

    // 2) Even in ReadyForGate (before `approve`), forged direct promotion MUST be rejected!
    let t2 = sm_a.begin_linting(Phase::G2Arch).expect("lint g2");
    sm_a.complete_linting(t2, true).expect("ready g2");

    let forged = PromotionCandidate {
        source_path: proj_a_dir
            .path()
            .join("docs/sdd/adrs/ADR-001-sqlite-vectors.md"),
        phase: Phase::G2Arch,
        kind: KbKind::Adr,
        title: "ADR no aprobado".to_string(),
        content: "Contenido borrador".to_string(),
        tags: vec!["adr".to_string()],
        source_project: "project-a".to_string(),
    };
    let err_forged = promote_candidates(&kb, &sm_a, &embedder, &[forged], KbScope::Global)
        .await
        .expect_err("promote_candidates debe rechazar borradores no aprobados");
    assert!(matches!(
        err_forged,
        OkspecError::State(StateError::InvalidTransition { .. })
    ));
    assert_eq!(kb.count().expect("kb count still 0"), 0);

    // 3) Now approve G2 (stamping status: approved on 02-architecture.md and ADR-001) and promote ADR-001.
    sm_a.approve_gate(Phase::G2Arch).expect("approve g2");

    let candidates =
        extract_promotion_candidates(&sm_a, Phase::G2Arch).expect("extract approved candidates");
    let adr_candidates: Vec<_> = candidates
        .into_iter()
        .filter(|c| c.kind == KbKind::Adr)
        .collect();
    assert_eq!(adr_candidates.len(), 1);
    assert!(adr_candidates[0].title.contains("ADR-001"));

    let promoted = promote_candidates(&kb, &sm_a, &embedder, &adr_candidates, KbScope::Global)
        .await
        .expect("promote approved ADR-001");
    assert_eq!(promoted.len(), 1);
    assert_eq!(kb.count().expect("kb count = 1"), 1);

    // --- Project B: brand-new project with a similar SQLite vector problem ---
    let proj_b_dir = tempfile::tempdir().expect("tempdir project-b");
    let mut sm_b = StateMachine::init_with_store(
        proj_b_dir.path(),
        StateStore::open_in_memory().expect("mem db B"),
        "project-b",
        ProjectMode::Greenfield,
        Profile::Full,
        false,
    )
    .expect("init B");

    let idea_b = "SQLite Embebido con Similitud Coseno en Rust Puro: persistir embeddings f32 \
                  little-endian como BLOB en rusqlite bundled y calcular similitud coseno en Rust puro \
                  sin Docker ni extensiones DLL nativas";

    let rag = WorkflowEngine::query_kb_for_phase(
        &sm_b,
        &kb,
        &embedder,
        Phase::G0Intent,
        Some(idea_b),
        None,
        5,
    )
    .await
    .expect("RAG query in project B");

    assert_eq!(rag.matches.len(), 1);
    assert_eq!(rag.matches[0].entry.source_project, "project-a");
    assert!(
        rag.top_similarity >= 0.78,
        "Se esperaba kb_top_similarity >= 0.78 para un ADR similar promovido, se obtuvo {:.3}",
        rag.top_similarity
    );
    let ctx_md = rag
        .formatted_context
        .as_deref()
        .expect("debe formatear contexto RAG");
    assert!(ctx_md.contains("ADR-001"));
    assert!(ctx_md.contains("project-a"));

    // 4) Inject RAG into `WorkflowEngine::generate_phase` and verify prompt & outcome telemetry.
    let valid_g0_b = "---\nid: INT-001\nproject: project-b\nphase: g0_intent\nstatus: draft\n---\n\n\
                      - **`INT-001`** — Reutilizar SQLite embebido con vectores en Rust puro.\n\n\
                      ## Out of Scope\n- Sin Docker.\n";
    let mock_llm = MockClient::single_ok(valid_g0_b);
    let mut opts = GenerateOptions::new(Phase::G0Intent, "qwen2.5:3b");
    opts.apply_rag(&rag);

    let outcome =
        WorkflowEngine::generate_phase(&mut sm_b, &ProviderClient::Mock(mock_llm.clone()), &opts)
            .await
            .expect("generate G0 in project B with RAG");

    assert!(outcome.lint_report.is_ok());
    assert_eq!(outcome.kb_hits_used, 1);
    assert!((outcome.kb_top_similarity - rag.top_similarity).abs() < 1e-6);

    let sent_user_prompt = &mock_llm.recorded_requests()[0].messages[1].content;
    assert!(sent_user_prompt.contains("Reusable Knowledge from Personal KB"));
    assert!(sent_user_prompt.contains("ADR-001"));
}

#[tokio::test]
async fn kb_promotion_supports_approved_g1_spec_patterns_and_empty_kb_short_circuit() {
    let kb = KbStore::open_in_memory().expect("open kb");
    let embedder = EmbedderClient::Mock(MockEmbedder::hashed_bow(128));

    let temp = tempfile::tempdir().expect("tempdir");
    let mut sm = StateMachine::init_with_store(
        temp.path(),
        StateStore::open_in_memory().expect("mem db"),
        "project-a",
        ProjectMode::Greenfield,
        Profile::Full,
        false,
    )
    .expect("init");

    // Empty KB returns top_similarity = 0.0 and None context cleanly.
    let empty_rag = WorkflowEngine::query_kb_for_phase(
        &sm,
        &kb,
        &embedder,
        Phase::G0Intent,
        Some("nueva idea"),
        None,
        5,
    )
    .await
    .expect("empty RAG query");
    assert_eq!(empty_rag.top_similarity, 0.0);
    assert!(empty_rag.formatted_context.is_none());
    assert!(empty_rag.matches.is_empty());

    // Approve G0 & G1 -> promote REQ-001 spec pattern cleanly.
    write_and_approve_g0_and_g1(&mut sm);
    let g1_candidates = extract_promotion_candidates(&sm, Phase::G1Spec).expect("g1 candidates");
    assert_eq!(g1_candidates.len(), 1);
    assert_eq!(g1_candidates[0].kind, KbKind::SpecPattern);

    let promoted = promote_candidates(&kb, &sm, &embedder, &g1_candidates, KbScope::Global)
        .await
        .expect("promote G1 spec pattern");
    assert_eq!(promoted.len(), 1);
    assert_eq!(kb.count().expect("count"), 1);
}
