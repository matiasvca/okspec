---
id: ARCH-001
project: okspec
phase: g2_arch
profile: full
mode: greenfield
status: approved
derived_from:
  - REQ-001
  - REQ-002
  - REQ-003
  - REQ-004
  - REQ-005
  - REQ-006
  - REQ-007
  - REQ-008
  - REQ-009
  - REQ-010
  - REQ-011
  - NFR-001
  - NFR-002
  - NFR-003
  - NFR-004
  - NFR-005
upstream_hash: c1b39c2d8259239814741026eb20ec2eff70591409efcc8cfd91b9df0c659dff
version: 1
created_at: 2026-12-13
approved_at: 2026-12-13
---

# G2 — Diseño de Arquitectura y Contratos: `okspec`

Este documento define la arquitectura técnica, los límites de módulos, los contratos de datos/protocolos y las decisiones arquitectónicas (`ADR-001`..`ADR-004`) de **`okspec`**, trazados al 100 % contra `docs/sdd/01-spec.md` (`REQ-001`..`REQ-011`, `NFR-001`..`NFR-005`).

---

## 1. Estilo Arquitectónico y Vista de Componentes

`okspec` adopta una **Arquitectura Hexagonal Pragmática dentro de un Monolito Modular en Rust (single-crate)** (`ADR-001`):

- **Un solo núcleo de dominio (`domain`, `linter`, `scanner`, `proxy`, `kb`, `storage`)** sin dependencia de presentación ni de transporte.
- **Tres adaptadores de entrada** sobre el mismo binario ejecutable (`okspec.exe`):
  1. **CLI (`cli`)** — flujo principal interactivo y subcomandos estilo Git (`clap` + `inquire`).
  2. **Visor Web Embebido (`web`)** — servidor `axum` en `127.0.0.1` con assets estáticos embebidos vía `include_str!` (sin Node.js).
  3. **MCP Server Embebido (`mcp`)** — servidor JSON-RPC 2.0 sobre `stdio` (logs estrictamente a `stderr`).
- **Dos adaptadores de salida** desacoplados:
  1. **Proveedores LLM (`proxy::providers`)** — mediante *enum dispatch* (`ADR-002`) para Ollama, OpenAI-compatible (LM Studio / OpenRouter / OpenAI / Groq / DeepSeek), Google Gemini y Anthropic Claude.
  2. **Persistencia Dual (`storage` + `docs/sdd/`)** — Markdown versionable en Git + `SQLite` embebido (`rusqlite bundled`) con búsqueda vectorial en Rust puro (`ADR-003`).

```mermaid
flowchart TD
    Dev["Desarrollador (Terminal / $EDITOR)"] --> CLI["CLI Adapter (src/cli)"]
    Dev --> Browser["Navegador Local"]
    Browser --> Web["Embedded Web Viewer (src/web - axum)"]
    Agent["Agente de Código (Antigravity / Claude Code / Cursor)"] --> MCP["Embedded MCP Server (src/mcp - stdio)"]

    CLI --> Domain["SDD Core & State Machine (src/domain)"]
    Web --> Domain
    MCP --> Domain

    Domain --> Scanner["Brownfield Repo Scanner (src/scanner)"]
    Domain --> Linter["Deterministic Spec Linter (src/linter)"]
    Domain --> Exporter["Artifact & Handoff Exporter (src/domain/export)"]
    Domain --> Proxy["Hybrid LLM Proxy Router (src/proxy)"]
    Domain --> StateDB["Project State DB (.okspec/state.db)"]
    Domain --> GitDocs["Git Artifacts (docs/sdd/*.md + lock.json)"]

    Proxy --> KB["Embedded Vector KB (src/kb - ~/.okspec/kb.db)"]
    Proxy --> Providers["ProviderClient Enum (src/proxy/providers)"]
    Proxy --> StateDB

    Providers --> Ollama["Ollama Local (GPU 6 GB+ VRAM)"]
    Providers --> OpenAI["OpenAI-Compat (LM Studio / OpenRouter / OpenAI)"]
    Providers --> Gemini["Google Gemini REST API"]
    Providers --> Anthropic["Anthropic Messages API"]
```

---

## 2. Mapa de Módulos (`src/*`) y Responsabilidades

| Módulo | Responsabilidad Principal | Requisitos Cubiertos | ADR Relacionado |
| :--- | :--- | :--- | :--- |
| `src/config.rs` | Carga `~/.okspec/config.toml`, perfil por defecto, presupuesto mensual, política de privacidad y resolución en memoria de env vars BYOK (`api_key_env`). | `REQ-001`, `REQ-007`, `REQ-009`, `NFR-003` | `ADR-004` |
| `src/error.rs` | Tipos de error de dominio (`OkspecError`, `ProxyError`, `LintError`, `StateError`) con `thiserror` y mensajes accionables (nunca expone secretos). | `REQ-007`, `NFR-003`, `NFR-005` | `ADR-001` |
| `src/domain/` | Máquina de estados `G0..G3`, perfiles `--full`/`--lite`, cálculo `SHA-256`, propagación en cascada de `Stale`, parsing de frontmatter/IDs, plantillas de prompts y `export` (`AGENTS.md`, `CLAUDE.md`, `prompt-pack`). | `REQ-001`, `REQ-002`, `REQ-006`, `NFR-005` | `ADR-001` |
| `src/scanner/` | Detección automática `greenfield` vs. `brownfield`, recorrido con `ignore` (respeta `.gitignore`), detección de manifiestos (`Cargo.toml`, `package.json`, `pyproject.toml`, `go.mod`, `pom.xml`) y resumen acotado a presupuesto de tokens (`2,500` por defecto). | `REQ-001`, `REQ-004`, `NFR-004` | `ADR-001` |
| `src/linter/` | Spec Linter determinista (0 tokens): frontmatter YAML, IDs únicos, formato **Connextra** (`Como/Quiero/Para` o `As a/I want/So that`), `Dado/Cuando/Entonces`, sección `Out of Scope`, cobertura `INT→REQ→ADR→TASK` y bloques Mermaid. | `REQ-005`, `NFR-004`, `NFR-005` | `ADR-001` |
| `src/proxy/` | Orquestador del Proxy Híbrido: consulta previa a KB, cálculo de `RoutingDecision`, **Cost & Privacy Gate**, presupuesto mensual, circuit breaker (`3` fallos → `60s`), fallback y adaptadores en `providers/` (`Ollama`, `OpenAiCompat`, `Gemini`, `Anthropic`, `Mock`). | `REQ-007`, `REQ-009`, `NFR-001`, `NFR-003`, `NFR-005` | `ADR-002`, `ADR-004` |
| `src/kb/` | Persistencia de `~/.okspec/kb.db`, embeddings locales vía Ollama (`nomic-embed-text`, CPU/RAM), serialización `Vec<f32> <-> BLOB`, similitud coseno en Rust puro y flujo de *Knowledge Promotion*. | `REQ-008`, `NFR-001`, `NFR-002`, `NFR-004` | `ADR-003`, `ADR-004` |
| `src/storage/` | Migraciones embebidas e interfaz `rusqlite` (`bundled`) para `.okspec/state.db` y `~/.okspec/kb.db`, con soporte `:memory:` para tests offline. | `REQ-002`, `REQ-008`, `REQ-009`, `REQ-011`, `NFR-002`, `NFR-005` | `ADR-003` |
| `src/cli/` | Comandos `clap` (`init`, `next`, `review`, `edit`, `approve`, `status`, `trace`, `export`, `metrics`, `ui`, `mcp`), bucle conversacional en `G0`, apertura de `$EDITOR` y prompts interactivos (`inquire`). | `REQ-001`, `REQ-003`, `REQ-006`, `REQ-008`, `REQ-009` | `ADR-001` |
| `src/web/` | Servidor `axum` en `127.0.0.1:7777`, API JSON de solo lectura (`/api/status`, `/api/artifacts`, `/api/trace`, `/api/metrics`) y assets HTML/CSS/JS embebidos (`include_str!`) con renderizado Mermaid. | `REQ-010`, `NFR-002` | `ADR-001` |
| `src/mcp/` | Servidor JSON-RPC 2.0 sobre `stdio`: resources `okspec://*` + tools `list_tasks`, `get_task_context`, `mark_task_status`, `report_spec_drift`. Logs estrictamente a `stderr`. | `REQ-011`, `NFR-005` | `ADR-001` |

---

## 3. Flujos Críticos y Contratos Internos

### 3.1 Máquina de Estados SDD y Propagación `Stale` (`REQ-002`)

```mermaid
stateDiagram-v2
    [*] --> Pending : "okspec init"
    Pending --> Draft : "okspec next"
    Draft --> Linting : "Ejecutar Spec Linter (0 tokens)"
    Linting --> AutoRepair : "Errores deterministas y retries < 2"
    AutoRepair --> Linting : "Re-validar borrador reparado"
    Linting --> ReadyForGate : "0 errores críticos"
    AutoRepair --> ReadyForGate : "retries == 2 (bloqueado para approve hasta corregir)"
    ReadyForGate --> Draft : "okspec edit / okspec next --feedback"
    ReadyForGate --> Approved : "okspec approve (SHA-256 lock + Knowledge Promotion opcional)"
    Approved --> Stale : "Discrepancia SHA-256 en gate upstream"
    Stale --> Draft : "okspec next --refresh"
    Approved --> [*] : "Siguiente gate habilitado / G3 exportable"
```

**Regla de integridad de hashes:**
- Al iniciar cualquier comando sensible (`status`, `next`, `approve`, `export`), el motor recalcula el `SHA-256` de cada archivo registrado en `docs/sdd/lock.json`.
- Si un gate `k` previamente `Approved` cambió en disco, pasa a `Modified/Draft` y **todos los gates `j > k` que estuvieran en `Approved` o `ReadyForGate` pasan automáticamente a `Stale`**.
- En perfil `--lite`, la secuencia activa es `[G1Spec, G3Plan]` (omitiendo `G0Intent` y `G2Arch`, exigiendo mini-intent + `Out of Scope` dentro de `01-spec.md`).

---

### 3.2 Pipeline del Hybrid Proxy Router (`REQ-007`, `REQ-008`, `REQ-009`, `ADR-004`)

```mermaid
sequenceDiagram
    actor Dev as Desarrollador
    participant Core as SDD Core Engine
    participant KB as Vector KB (src/kb)
    participant Router as Hybrid Router (src/proxy)
    participant Guard as Cost & Privacy Guard
    participant Provider as ProviderClient (Enum)
    participant DB as SQLite (state.db)

    Dev->>Core: okspec next (fase actual)
    Core->>KB: search_similar(prompt_summary, top_k=5)
    KB-->>Core: matches + kb_top_similarity
    Core->>Router: route(phase, tokens_est, kb_top_similarity, policy)

    Note over Router: 1) kb_top_similarity >= 0.78 o tarea simple -> LocalFast
    Note over Router: 2) local_only -> LocalStrong/LocalFast | 3) complejo o >8k tokens y KB baja -> CloudByok

    alt Tier propuesto == CloudByok
        Router->>Guard: evaluate_cloud_gate(budget, privacy_mode, cost_est)
        alt privacy_mode == ask_before_cloud
            Guard->>Dev: Mostrar motivo, contexto saliente y costo est. ¿Aprobar?
            Dev-->>Guard: Aprobar (Cloud) / Rechazar (Fallback LocalStrong)
        else presupuesto agotado o privacy_mode == local_only
            Guard-->>Router: Denegar Cloud -> forzar LocalStrong
        end
    end

    Router->>Provider: complete(request) con Circuit Breaker y Fallback
    Provider-->>Router: ChatResponse (content, tokens, latency_ms)
    Router->>DB: INSERT INTO routing_decisions (...)
    Router-->>Core: Respuesta + RoutingDecision
```

**Política de Circuit Breaker y Fallback (`src/proxy/guard.rs`):**
- Estado en memoria por proveedor: `Closed` → tras `3` fallos consecutivos de red/timeout/`429`/`5xx` → `Open` durante `60s` → `HalfOpen` (1 intento de prueba).
- Si un proveedor está `Open` o falla, el Proxy busca el siguiente proveedor compatible con la `PrivacyMode` activa (nunca hace fallback de Local → Cloud si `privacy_mode == local_only` o si el usuario no aprobó el Cost Gate).

---

### 3.3 Especificación de Reglas del Spec Linter (`REQ-005`)

El Spec Linter opera en `< 100 ms` sin red ni LLM y produce diagnósticos tipados (`LintDiagnostic { rule_id, severity, location, message }`):

| Rule ID | Alcance | Validación Determinista | Severidad |
| :--- | :--- | :--- | :--- |
| `LINT-001` | Todos los gates | Frontmatter YAML presente y parseable (`id`, `phase`, `status`, `upstream_hash` si `phase != g0_intent`). | `Error` |
| `LINT-002` | Todos los gates | IDs declarados cumplen formato `^(INT|REQ|NFR|ADR|TASK)-\d{3}$` y no hay duplicados. | `Error` |
| `LINT-003` | `G1` (`01-spec.md`) | Cada `REQ-NNN` contiene una Historia de Usuario con patrón **Connextra** (`Como ... quiero ... para ...` o `As a ... I want ... so that ...`, ignorando mayúsculas y énfasis Markdown `**`/`*`). | `Error` |
| `LINT-004` | `G1` (`01-spec.md`) | Cada `REQ-NNN` contiene al menos un criterio de aceptación estructurado con `Dado`/`Cuando`/`Entonces` (o `Given`/`When`/`Then`). | `Error` |
| `LINT-005` | `G0`, `G1` | Existe una sección de nivel `##` con título `Out of Scope` o `Fuera de Alcance` no vacía. | `Error` |
| `LINT-006` | `G1`, `G2`, `G3` | Integridad referencial: ningún ID citado (`INT-NNN`, `REQ-NNN`, `ADR-NNN`) apunta a un ID inexistente en gates previos; en `G3`, todo `REQ-NNN` de `G1` (del milestone objetivo) está cubierto por al menos una `TASK-NNN`. | `Error` |
| `LINT-007` | `G2` (y otros) | Todo bloque ` ```mermaid ` tiene cierre ` ``` ` balanceado y comienza por un tipo soportado (`flowchart`, `graph`, `sequenceDiagram`, `stateDiagram`, `stateDiagram-v2`, `classDiagram`, `erDiagram`). | `Error` |

---

### 3.4 Contrato del MCP Server Embebido (`REQ-011`)

- **Transporte:** JSON-RPC 2.0 sobre `stdin` / `stdout` (1 mensaje por línea / framing estándar MCP).
- **Invariante crítica:** `tracing_subscriber` se inicializa apuntando a `std::io::stderr`; está prohibido usar `println!` en cualquier módulo llamado desde el core o `mcp`.
- **Resources (solo lectura):**
  - `okspec://intent` → contenido de `docs/sdd/00-intent.md`
  - `okspec://spec` → contenido de `docs/sdd/01-spec.md`
  - `okspec://architecture` → contenido de `docs/sdd/02-architecture.md`
  - `okspec://adrs/{id}` → contenido del ADR correspondiente (ej. `okspec://adrs/ADR-002`)
  - `okspec://plan` → contenido de `docs/sdd/03-plan.md`
- **Tools:**
  - `list_tasks(status?: "todo"|"in_progress"|"done"|"blocked")` → lista de tareas con dependencias, estado actual y `REQ`/`ADR` asociados.
  - `get_task_context(task_id: string)` → devuelve el bloque completo de `task_id`, sus dependencias, **únicamente** los `REQ` y `ADR` referenciados por esa tarea y la sección `Out of Scope`.
  - `mark_task_status(task_id: string, status: string, note?: string)` → valida que `task_id` existe y actualiza `task_progress` en `.okspec/state.db`.
  - `report_spec_drift(ref_id: string, description: string)` → registra una desviación trazable contra un `REQ-NNN` o `ADR-NNN` en `task_progress`/`drift_reports` visible en `okspec status` y `okspec ui`.

---

## 4. Modelo de Datos y Persistencia (`SQLite` + Git)

```mermaid
erDiagram
    RUNS ||--o{ GATES : contains
    GATES ||--o{ ARTIFACTS : produces
    RUNS ||--o{ TRACE_LINKS : tracks
    RUNS ||--o{ ROUTING_DECISIONS : logs
    RUNS ||--o{ TASK_PROGRESS : monitors
    RUNS ||--o{ DRIFT_REPORTS : records

    RUNS {
        text id PK
        text name
        text mode "greenfield | brownfield"
        text profile "full | lite"
        text created_at
    }
    GATES {
        text id PK
        text run_id FK
        text phase "g0_intent | g1_spec | g2_arch | g3_plan"
        text status "pending | draft | ready_for_gate | approved | stale"
        text approved_hash "SHA-256"
        text approved_at
    }
    ARTIFACTS {
        text id PK
        text gate_id FK
        text file_path
        text content_hash
        int lint_passed
    }
    TRACE_LINKS {
        text id PK
        text run_id FK
        text source_id
        text target_id
        text link_type "derives | satisfies | implements"
    }
    ROUTING_DECISIONS {
        text id PK
        text run_id FK
        text phase
        text tier "local_fast | local_strong | cloud_byok"
        text provider "ollama | openai_compat | gemini | anthropic"
        text model
        real kb_top_similarity
        int prompt_tokens
        int completion_tokens
        real estimated_cost_usd
        int latency_ms
        text reason
        text fallback_from
        text created_at
    }
    TASK_PROGRESS {
        text task_id PK
        text run_id FK
        text status "todo | in_progress | done | blocked"
        text note
        text updated_at
    }
    DRIFT_REPORTS {
        text id PK
        text run_id FK
        text ref_id "REQ-NNN | ADR-NNN"
        text description
        text created_at
    }
    KB_ENTRIES {
        text id PK
        text scope "global | project"
        text source_project
        text kind "adr | pattern | spec_pattern | constraint"
        text title
        text content
        text tags_json
        blob embedding_f32
        text promoted_at
    }
```

- **`.okspec/state.db` (en `.gitignore`):** contiene `RUNS`, `GATES`, `ARTIFACTS`, `TRACE_LINKS`, `ROUTING_DECISIONS`, `TASK_PROGRESS`, `DRIFT_REPORTS`.
- **`~/.okspec/kb.db` (fuera del repo):** contiene `KB_ENTRIES` con embeddings `f32` (`768` dims de `nomic-embed-text` = `3,072` bytes por chunk).
- **`docs/sdd/lock.json` (versionado en Git):** espejo determinista del estado de gates aprobados y sus `SHA-256` para que cualquier clone del repo verifique integridad sin necesitar `.okspec/state.db`.

---

## 5. Índice de Decisiones de Arquitectura (`ADRs`)

| ID | Título | Archivo | Requisitos Cubiertos |
| :--- | :--- | :--- | :--- |
| **`ADR-001`** | Monolito Modular Single-Crate con Arquitectura Hexagonal Pragmática | `docs/sdd/adrs/ADR-001-single-crate-modular.md` | `REQ-001`, `REQ-003`, `REQ-010`, `REQ-011`, `NFR-002`, `NFR-005` |
| **`ADR-002`** | Enum Dispatch (`ProviderClient`) en lugar de `async dyn Trait` para Proveedores LLM | `docs/sdd/adrs/ADR-002-enum-dispatch-providers.md` | `REQ-007`, `NFR-002`, `NFR-005` |
| **`ADR-003`** | `SQLite` Embebido (`rusqlite bundled`) + Similitud Coseno en Rust Puro sobre `BLOB` `f32` | `docs/sdd/adrs/ADR-003-sqlite-pure-rust-vectors.md` | `REQ-008`, `NFR-002`, `NFR-004` |
| **`ADR-004`** | Política Local-First Consciente de VRAM (6 GB+), Cost/Privacy Gate y Anti-Thrashing | `docs/sdd/adrs/ADR-004-hybrid-proxy-vram-policy.md` | `REQ-007`, `REQ-009`, `NFR-001`, `NFR-003` |

---

## 6. Matriz de Trazabilidad (`REQ / NFR → Módulo / ADR`)

| Requisito | Módulos Responsables | ADRs Aplicables |
| :--- | :--- | :--- |
| `REQ-001` | `src/cli/`, `src/domain/`, `src/scanner/`, `src/config.rs` | `ADR-001` |
| `REQ-002` | `src/domain/`, `src/storage/` | `ADR-001`, `ADR-003` |
| `REQ-003` | `src/cli/`, `src/domain/` | `ADR-001` |
| `REQ-004` | `src/scanner/` | `ADR-001` |
| `REQ-005` | `src/linter/`, `src/domain/` | `ADR-001` |
| `REQ-006` | `src/domain/` | `ADR-001` |
| `REQ-007` | `src/proxy/`, `src/config.rs`, `src/error.rs` | `ADR-002`, `ADR-004` |
| `REQ-008` | `src/kb/`, `src/storage/`, `src/cli/` | `ADR-003`, `ADR-004` |
| `REQ-009` | `src/proxy/`, `src/storage/`, `src/cli/` | `ADR-004` |
| `REQ-010` | `src/web/`, `src/storage/` | `ADR-001` |
| `REQ-011` | `src/mcp/`, `src/storage/`, `src/domain/` | `ADR-001` |
| `NFR-001` | `src/proxy/`, `src/kb/` | `ADR-004` |
| `NFR-002` | `Cargo.toml`, `src/storage/`, `src/web/`, `src/proxy/` | `ADR-001`, `ADR-002`, `ADR-003` |
| `NFR-003` | `src/config.rs`, `src/proxy/`, `src/error.rs` | `ADR-004` |
| `NFR-004` | `src/linter/`, `src/kb/`, `src/scanner/` | `ADR-003` |
| `NFR-005` | `src/domain/`, `src/linter/`, `src/proxy/`, `src/storage/`, `tests/` | `ADR-001`, `ADR-002` |

---

## 7. Puntos por Confirmar y Trade-offs Conscientes

1. **Renderizado Mermaid en `okspec ui` (Milestone 3):** Para mantener el binario liviano y sin paso de build Node.js, la página HTML embebida puede cargar `mermaid.min.js` embebido en `assets/` (100 % offline, aumenta el binario ~2.5 MB) o desde CDN con fallback de texto plano. Se recomienda **embeber un bundle único `mermaid.min.js`** en `M3` para preservar el principio 100 % Local-First.
2. **Estimación de tokens offline:** En lugar de cargar tokenizers pesados (`tiktoken-rs` o diccionarios BPE por cada modelo), el estimador inicial usará una heurística calibrada (`chars / 3.8` para español/código) con margen de seguridad del 15 % para decisiones de enrutamiento, registrando los tokens reales devueltos por cada proveedor en `routing_decisions`.
3. **Migración futura a Cargo Workspace:** Si el proyecto crece más allá de v1.0 (ej. publicación de `okspec-core` como librería), los límites actuales entre `domain`, `proxy`, `kb`, `linter`, `cli`, `web` y `mcp` permiten extraer crates sin reescribir la lógica de negocio.

---

## 8. Fuera de Alcance (Out of Scope)

En consistencia con `docs/sdd/00-intent.md` y `docs/sdd/01-spec.md`:
- No incluye motores de ejecución/generación de código de la aplicación destino ni manipulación automática de ramas/PRs de Git.
- No incluye servidores remotos, autenticación de usuarios, despliegue cloud ni contenedores Docker.
- No incluye indexación semántica en tiempo real de todo el código fuente de repositorios masivos (el escáner brownfield es determinista y acotado a presupuesto de tokens).
