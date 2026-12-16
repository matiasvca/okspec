---
id: PLAN-001
project: okspec
phase: g3_plan
profile: full
mode: greenfield
status: approved
derived_from:
  - ARCH-001
  - ADR-001
  - ADR-002
  - ADR-003
  - ADR-004
upstream_hash: 8f9031599992f37297db6492694a224aab6f58741c6c3ec6abc18fbe705e6243
version: 1
created_at: 2026-12-13
approved_at: 2026-12-13
---

# G3 — Plan de Ejecución y Backlog de Tareas: `okspec`

Este plan descompone la arquitectura aprobada en `docs/sdd/02-architecture.md` (`ARCH-001` + `ADR-001`..`ADR-004`) y todos los requisitos de `docs/sdd/01-spec.md` (`REQ-001`..`REQ-011`, `NFR-001`..`NFR-005`) en **20 tareas atómicas y verificables** organizadas en **4 Milestones incrementales**.

---

## 1. Grafo de Dependencias por Milestone

```mermaid
flowchart LR
    subgraph M1["Milestone 1: MVP SDD CLI"]
        T1["TASK-001 Scaffolding"] --> T2["TASK-002 SQLite"]
        T1 --> T3["TASK-003 Artifacts/SHA256"]
        T2 --> T4["TASK-004 State Machine"]
        T3 --> T4
        T1 --> T5["TASK-005 Repo Scanner"]
        T3 --> T6["TASK-006 Spec Linter"]
        T1 --> T7["TASK-007 Ollama + OpenAI"]
        T4 --> T8["TASK-008 Prompts + Repair"]
        T6 --> T8
        T7 --> T8
        T3 --> T9["TASK-009 Export Handoff"]
        T4 --> T10["TASK-010 CLI M1"]
        T5 --> T10
        T8 --> T10
        T9 --> T10
    end

    subgraph M2["Milestone 2: Proxy + Vector KB"]
        T2 --> T11["TASK-011 Vector KB"]
        T7 --> T11
        T10 --> T12["TASK-012 KB Promotion"]
        T11 --> T12
        T7 --> T13["TASK-013 Gemini/Anthropic + CB"]
        T11 --> T14["TASK-014 Hybrid Router + Metrics"]
        T13 --> T14
    end

    subgraph M3["Milestone 3: Web UI axum"]
        T14 --> T15["TASK-015 axum API"]
        T15 --> T16["TASK-016 Mermaid + Graph UI"]
    end

    subgraph M4["Milestone 4: MCP + Portafolio"]
        T10 --> T17["TASK-017 MCP Resources"]
        T17 --> T18["TASK-018 MCP Tools + Tracking"]
        T16 --> T19["TASK-019 Local E2E 6GB"]
        T18 --> T19
        T19 --> T20["TASK-020 README + Benchmark"]
    end
```

---

## 2. Milestone 1 — MVP Funcional de Pre-código SDD (`TASK-001`..`TASK-010`)

### `TASK-001` — Scaffolding del Crate, Configuración y Errores de Dominio
- **Milestone:** `M1` | **Depende de:** Ninguna
- **Cubre:** `REQ-001`, `REQ-007`, `NFR-002`, `NFR-003` | **ADRs:** `ADR-001`, `ADR-002`
- **Archivos:** `Cargo.toml`, `src/lib.rs`, `src/main.rs`, `src/error.rs`, `src/config.rs`, `config.example.toml`
- **Alcance:** Crear el paquete `okspec` con las dependencias curadas (`clap`, `tokio`, `reqwest` con `rustls-tls`, `serde`, `serde_json`, `serde_yaml`, `toml`, `rusqlite` `bundled`, `sha2`, `ignore`, `inquire`, `thiserror`, `anyhow`, `tracing`, `chrono`, `uuid`). Implementar carga de `~/.okspec/config.toml` y resolución segura de variables de entorno `api_key_env` sin imprimir secretos.
- **Verificación (Done):** `cargo test config` pasa offline (validando parsing de `config.example.toml` y ocultamiento de secretos en `Debug`) y `cargo build` compila limpio en Windows MSVC.

### `TASK-002` — Capa de Persistencia SQLite Embebida (`state.db`)
- **Milestone:** `M1` | **Depende de:** `TASK-001`
- **Cubre:** `REQ-002`, `NFR-002`, `NFR-005` | **ADRs:** `ADR-003`
- **Archivos:** `src/storage/mod.rs`, `src/storage/sqlite.rs`
- **Alcance:** Implementar apertura de `.okspec/state.db` (y `:memory:` para tests), migraciones embebidas con las tablas `runs`, `gates`, `artifacts`, `trace_links`, `routing_decisions`, `task_progress` y `drift_reports`, y operaciones CRUD base para `runs` y `gates`.
- **Verificación (Done):** `cargo test storage` crea el esquema completo en `:memory:` y valida inserción/consulta idempotente de migraciones.

### `TASK-003` — Modelo de Artefactos, Frontmatter YAML, SHA-256 y `lock.json`
- **Milestone:** `M1` | **Depende de:** `TASK-001`
- **Cubre:** `REQ-002`, `REQ-005` | **ADRs:** `ADR-001`
- **Archivos:** `src/domain/mod.rs`, `src/domain/artifact.rs`
- **Alcance:** Definir estructuras tipadas para frontmatter YAML, extracción de IDs (`INT-NNN`, `REQ-NNN`, `NFR-NNN`, `ADR-NNN`, `TASK-NNN`), cálculo determinista de hash `SHA-256` en hexadecimal minúscula y lectura/escritura de `docs/sdd/lock.json` compatible con el lockfile ya generado en dogfooding.
- **Verificación (Done):** `cargo test artifact` parsea los propios archivos reales de `docs/sdd/` del repositorio `okspec` y reproduce exactamente sus hashes `SHA-256`.

### `TASK-004` — Máquina de Estados HITL, Perfiles `--full`/`--lite` y Propagación `Stale`
- **Milestone:** `M1` | **Depende de:** `TASK-002`, `TASK-003`
- **Cubre:** `REQ-001`, `REQ-002`, `NFR-005` | **ADRs:** `ADR-001`
- **Archivos:** `src/domain/state_machine.rs`, `tests/state_machine_tests.rs`
- **Alcance:** Implementar transiciones estrictas (`Pending → Draft → Linting → ReadyForGate → Approved → Stale`), perfiles `Full` (`G0..G3`) y `Lite` (`G1, G3`), bloqueo de avance sin aprobación previa, detección automática de ediciones manuales vía `SHA-256` e invalidación `Stale` en cascada para gates downstream.
- **Verificación (Done):** `cargo test state_machine` cubre: bloqueo de fase sin gate previo aprobado, aprobación con sellado `SHA-256`, propagación `Stale` al editar `G0`/`G1` y flujo `--lite`.

### `TASK-005` — Escáner Determinista Greenfield / Brownfield
- **Milestone:** `M1` | **Depende de:** `TASK-001`
- **Cubre:** `REQ-001`, `REQ-004`, `NFR-004` | **ADRs:** `ADR-001`
- **Archivos:** `src/scanner/mod.rs`, `src/scanner/detectors.rs`
- **Alcance:** Detectar automáticamente `greenfield` vs. `brownfield`, recorrer el directorio usando `ignore` (respetando `.gitignore`), extraer stack desde `Cargo.toml`, `package.json`, `pyproject.toml`, `go.mod`, `pom.xml`, leer `README.md` y ADRs existentes, y truncar deterministamente el resumen al límite de `2,500` tokens estimados.
- **Verificación (Done):** `cargo test scanner` valida carpeta vacía (`greenfield`), repositorio fixture con `.gitignore`/`target/` (`brownfield`), extracción de manifiestos y truncado dentro del presupuesto de tokens en `< 500 ms`.

### `TASK-006` — Spec Linter Determinista (`LINT-001`..`LINT-007`)
- **Milestone:** `M1` | **Depende de:** `TASK-003`
- **Cubre:** `REQ-005`, `NFR-004`, `NFR-005` | **ADRs:** `ADR-001`
- **Archivos:** `src/linter/mod.rs`, `src/linter/frontmatter.rs`, `src/linter/traceability.rs`, `src/linter/mermaid.rs`, `tests/linter_tests.rs`
- **Alcance:** Implementar las 7 reglas deterministas (`LINT-001` frontmatter YAML, `LINT-002` unicidad/formato IDs, `LINT-003` patrón **Connextra** `Como/Quiero/Para` o `As a/I want/So that` en cada `REQ`, `LINT-004` criterios `Dado/Cuando/Entonces`, `LINT-005` sección `Out of Scope`, `LINT-006` grafo referencial sin huérfanos y `LINT-007` bloques Mermaid balanceados y válidos).
- **Verificación (Done):** `cargo test linter` valida casos positivos (incluyendo los propios `docs/sdd/00-intent.md`..`03-plan.md` de `okspec` con 0 errores) y negativos para cada una de las 7 reglas en `< 100 ms`.

### `TASK-007` — Proveedores Base del Proxy (`Ollama`, `OpenAiCompat`, `Mock`) con Enum Dispatch
- **Milestone:** `M1` | **Depende de:** `TASK-001`
- **Cubre:** `REQ-007`, `NFR-001`, `NFR-002`, `NFR-003` | **ADRs:** `ADR-002`, `ADR-004`
- **Archivos:** `src/proxy/providers/mod.rs`, `src/proxy/providers/ollama.rs`, `src/proxy/providers/openai_compat.rs`
- **Alcance:** Implementar `enum ProviderClient` con adaptadores `Ollama` (`/api/chat` con `keep_alive` y detección de `404` sugiriendo `ollama pull`), `OpenAiCompat` (`/chat/completions` compatible con LM Studio, OpenRouter, OpenAI, Groq, DeepSeek) y `Mock` determinista para tests.
- **Verificación (Done):** `cargo test providers` verifica serialización/deserialización de payloads, manejo de errores `401`/`404`/`429` y pruebas con `MockClient` sin red.

### `TASK-008` — Plantillas de Prompts SDD y Bucle de Auto-Reparación Acotado
- **Milestone:** `M1` | **Depende de:** `TASK-004`, `TASK-006`, `TASK-007`
- **Cubre:** `REQ-003`, `REQ-005` | **ADRs:** `ADR-001`
- **Archivos:** `src/domain/prompts.rs`, `src/domain/workflow.rs`
- **Alcance:** Construir prompts estructurados por fase (`G0` con clarificación conversacional, `G1` exigiendo Connextra + Dado/Cuando/Entonces, `G2` con Mermaid + ADRs, `G3` con tareas trazadas), modo `--feedback`, `--refresh` para gates `Stale`, y bucle automático de auto-reparación (máx. `2` reintentos enviando los diagnósticos exactos del Spec Linter).
- **Verificación (Done):** `cargo test workflow` con `MockClient` demuestra: (1) respuesta defectuosa en intento 1 → reparada automáticamente en intento 2 → `ReadyForGate`; (2) fallo persistente tras 2 reintentos → bloquea `approve` y reporta diagnósticos.

### `TASK-009` — Exportador Multi-Agente (`AGENTS.md`, `CLAUDE.md`, `prompt-pack`)
- **Milestone:** `M1` | **Depende de:** `TASK-003`
- **Cubre:** `REQ-006` | **ADRs:** `ADR-001`
- **Archivos:** `src/domain/export.rs`
- **Alcance:** Implementar exportación desde un `g3_plan` aprobado (bloqueando si hay gates `Stale` salvo `--allow-stale`) hacia `AGENTS.md`, `CLAUDE.md` (con reglas inviolables extraídas de `docs/sdd/adrs/`, `Out of Scope` y orden de tareas) y `docs/sdd/prompts/TASK-NNN.md` con solo los `REQ` y `ADR` vinculados a cada tarea.
- **Verificación (Done):** `cargo test export` genera `AGENTS.md` y `prompt-pack` a partir de fixtures reales y valida que cada `TASK-NNN.md` contiene exclusivamente sus `REQ`/`ADR` trazados.

### `TASK-010` — Interfaz CLI Completa de Milestone 1
- **Milestone:** `M1` | **Depende de:** `TASK-004`, `TASK-005`, `TASK-008`, `TASK-009`
- **Cubre:** `REQ-001`, `REQ-002`, `REQ-003`, `REQ-006` | **ADRs:** `ADR-001`
- **Archivos:** `src/cli/mod.rs`, `src/cli/commands.rs`, `src/cli/interactive.rs`
- **Alcance:** Implementar comandos `clap`: `init`, `next` (con `--feedback`, `--refresh`, `--local-only`), `review`, `edit` (abriendo `$EDITOR` y relinteando al cerrar), `approve`, `status`, `trace` y `export`, además del flujo interactivo de preguntas cortas en `G0` con `inquire`.
- **Verificación (Done):** `cargo run -- --help` muestra todos los subcomandos y una prueba de integración CLI ejecuta `init → status → trace` en un directorio temporal sin errores.

---

## 3. Milestone 2 — Proxy Híbrido Inteligente + KB Vectorial + BYOK Completo (`TASK-011`..`TASK-014`)

### `TASK-011` — Base Vectorial Embebida (`~/.okspec/kb.db`), Embeddings Locales y Similitud Coseno
- **Milestone:** `M2` | **Depende de:** `TASK-002`, `TASK-007`
- **Cubre:** `REQ-008`, `NFR-001`, `NFR-002`, `NFR-004` | **ADRs:** `ADR-003`, `ADR-004`
- **Archivos:** `src/kb/mod.rs`, `src/kb/vector.rs`, `src/proxy/providers/ollama.rs` (método `embed`)
- **Alcance:** Implementar `kb_entries` en `~/.okspec/kb.db`, serialización `Vec<f32> <-> BLOB` little-endian, `cosine_similarity` en Rust puro y llamada a Ollama `/api/embeddings` (`nomic-embed-text` con `options.num_gpu = 0` para proteger la VRAM de `qwen2.5:7b`).
- **Verificación (Done):** `cargo test vector` valida precisión matemática y demuestra búsqueda Top-5 sobre `10,000` vectores de `768` dimensiones en `< 5 ms`.

### `TASK-012` — *Knowledge Promotion* Interactivo e Inyección RAG en Generación
- **Milestone:** `M2` | **Depende de:** `TASK-010`, `TASK-011`
- **Cubre:** `REQ-008` | **ADRs:** `ADR-003`
- **Archivos:** `src/cli/commands.rs`, `src/cli/interactive.rs`, `src/kb/mod.rs`, `src/domain/workflow.rs`
- **Alcance:** Al ejecutar `okspec approve` en `G1`/`G2`, preguntar con multi-select qué ADRs o patrones promover a `~/.okspec/kb.db` (garantizando que ningún borrador sin aprobar se indexe). En `okspec next`, consultar Top-K chunks similares e inyectarlos al prompt pasando `kb_top_similarity` al Proxy.
- **Verificación (Done):** Test de integración verifica que un ADR no aprobado jamás entra a `kb.db`, que tras promoverlo un segundo proyecto recupera el match y eleva `kb_top_similarity`.

### `TASK-013` — Adaptadores Nativos BYOK (`Gemini`, `Anthropic`), Circuit Breaker y Fallback
- **Milestone:** `M2` | **Depende de:** `TASK-007`
- **Cubre:** `REQ-007`, `NFR-003` | **ADRs:** `ADR-002`, `ADR-004`
- **Archivos:** `src/proxy/providers/gemini.rs`, `src/proxy/providers/anthropic.rs`, `src/proxy/guard.rs`
- **Alcance:** Añadir variantes `Gemini` y `Anthropic` a `ProviderClient`, leer claves exclusivamente desde `api_key_env`, implementar circuit breaker por proveedor (`Closed → Open` tras `3` fallos durante `60s` → `HalfOpen`) y cadena de fallback respetando `PrivacyMode`.
- **Verificación (Done):** `cargo test guard` valida apertura/recuperación del circuit breaker, registro de `fallback_from` y rechazo seguro sin exponer API keys.

### `TASK-014` — Motor de Enrutamiento Híbrido, *Cost & Privacy Gate* y `okspec metrics`
- **Milestone:** `M2` | **Depende de:** `TASK-011`, `TASK-013`
- **Cubre:** `REQ-009`, `NFR-001`, `NFR-003`, `NFR-005` | **ADRs:** `ADR-004`
- **Archivos:** `src/proxy/mod.rs`, `src/proxy/router.rs`, `src/cli/commands.rs`, `tests/router_and_kb_tests.rs`
- **Alcance:** Implementar reglas de enrutamiento (`kb_top_similarity >= 0.78 -> LocalFast`, afinidad de tier para evitar VRAM thrashing, escalamiento a `CloudByok` sujeto a `local_only` / `ask_before_cloud` / `auto_with_budget` + tope mensual), persistencia en `routing_decisions` y comando `okspec metrics`.
- **Verificación (Done):** `cargo test router_and_kb` valida offline todos los caminos: hit alto en KB → `LocalFast`, `--local-only` bloquea BYOK al 100 %, presupuesto agotado degrada a `LocalStrong` y cálculo de ahorro en `okspec metrics`.

---

## 4. Milestone 3 — Visor Web Local Embebido (`TASK-015`..`TASK-016`)

### `TASK-015` — Servidor Embebido `axum` y API JSON de Solo Lectura
- **Milestone:** `M3` | **Depende de:** `TASK-014`
- **Cubre:** `REQ-010`, `NFR-002`, `NFR-005` | **ADRs:** `ADR-001`
- **Archivos:** `src/web/mod.rs`, `src/web/api.rs`
- **Alcance:** Exponer `axum` en `127.0.0.1:<port>` (default `7777`) con endpoints JSON: `/api/status` (gates, hashes, `stale`), `/api/artifacts` (Markdown de `docs/sdd/` + ADRs), `/api/trace` (nodos y aristas `INT → REQ → ADR → TASK` + estado de tareas) y `/api/metrics` (resumen de `routing_decisions`).
- **Verificación (Done):** `cargo test web` prueba todos los endpoints en memoria usando `tower::ServiceExt::oneshot` sin abrir sockets reales.

### `TASK-016` — Frontend Embebido (`include_str!`), Renderizado Mermaid y Comando `okspec ui`
- **Milestone:** `M3` | **Depende de:** `TASK-015`
- **Cubre:** `REQ-010`, `NFR-002` | **ADRs:** `ADR-001`
- **Archivos:** `src/web/assets/index.html`, `src/web/assets/styles.css`, `src/web/assets/app.js`, `src/web/assets/mermaid.min.js`, `src/cli/commands.rs`
- **Alcance:** Construir la UI minimalista sin Node.js embebida en el binario (con `mermaid.min.js` offline) mostrando: (1) estado de gates y lectura de artefactos con diagramas Mermaid renderizados, (2) grafo visual `INT → REQ → ADR → TASK` destacando nodos `Stale` y progreso MCP, y (3) dashboard de telemetría del Proxy. Añadir subcomando `okspec ui [--port 7777]`.
- **Verificación (Done):** `cargo build --release` genera un único `okspec.exe` autónomo; al abrir `okspec ui` sobre el propio repo `okspec` se renderizan los 4 diagramas Mermaid de `02-architecture.md` sin conexión a internet.

---

## 5. Milestone 4 — MCP Server Embebido + Pulido de Portafolio (`TASK-017`..`TASK-020`)

### `TASK-017` — Servidor MCP JSON-RPC 2.0 sobre `stdio` y Resources (`okspec://*`)
- **Milestone:** `M4` | **Depende de:** `TASK-010`
- **Cubre:** `REQ-011`, `NFR-005` | **ADRs:** `ADR-001`
- **Archivos:** `src/mcp/mod.rs`, `src/mcp/resources.rs`, `src/cli/commands.rs`
- **Alcance:** Implementar subcomando `okspec mcp` configurando `tracing` exclusivamente a `stderr`, protocolo JSON-RPC 2.0 (`initialize`, `resources/list`, `resources/read`) y lectura de `okspec://intent`, `okspec://spec`, `okspec://architecture`, `okspec://adrs/{id}` y `okspec://plan`.
- **Verificación (Done):** `cargo test mcp_resources` envía frames JSON-RPC y valida respuestas exactas con `stdout` 100 % libre de texto no JSON-RPC.

### `TASK-018` — Tools MCP de Contexto Focalizado y Tracking Ligero de Tareas / Drift
- **Milestone:** `M4` | **Depende de:** `TASK-017`, `TASK-002`
- **Cubre:** `REQ-011`, `NFR-005` | **ADRs:** `ADR-001`, `ADR-003`
- **Archivos:** `src/mcp/tools.rs`, `tests/mcp_stdio_tests.rs`
- **Alcance:** Implementar `tools/list` y `tools/call` para `list_tasks`, `get_task_context(task_id)` (devolviendo únicamente la tarea, dependencias, sus `REQ`/`ADR` y `Out of Scope`), `mark_task_status(task_id, status, note)` y `report_spec_drift(ref_id, description)` persistidos en `.okspec/state.db`, más manejo estructurado de `task_id` inexistente.
- **Verificación (Done):** `cargo test mcp_stdio_tests` verifica el ciclo completo de tools sobre el proceso `okspec mcp` y confirma que `okspec status` refleja los cambios inmediatamente.

### `TASK-019` — Validación Real End-to-End en Hardware de Consumo (6 GB VRAM) y Agente de Código
- **Milestone:** `M4` | **Depende de:** `TASK-016`, `TASK-018`
- **Cubre:** `REQ-001`, `REQ-004`, `REQ-007`, `REQ-008`, `REQ-009`, `REQ-010`, `REQ-011`, `NFR-001`, `NFR-003`, `NFR-004` | **ADRs:** `ADR-004`
- **Archivos:** `docs/sdd/benchmark-local.md` (evidencia reproducible)
- **Alcance:** Ejecutar los 4 escenarios de validación real del plan: (1) proyecto greenfield `G0 → G3` 100 % local en GPU de 6 GB VRAM midiendo VRAM y latencia, (2) repo brownfield + *Knowledge Promotion* demostrando hit KB `>= 0.78` y enrutamiento a `qwen2.5:3b`, (3) prueba híbrida del *Cost & Privacy Gate* con BYOK, y (4) conexión real de `okspec mcp` desde un agente de código.
- **Verificación (Done):** Evidencia documentada con salidas reales de `okspec metrics`, `nvidia-smi` y `okspec status`.

### `TASK-020` — Documentación de Portafolio, `AGENTS.md` Propio y Release v1.0
- **Milestone:** `M4` | **Depende de:** `TASK-019`
- **Cubre:** `REQ-006`, `REQ-009`, `NFR-002` | **ADRs:** `ADR-001`
- **Archivos:** `README.md`, `AGENTS.md`
- **Alcance:** Generar el `AGENTS.md` de `okspec` usando `okspec export`, redactar un `README.md` orientado a portafolio/entrevistas de *System Design* (problema, arquitectura hexagonal, requisitos recomendados y benchmark local 6 GB VRAM, guía rápida de instalación/uso y capturas de CLI + `okspec ui`).
- **Verificación (Done):** `cargo test` al 100 % en verde, `cargo build --release` genera `target/release/okspec.exe` limpio y `okspec status` sobre el propio repo muestra `G0..G3` aprobados sin gates `Stale`.

---

## 6. Matriz de Trazabilidad (`REQ / NFR / ADR → TASK`)

| Origen (`G1` / `G2`) | Tareas que lo Implementan y Verifican (`G3`) |
| :--- | :--- |
| `REQ-001` | `TASK-001`, `TASK-004`, `TASK-005`, `TASK-010`, `TASK-019` |
| `REQ-002` | `TASK-002`, `TASK-003`, `TASK-004`, `TASK-010` |
| `REQ-003` | `TASK-008`, `TASK-010` |
| `REQ-004` | `TASK-005`, `TASK-019` |
| `REQ-005` | `TASK-003`, `TASK-006`, `TASK-008` |
| `REQ-006` | `TASK-009`, `TASK-010`, `TASK-020` |
| `REQ-007` | `TASK-001`, `TASK-007`, `TASK-013`, `TASK-019` |
| `REQ-008` | `TASK-011`, `TASK-012`, `TASK-019` |
| `REQ-009` | `TASK-014`, `TASK-019`, `TASK-020` |
| `REQ-010` | `TASK-015`, `TASK-016`, `TASK-019` |
| `REQ-011` | `TASK-017`, `TASK-018`, `TASK-019` |
| `NFR-001` | `TASK-007`, `TASK-011`, `TASK-014`, `TASK-019` |
| `NFR-002` | `TASK-001`, `TASK-002`, `TASK-007`, `TASK-011`, `TASK-015`, `TASK-016`, `TASK-020` |
| `NFR-003` | `TASK-001`, `TASK-007`, `TASK-013`, `TASK-014`, `TASK-019` |
| `NFR-004` | `TASK-005`, `TASK-006`, `TASK-011`, `TASK-019` |
| `NFR-005` | `TASK-002`, `TASK-004`, `TASK-006`, `TASK-014`, `TASK-015`, `TASK-017`, `TASK-018` |
| `ADR-001` | `TASK-001`, `TASK-003`..`TASK-006`, `TASK-008`..`TASK-010`, `TASK-015`..`TASK-018`, `TASK-020` |
| `ADR-002` | `TASK-001`, `TASK-007`, `TASK-013` |
| `ADR-003` | `TASK-002`, `TASK-011`, `TASK-012`, `TASK-018` |
| `ADR-004` | `TASK-007`, `TASK-011`, `TASK-013`, `TASK-014`, `TASK-019` |

---

## 7. Fuera de Alcance (Out of Scope)

Este plan no incluye tareas para generación automática de código de proyectos destino, despliegues en nube/Docker, autenticación multi-usuario ni auditoría automática de `git diff` post-implementación (coherente con `docs/sdd/00-intent.md` y `docs/sdd/01-spec.md`).
