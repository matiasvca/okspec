---
id: INT-001
project: okspec
phase: g0_intent
profile: full
mode: greenfield
status: approved
version: 1
created_at: 2026-12-13
approved_at: 2026-12-13
---

# G0 — Intención de Iniciativa: `okspec`

## 1. Problema y Contexto

En el desarrollo de software asistido por IA actual, los agentes de código (Antigravity, Claude Code, Cursor, Codex) alcanzan resultados sobresalientes cuando reciben especificaciones claras, decisiones de arquitectura documentadas (ADRs), contratos verificables y un plan de tareas acotado. Sin embargo, cuando se trabaja a partir de prompts ambiguos, producen deuda técnica, inconsistencias arquitectónicas y soluciones fuera de alcance.

Al mismo tiempo, mantener rigor en el ciclo de pre-código (Intención → Especificación → Arquitectura → Plan) con trazabilidad, aprobación humana y reutilización del conocimiento entre proyectos suele percibirse como burocrático o depender de plataformas cloud/enterprise costosas.

**`okspec`** busca resolver este problema con una herramienta personal, local-first y de código abierto escrita en Rust que combina **Spec-Driven Development (SDD)**, puertas **Human-on-the-Loop (HOTL)** y un **Proxy Híbrido de modelos de IA** optimizado para hardware de consumo.

---

## 2. Objetivos Principales (Trazabilidad Raíz)

- **`INT-001` — Rigor SDD con control humano (HOTL):** Proveer un flujo de pre-código estructurado (`G0 Intent → G1 Spec → G2 Architecture & ADRs → G3 Plan`) con perfiles `--full` y `--lite`, donde cada fase requiere aprobación humana explícita, queda bloqueada mediante hash `SHA-256` y propaga el estado `stale` si se edita una fase previa.
- **`INT-002` — Proxy Híbrido Local-First y Memoria Vectorial curada:** Enrutar inteligentemente cada solicitud entre modelos locales (Ollama/LM Studio) y proveedores externos BYOK (OpenAI-compatible, Google Gemini, Anthropic Claude), consultando una base vectorial SQLite embebida con *Knowledge Promotion* humano y un *Cost & Privacy Gate* configurable.
- **`INT-003` — Calidad determinista e integración nativa con agentes de código:** Garantizar artefactos Markdown limpios, trazables (`INT → REQ → ADR → TASK`) y válidos mediante un *Spec Linter* determinista (0 tokens) antes de cada gate, entregándolos tanto en archivos versionables en Git como mediante un **MCP Server embebido (`stdio`)** con tracking ligero de tareas.
- **`INT-004` — Observabilidad y experiencia de desarrollador en un único binario Rust:** Ofrecer un CLI ergonómico estilo Git junto con un **Visor Web local embebido (`axum`)** para renderizar diagramas Mermaid, inspeccionar el grafo de trazabilidad y auditar métricas de ahorro de tokens, latencia y decisiones del Proxy, sin requerir Docker ni Node.js.

---

## 3. Usuarios y Escenarios de Uso

- **Usuario principal:** Desarrollador individual (uso diario en proyectos personales, académicos y de portafolio) que combina herramientas de IA locales y agentes de código modernos.
- **Escenario A (Greenfield):** Iniciar una idea o proyecto desde cero en un directorio vacío, pasando de un brief conversacional a especificaciones, ADRs, diagramas Mermaid y un plan ejecutable.
- **Escenario B (Brownfield):** Ejecutar `okspec` dentro de un repositorio Git existente para diseñar una nueva feature o refactor respetando el stack, convenciones y ADRs previos del repositorio.
- **Escenario C (Portafolio / Entrevistas de System Design):** Demostrar patrones reales de ingeniería (máquina de estados, arquitectura hexagonal, proxy router con circuit breaker, búsqueda vectorial embebida, MCP y observabilidad) con métricas reales reproducibles.

---

## 4. Restricciones Técnicas y Operativas

1. **Hardware objetivo (Local-First real):**
   - GPU recomendada (modo local): GPU de consumo con **6 GB+ VRAM** (presupuesto seguro de inferencia ~4.8–5.2 GB) o Apple Silicon con memoria unificada.
   - RAM: 16 GB (15.2 GB utilizables).
   - CPU recomendada: procesador moderno de 64-bit (`8+` hilos, Windows / Linux / macOS).
   - Debe evitar *VRAM thrashing* (recargas innecesarias entre modelos locales de 3B y 7B) y mantener embeddings ligeros sin expulsar el modelo principal.
2. **Cero infraestructura pesada:** Todo el runtime de `okspec` debe compilarse en un único binario Rust (`.exe` en Windows) con `SQLite` embebido (`rusqlite bundled`) y assets web embebidos (`include_str!`), sin Docker, servidores externos ni build de Node.js.
3. **Privacidad en repositorios brownfield:** Nunca enviar código o contexto de un repositorio privado a APIs externas sin cumplir la política configurada (`--local-only`, `ask_before_cloud` o `auto_with_budget`).
4. **Curva de aprendizaje en Rust:** Primer proyecto serio en Rust del autor; la arquitectura debe ser idiomática, modular y mantenible (un solo crate organizado en módulos, *enum dispatch* en lugar de `async dyn Trait` complejo y búsqueda coseno en Rust puro sobre SQLite).

---

## 5. Indicadores de Éxito (Meta v1.0)

| Indicador | Meta | Cómo se mide |
| :--- | :--- | :--- |
| **Cobertura determinista de calidad** | 100 % de gates aprobados pasan el Spec Linter sin errores críticos | Reporte del Spec Linter y `lock.json` |
| **Eficiencia Local-First** | >= 70 % de llamadas en sesiones típicas resueltas con modelos locales (Tier 1 / Tier 2) | Tabla `routing_decisions` y comando `okspec metrics` |
| **Reutilización de conocimiento** | Hit demostrable en KB vectorial (`similarity >= 0.78`) al reutilizar ADRs promovidos en un segundo proyecto | Telemetría del Proxy y prueba brownfield/reuso |
| **Operación estable en 6 GB VRAM** | Flujo completo `G0 → G3` ejecutado en Ollama (`nomic-embed-text` + `qwen2.5:3b` + `qwen2.5:7b`) sin OOM | Validación manual con `nvidia-smi` y `ollama ps` |
| **Interoperabilidad real con agentes** | Al menos un agente de código consume `get_task_context` y actualiza `mark_task_status` vía `okspec mcp` | Prueba end-to-end sobre un mini-proyecto |

---

## 6. Alcance por Hitos (Resumen)

- **Milestone 1 (MVP usable):** Core SDD (`G0..G3`, `--full`/`--lite`, hashes `SHA-256`, `stale`), Repo Scanner (greenfield/brownfield), Spec Linter + auto-repair acotado, Proxy básico (`Ollama` + `OpenAiCompat`) y CLI completo (`init`, `next`, `review`, `edit`, `approve`, `status`, `trace`, `export`).
- **Milestone 2 (Proxy Inteligente + KB + BYOK completo):** Base vectorial SQLite global + *Knowledge Promotion*, adaptadores nativos `Gemini` y `Anthropic`, *Cost & Privacy Gate*, presupuesto mensual, circuit breaker y `okspec metrics`.
- **Milestone 3 (Visor Web Embebido):** `okspec ui` con `axum` para diagramas Mermaid renderizados, grafo visual `INT → REQ → ADR → TASK` y dashboard de telemetría.
- **Milestone 4 (MCP Server + Portafolio):** `okspec mcp` (`stdio` con resources + tools de tracking ligero/drift), benchmark reproducible en hardware de consumo (6 GB VRAM) y documentación de portafolio.

---

## 7. Fuera de Alcance (Out of Scope)

Para mantener `okspec` enfocado, terminable y útil en el día a día, los siguientes elementos quedan **explícitamente fuera de alcance**:

- **No es un agente generador de código ni un IDE:** `okspec` produce especificaciones, ADRs, diagramas y planes ejecutables; la escritura y edición de código fuente se delega al desarrollador o a agentes de código externos.
- **No ejecuta despliegues, infraestructura cloud ni pipelines CI/CD:** No incluye etapas de liberación/operación en la nube (Azure/AWS/Docker).
- **No es un SaaS multi-usuario ni colaborativo en tiempo real:** No implementa autenticación corporativa, roles RBAC ni sincronización multi-tenant (la colaboración natural ocurre vía Git sobre `docs/sdd/`).
- **No realiza entrenamiento ni fine-tuning de modelos:** La personalización ocurre mediante RAG sobre la KB vectorial curada y plantillas de prompts.
- **No realiza auditoría automática de `git diff` post-código en v1.0:** El seguimiento tras `G3` se limita a tracking ligero de tareas y reportes explícitos de *spec drift* vía MCP (una auditoría automática sobre diffs queda como posible extensión futura v2).

---

## 8. Supuestos y Riesgos Iniciales

1. **Calidad variable en modelos locales 7B–8B:** Los modelos cuantizados `Q4_K_M` pueden omitir campos YAML o referencias de trazabilidad. *Mitigación:* prompts muy estructurados + Spec Linter determinista en Rust con hasta 2 reintentos de auto-reparación antes de pasar al humano.
2. **Latencia por cambio de modelo en 6 GB VRAM:** Alternar frecuentemente entre `3b` y `7b` degrada la experiencia. *Mitigación:* mantener embeddings en CPU/RAM, agrupar tareas por tier y controlar `keep_alive` en Ollama.
3. **Dependencias nativas en Windows (OpenSSL / C libs):** Pueden frenar la compilación en Rust. *Mitigación:* usar `reqwest` con `rustls-tls` y `rusqlite` con feature `bundled` desde el día 1.
