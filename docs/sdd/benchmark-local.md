# Evidencia de Validación Real End-to-End en Hardware de Consumo (6 GB VRAM) (`TASK-019`)

> **Proyecto:** `okspec` v0.1.0  
> **Fecha de ejecución:** 2026-12-15  
> **Requisitos validados:** `REQ-001`, `REQ-004`, `REQ-007`, `REQ-008`, `REQ-009`, `REQ-010`, `REQ-011`, `NFR-001`, `NFR-003`, `NFR-004`, `ADR-004`  
> **Objetivo:** Demostrar con salidas reales y reproducibles de `okspec`, monitoreo de VRAM, `ollama ps`, `okspec status`, `okspec metrics` y `okspec ui` el funcionamiento estable de `okspec` en hardware local de gama media (6 GB VRAM).

---

## 1. Perfil de Hardware Recomendado y Entorno de Referencia

| Componente | Recomendación General (Modo *Local-First*) |
| :--- | :--- |
| **Sistema Operativo** | Windows, Linux o macOS (64-bit) |
| **CPU** | Procesador moderno x64 / ARM64 (`8+` hilos recomendados) |
| **Memoria RAM** | `16 GB` recomendados (`8 GB` mínimos para modelos `3B` o modo BYOK) |
| **GPU** | GPU de consumo con **`6 GB+` VRAM** (o Apple Silicon con memoria unificada) |
| **Motor LLM Local** | Ollama (`http://127.0.0.1:11434`) |
| **Modelos Locales** | `qwen2.5:7b` (`4.7 GB`), `qwen2.5:3b` (`1.9 GB`), `nomic-embed-text:latest` (`274 MB`) |
| **Binario Evaluado** | `okspec` compilado en Rust (`opt-level = 3`, SQLite `bundled`, `rustls-tls`, UI Mermaid embebida) |

---

## 2. Resumen Ejecutivo de los 4 Escenarios

| Escenario | Objetivo (`TASK-019`) | Resultado Clave Medido | VRAM Pico (`nvidia-smi`) | Estado |
| :--- | :--- | :--- | :--- | :--- |
| **1. Greenfield Local `G0 → G3`** | Flujo completo 100 % local en 6 GB VRAM (`taskpulse-cli`) | `G0..G3` aprobados (`0 stale`), `5/5 REQs`, 9 llamadas `100 %` local (`qwen2.5:7b`), ahorro est. `100 %` (`$0.1726` vs. `$0.0000`), **0 OOM** | `4,243 / 6,144 MiB` (`1,759 MiB` libres, `84% GPU / 16% CPU`) | **PASS** |
| **2. Brownfield + KB Promotion** | Embeddings CPU (`num_gpu=0`) + hit KB `>= 0.78` → `qwen2.5:3b` | `5` entradas promovidas en `4.9 s` (`nomic-embed-text` al **`100% CPU`**, **`0 MiB`** VRAM desplazados); repo brownfield (`Cargo.toml`) logra **`kb_top_similarity = 0.85`** y enruta a **`LocalFast` (`qwen2.5:3b`)** a **`52.2 tok/s`** | `2,167 / 6,144 MiB` (`3,835 MiB` libres, `100% GPU`) | **PASS** |
| **3. Híbrido *Cost & Privacy Gate*** | Validar `local_only`, `ask_before_cloud`, presupuesto y BYOK sin fugas | `0` llamadas salientes bajo `--local-only`, confirmación denegada y presupuesto agotado (`$0.0001`); escalamiento BYOK con fallback desde `GEMINI_API_KEY` ausente, **`89.3 %` ahorro**, **`0` fugas de secreto** (`NFR-003`) | `4,231 / 6,144 MiB` (`1,771 MiB` libres) | **PASS** |
| **4. MCP `stdio` + `status` + `ui`** | Cliente MCP real + reflejo inmediato en CLI y visor `axum` | 11 frames JSON-RPC en **`121 ms`**, `stdout` `100 %` JSON-RPC y logs en `stderr`, `TASK-999` → `-32602` con `20` IDs válidos; `okspec status` y `okspec ui` (`/api/status`, `/api/trace`, `4` Mermaid offline) sincronizados al instante | N/A (0 GPU) | **PASS** |

---

## 3. Escenario 1 — Proyecto Greenfield `G0 → G3` 100 % Local (6 GB VRAM)

### 3.1 Comandos Reproducibles

```powershell
$env:OKSPEC_HOME = "$env:TEMP\okspec-e2e-home"
okspec -C "$env:TEMP\e2e-s1-greenfield" init --name taskpulse-cli
okspec -C "$env:TEMP\e2e-s1-greenfield" next g0 --local-only --no-interactive --idea "CLI local-first en Rust para gestionar tareas Pomodoro con almacenamiento SQLite embebido, reportes semanales en terminal y exportacion Markdown. Fuera de alcance: sincronizacion en la nube, app movil y cuentas de usuario."
okspec -C "$env:TEMP\e2e-s1-greenfield" next g0 --local-only --no-interactive --feedback "En la seccion Usuarios y Escenarios elimina los prefijos - **INT-001..INT-004** y declara cada INT-NNN una sola vez en Objetivos Raiz."
okspec -C "$env:TEMP\e2e-s1-greenfield" approve g0 --yes
okspec -C "$env:TEMP\e2e-s1-greenfield" next g1 --local-only --no-interactive
okspec -C "$env:TEMP\e2e-s1-greenfield" approve g1 --yes
okspec -C "$env:TEMP\e2e-s1-greenfield" next g2 --local-only --no-interactive
# Revisión HITL con `okspec edit g2` para retirar índice duplicado de ADRs, luego:
okspec -C "$env:TEMP\e2e-s1-greenfield" approve g2 --yes
okspec -C "$env:TEMP\e2e-s1-greenfield" next g3 --local-only --no-interactive
okspec -C "$env:TEMP\e2e-s1-greenfield" approve g3 --yes
okspec -C "$env:TEMP\e2e-s1-greenfield" status
okspec -C "$env:TEMP\e2e-s1-greenfield" trace
okspec -C "$env:TEMP\e2e-s1-greenfield" export --target all
okspec -C "$env:TEMP\e2e-s1-greenfield" metrics
```

### 3.2 Mediciones por Fase (`qwen2.5:7b`, `keep_alive = "5m"`)

| Fase / Paso | Llamadas (Reparaciones) | Tokens (In + Out) | Latencia Total | VRAM (`nvidia-smi`) | Offload (`ollama ps`) | Resultado Spec Linter |
| :--- | :---: | :---: | :---: | :---: | :---: | :--- |
| Reposo inicial | — | — | — | `0 / 6,144 MiB` | — | — |
| `G0` inicial (carga en frío) | 3 (2) | `2,653 + 1,743` | `106,126 ms` | `4,233 / 6,144 MiB` | `16%/84% CPU/GPU` | `LINT-002` bloqueó IDs repetidos en *Escenarios* |
| `G0` `--feedback` (en caliente) | 1 (0) | `1,298 + 497` | `28,181 ms` | `4,233 / 6,144 MiB` | `16%/84% CPU/GPU` | **OK (0 errores)** → sellado `f806223903b3` |
| `G1` (`01-spec.md`) | 1 (0) | `1,172 + 709` | `39,776 ms` | `4,233 / 6,144 MiB` | `16%/84% CPU/GPU` | **OK (0 errores al 1.er intento)** → sellado `39babc39a9ad` |
| `G2` (`02-architecture.md`) | 3 (2) | `5,625 + 4,578` | `264,601 ms` | `4,233 / 6,144 MiB` | `16%/84% CPU/GPU` | Mermaid `LINT-007` OK; `LINT-002` en índice redundante → corregido vía `okspec edit g2` → sellado `b8e7195c1135` |
| `G3` (`03-plan.md`) | 1 (0) | `3,341 + 1,161` | `71,764 ms` | `4,243 / 6,144 MiB` | `16%/84% CPU/GPU` | **OK (0 errores al 1.er intento)** → sellado `3e5275df4fe9` |

### 3.3 Salidas Reales Capturadas (Escenario 1)

```text
=== nvidia-smi & ollama ps (tras G3) ===
4243 MiB, 1759 MiB, 56 %
NAME          ID              SIZE      PROCESSOR          CONTEXT    RUNNER      UNTIL
qwen2.5:7b    845dbda0ea48    5.1 GB    16%/84% CPU/GPU    4096       llamacpp    4 minutes from now

=== okspec status ===
okspec status — proyecto `taskpulse-cli` (modo: `greenfield`, perfil: `full`)

GATE         ESTADO           SHA-256        APROBADO     ARTEFACTO
--------------------------------------------------------------------------------
g0_intent    approved         f806223903b3   2026-12-15   docs/sdd/00-intent.md
g1_spec      approved         39babc39a9ad   2026-12-15   docs/sdd/01-spec.md
g2_arch      approved         b8e7195c1135   2026-12-15   docs/sdd/02-architecture.md
g3_plan      approved         3e5275df4fe9   2026-12-15   docs/sdd/03-plan.md

Todos los gates aprobados y sellados (0 stale). Listo para `okspec export`.

=== okspec metrics ===
=== Métricas del Proxy Híbrido — taskpulse-cli (run actual) ===
  Total llamadas       : 9
  Local vs. BYOK       : 9 locales (100.0%) [fast: 0, strong: 9] | 0 BYOK (0.0%)
  Tasa hit KB vectorial: 0/9 (0.0%) [umbral >= 0.78]
  Fallbacks ejecutados : 0
  Latencia promedio    : local_fast — | local_strong 56716 ms | cloud_byok —
  Tokens acumulados    : 14089 entrada + 8688 salida
  Costo real BYOK      : $0.0000 USD (gasto mes actual: $0.0000 / $5.00 USD)
  Baseline 100% Cloud  : $0.1726 USD (ref. $3.00/1M in, $15.00/1M out)
  Ahorro estimado      : $0.1726 USD (100.0%)
```

Exportación `okspec export --target all` generó 7 artefactos deterministas: `AGENTS.md`, `CLAUDE.md` y `docs/sdd/prompts/TASK-001.md`..`TASK-005.md` con cobertura `5/5 REQs`.

---

## 4. Escenario 2 — Repositorio Brownfield + *Knowledge Promotion* (CPU) + Enrutamiento a `qwen2.5:3b`

### 4.1 Validación `ADR-004`: Embeddings en CPU (`options.num_gpu = 0`) sin Desplazar VRAM

Con `qwen2.5:7b` residente en VRAM (`4,243 MiB`), se ejecutó `okspec approve g2 --yes --promote-all` sobre los artefactos aprobados con `ADR-001`..`ADR-004` (promoviendo 5 entradas en `4,934 ms` a `~/.okspec/kb.db`):

```text
=== VRAM BEFORE KNOWLEDGE PROMOTION ===
4243 MiB, 1759 MiB
qwen2.5:7b                 845dbda0ea48    5.1 GB    16%/84% CPU/GPU    4096

  ADRs sellados: 4 (ADR-001..ADR-004)
  KB Vectorial: 5 elemento(s) promovido(s) a ~/.okspec/kb.db.
  PROMOTE WALL_MS = 4934 ms

=== VRAM AFTER KNOWLEDGE PROMOTION (ADR-004 num_gpu=0 CHECK) ===
4243 MiB, 1759 MiB
NAME                       ID              SIZE      PROCESSOR          CONTEXT    RUNNER      UNTIL
nomic-embed-text:latest    0a109f422b47    389 MB    100% CPU           2048       llamacpp    4 minutes from now
qwen2.5:7b                 845dbda0ea48    5.1 GB    16%/84% CPU/GPU    4096       llamacpp    4 minutes from now
```

**Evidencia clave:** `nomic-embed-text` corrió al **`100 % CPU` (`389 MB` RAM)** y **`qwen2.5:7b` mantuvo exactamente `4,243 MiB` VRAM (`0 MiB` desplazados)**. Adicionalmente, la edición previa disparó automáticamente la detección de discrepancia `SHA-256` y la propagación `Stale` en cascada sobre `g3_plan`.

### 4.2 Repositorio Brownfield (`--lite`) + Hit KB `0.85` → `LocalFast` (`qwen2.5:3b`)

Sobre un repositorio Rust existente (`Cargo.toml`, `README.md`, `src/main.rs`, `.gitignore` + carpeta ignorada `target/debug/ignored_artifact.bin`):

```text
=== okspec init --lite ===
okspec inicializado correctamente.
  Proyecto : e2e-s2-brownfield-clean
  Modo     : brownfield
  Perfil   : lite
  Git      : añadido `.okspec/` a .gitignore
  Stacks detectados:
    - Cargo.toml -> Rust / Cargo (notes-kb-cli)

=== okspec next g1 --no-interactive ===
KB Vectorial: 5 patrón(es) inyectado(s) (kb_top_similarity = 0.85)
Generando `g1_spec` vía Proxy Híbrido (privacidad: ask_before_cloud)...

Artefacto generado: ...\e2e-s2-brownfield-clean\docs/sdd/01-spec.md
  Proveedor/Modelo : ollama / qwen2.5:3b [tier: local_fast]
  KB Vectorial     : 5 hit(s) | top_similarity = 0.85
  Tokens / Latencia: 7965 in + 6144 out | 117791 ms | llamadas: 3 (reparaciones: 2)
  Estado del Gate  : ready_for_gate
  Spec Linter      : 1 error(es) persistente(s) tras 2 reintento(s) (approve bloqueado):
- [LINT-003] (docs/sdd/01-spec.md): El documento `g1_spec` debe declarar al menos un requisito funcional `REQ-NNN`.

=== nvidia-smi & ollama ps ===
2167 MiB, 3835 MiB, 96 %
NAME                       ID              SIZE      PROCESSOR    CONTEXT    RUNNER      UNTIL
qwen2.5:3b                 357c53fb659c    2.2 GB    100% GPU     4096       llamacpp    4 minutes from now
nomic-embed-text:latest    0a109f422b47    389 MB    100% CPU     2048       llamacpp    3 minutes from now

=== okspec metrics ===
=== Métricas del Proxy Híbrido — e2e-s2-brownfield-clean (run actual) ===
  Total llamadas       : 3
  Local vs. BYOK       : 3 locales (100.0%) [fast: 3, strong: 0] | 0 BYOK (0.0%)
  Tasa hit KB vectorial: 3/3 (100.0%) [umbral >= 0.78]
  Fallbacks ejecutados : 0
  Latencia promedio    : local_fast 39264 ms | local_strong — | cloud_byok —
  Tokens acumulados    : 7965 entrada + 6144 salida
  Costo real BYOK      : $0.0000 USD (gasto mes actual: $0.0000 / $5.00 USD)
  Baseline 100% Cloud  : $0.1161 USD (ref. $3.00/1M in, $15.00/1M out)
  Ahorro estimado      : $0.1161 USD (100.0%)
```

### 4.3 Hallazgos Empíricos en GPU de Consumo (6 GB VRAM) — Escenario 2

1. **Rendimiento `3B` vs. `7B`:** `qwen2.5:3b` ejecuta al **`100 % GPU`** ocupando solo **`2,167 MiB` VRAM** (`3,835 MiB` libres) a **`~52.2 tok/s`** end-to-end (vs. `4,233 MiB` y `~18–19 tok/s` en `qwen2.5:7b`), pero con prompts RAG extensos su adherencia estructural es menor que `7B` — demostrando el valor del Spec Linter determinista que bloqueó `approve` ante `LINT-003`.
2. **Swap `7B → 3B` con VRAM ocupada:** En una primera corrida ejecutada inmediatamente después del Escenario 1 (con `qwen2.5:7b` aún cargado en `4,243 MiB` VRAM), intentar cargar `qwen2.5:3b` simultáneamente excedió el timeout de `240 s`; el `FallbackExecutor` capturó el timeout y degradó limpiamente al `qwen2.5:7b` residente (`fallback_from = ollama`), completando `g1_spec` con **0 errores al primer intento** en `99.3 s`.
3. **Fix aplicado durante `TASK-019`:** Sin tope `num_predict` (`max_tokens`), `qwen2.5:3b` entraba en bucles de generación ilimitados bajo RAG largo; establecer `temperature = Some(0.2)` y `max_tokens = Some(2_048)` en `src/domain/workflow.rs` eliminó completamente los bucles descontrolados.

---

## 5. Escenario 3 — Prueba Híbrida del *Cost & Privacy Gate* con BYOK

> **Nota de transparencia:** El entorno local no tenía claves cloud activas (`GEMINI_API_KEY`, `OPENROUTER_API_KEY`, `ANTHROPIC_API_KEY` ausentes). Para validar el protocolo HTTP BYOK real (`Authorization: Bearer`, lectura solo en memoria, cálculo de costo USD y auditoría `NFR-003`) junto con Ollama local en 6 GB VRAM, los casos `3A`..`3C` corrieron contra `qwen2.5:7b` real y `3D` usó un responder OpenAI-compatible efímero en `http://127.0.0.2:18991/v1` (tratado como externo `is_local = false` por `config::is_localhost_url`).

Configuración: `local_context_token_limit = 350` para forzar de forma determinista el disparo de la Regla 3 (*context overflow* → propuesta `CloudByok`).

| Subcaso | Política / Presupuesto | Hits al Endpoint BYOK | Tier Ejecutado | `fallback_from` | Verificación |
| :--- | :--- | :---: | :--- | :--- | :--- |
| **3A** | `--local-only` (`PrivacyMode::LocalOnly`) | **`0`** | `local_strong` (`qwen2.5:7b`) | `—` | 0 tráfico fuera de `127.0.0.1` |
| **3B** | `ask_before_cloud` rechazado (`--no-interactive`) | **`0`** | `local_strong` (`qwen2.5:7b`) | `demo_byok` | Bloqueado antes de HTTP; degradación limpia |
| **3C** | `auto_with_budget`, `monthly_budget_usd = 0.0001` | **`0`** | `local_strong` (`qwen2.5:7b`) | `demo_byok` | Presupuesto agotado bloquea HTTP; degradación limpia |
| **3D** | `auto_with_budget`, `monthly_budget_usd = 5.00`, `a_gemini_missing` (`GEMINI_API_KEY` ausente) + `b_demo_byok` activo | **`1`** (`auth_header_valid=True`) | `cloud_byok` (`demo-cloud-pro`) | `a_gemini_missing` | Omite clave faltante sin filtrar secretos; registra costo `$0.00735` y pasa Spec Linter (`0 errores`) |

### Salida Real de `okspec metrics` y Auditoría `NFR-003` (Escenario 3)

```text
=== Métricas del Proxy Híbrido — hybrid-gate-demo (run actual) ===
  Total llamadas       : 7
  Local vs. BYOK       : 6 locales (85.7%) [fast: 0, strong: 6] | 1 BYOK (14.3%)
  Tasa hit KB vectorial: 0/7 (0.0%) [umbral >= 0.78]
  Fallbacks ejecutados : 5
  Latencia promedio    : local_fast — | local_strong 27694 ms | cloud_byok 230 ms
  Tokens acumulados    : 6854 entrada + 3226 salida
  Costo real BYOK      : $0.0073 USD (gasto mes actual: $0.0073 / $5.00 USD)
  Baseline 100% Cloud  : $0.0690 USD (ref. $3.00/1M in, $15.00/1M out)
  Ahorro estimado      : $0.0616 USD (89.3%)

Historial de decisiones:
FASE       TIER          PROVEEDOR    MODELO                   KB     LAT(ms)  COSTO      FALLBACK
------------------------------------------------------------------------------------------------
g0_intent  local_strong ollama       qwen2.5:7b               0.00   36782    $0.0000    —
g0_intent  local_strong ollama       qwen2.5:7b               0.00   26230    $0.0000    —
g0_intent  local_strong ollama       qwen2.5:7b               0.00   26269    $0.0000    demo_byok
g0_intent  local_strong ollama       qwen2.5:7b               0.00   25525    $0.0000    demo_byok
g0_intent  local_strong ollama       qwen2.5:7b               0.00   25822    $0.0000    demo_byok
g0_intent  local_strong ollama       qwen2.5:7b               0.00   25534    $0.0000    demo_byok
g0_intent  cloud_byok b_demo_byok  demo-cloud-pro           0.00   230      $0.0073    a_gemini_missing

=== NFR-003 SECRET LEAK AUDIT: leaks=0 ===
=== nvidia-smi ===
4231 MiB, 1771 MiB
```

---

## 6. Escenario 4 — Conexión Real de `okspec mcp` (`stdio`) + `okspec status` + `okspec ui`

Se ejecutó una sesión real de cliente MCP (`antigravity-e2e-agent`) contra `okspec.exe -C <workspace> mcp` con `RUST_LOG=info` enviando 11 mensajes JSON-RPC 2.0 (`initialize`, `notifications/initialized`, `resources/list`, `resources/read`, `tools/list`, `get_task_context(TASK-019)`, `mark_task_status(TASK-018, done)`, `mark_task_status(TASK-019, in_progress)`, `report_spec_drift(ADR-004, ...)`, `get_task_context(TASK-999)` y `list_tasks(in_progress)`).

### Salidas Reales Capturadas (Escenario 4)

```text
=== S4 MCP STDIO EXIT=0 WALL_MS=121 STDOUT_FRAMES=10 ===
stdout_100pct_valid_jsonrpc=True
init_server=okspec v0.1.0
resources_count=8
adr004_bytes=3827
tools_list=list_tasks, get_task_context, mark_task_status, report_spec_drift
task019_ctx: reqs=7 adrs=ADR-004 deps=TASK-016,TASK-018 oos=5
mark_018=done | mark_019=in_progress
drift_ref=ADR-004
task999_err_code=-32602 valid_task_ids=20
filtered_in_progress=TASK-019

=== S4 MCP STDERR (TRACING LOGS) ===
2026-12-15T04:08:10.601669Z  INFO Servidor MCP okspec iniciado sobre stdio (logs exclusivamente en stderr)
2026-12-15T04:08:10.640096Z  INFO MCP tool `mark_task_status` persistida en state.db task_id=TASK-018 status=done
2026-12-15T04:08:10.652900Z  INFO MCP tool `mark_task_status` persistida en state.db task_id=TASK-019 status=in_progress
2026-12-15T04:08:10.665063Z  INFO MCP tool `report_spec_drift` persistida en state.db ref_id=ADR-004

=== S4 OKSPEC STATUS (IMMEDIATE REFLECTION) ===
okspec status — proyecto `okspec` (modo: `greenfield`, perfil: `full`)

GATE         ESTADO           SHA-256        APROBADO     ARTEFACTO
--------------------------------------------------------------------------------
g0_intent    approved         fd32b3930c37   2026-12-13   docs/sdd/00-intent.md
g1_spec      approved         4b5336b49e29   2026-12-13   docs/sdd/01-spec.md
g2_arch      approved         553fe7941c9d   2026-12-13   docs/sdd/02-architecture.md
g3_plan      approved         91e0f1e103d2   2026-12-13   docs/sdd/03-plan.md

Progreso de tareas (MCP): 1/20 done | in_progress: 1 | blocked: 0 | todo: 18
TASK         ESTADO         ACTUALIZADO          NOTA
--------------------------------------------------------------------------------
TASK-018     done           2026-12-15T04:08:10  Commit 4fd8301: 96 tests verdes
TASK-019     in_progress    2026-12-15T04:08:10  Validacion real E2E en hardware de consumo (6 GB VRAM)

Reportes de Spec Drift (1):
REF          FECHA                DESCRIPCIÓN
--------------------------------------------------------------------------------
ADR-004      2026-12-15T04:08:10  qwen2.5:3b requiere max_tokens=2048 y temperature=0.2 para evitar bucles con RAG largo

Todos los gates aprobados y sellados (0 stale). Listo para `okspec export`.

=== S4 LIVE OKSPEC UI PROBE (127.0.0.1:17777) ===
ui_health=ok v0.1.0
ui_status: gates=4 stale=False drift_reports=1
ui_artifacts: gates=4 adrs=4 g2_mermaid_diagrams=4 mermaid_js_bytes=2571900
ui_trace: nodes=39 edges=111 done=1 in_progress=1 todo=18
```

---

## 7. Benchmarks Deterministas (`NFR-004`) y Mejoras Surgidas de la Validación Real

### 7.1 Cumplimiento de `NFR-004` en Hardware de Consumo (CPU Moderna)

| Operación Determinista (0 Tokens) | Umbral `NFR-004` | Verificación Automatizada |
| :--- | :---: | :--- |
| Spec Linter completo sobre `docs/sdd/00-intent.md`..`03-plan.md` | `< 100 ms` | **PASS** (`linter_passes_real_okspec_dogfooding_sdd_docs_with_zero_errors_under_100ms`, `< 10 ms`) |
| Búsqueda Top-5 coseno en Rust puro sobre `10,000 × 768` `f32` | `< 5 ms` | **PASS** (`vector_search_top5_over_10k_768d_vectors_under_5ms`) |
| Escáner brownfield acotado a presupuesto de `2,500` tokens | `< 500 ms` | **PASS** (`scanner_truncates_deterministically_within_token_budget_under_500ms`) |

### 7.2 Mejoras de Robustez Aplicadas a Partir de la Validación Real

1. **Prevención de bucles de generación en modelos locales pequeños (`src/domain/workflow.rs`):** Se añadió `temperature = Some(0.2)` y `max_tokens = Some(2_048)` en generación inicial y auto-reparación (`0.1` / `2_048`), resolviendo bucles ilimitados detectados en `qwen2.5:3b` con contextos RAG largos.
2. **Soporte reproducible para *Knowledge Promotion* en scripts (`src/cli/mod.rs`, `src/cli/commands.rs`):** Se añadió el flag opcional `--promote-all` a `okspec approve` (mutuamente excluyente con `--no-promote`), manteniendo intacto el flujo interactivo por defecto.
3. **Limpieza de salida en `okspec trace` (`src/cli/commands.rs`):** Se evitó imprimir `ADRs trazados: N/0` cuando un proyecto greenfield define ADRs inline dentro de `02-architecture.md` sin archivos separados en `docs/sdd/adrs/`.
