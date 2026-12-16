---
id: SPEC-001
project: okspec
phase: g1_spec
profile: full
mode: greenfield
status: approved
derived_from:
  - INT-001
  - INT-002
  - INT-003
  - INT-004
upstream_hash: e91d6fcdbd00fa06f619785d418b85c912eeb0717f87701b1246cc85c8e77428
version: 2
created_at: 2026-12-13
approved_at: 2026-12-13
---

# G1 — Especificación Formal de Requisitos: `okspec`

Este documento especifica el comportamiento observable, las historias de usuario en formato **Connextra**, los criterios de aceptación verificables (**Dado / Cuando / Entonces**) y las restricciones de calidad de **`okspec`**, derivados directamente de los objetivos aprobados en `docs/sdd/00-intent.md` (`INT-001`..`INT-004`).

---

## 1. Requisitos Funcionales (`REQ`)

### `REQ-001` — Inicialización, Detección de Modo y Perfiles de Rigor
- **Deriva de:** `INT-001`
- **Milestone:** `M1` | **Prioridad:** `Must`
- **Historia de Usuario:** **Como** desarrollador, **quiero** inicializar el workspace SDD con detección automática de modo (`greenfield` o `brownfield`) y selección de perfil (`--full` o `--lite`), **para** adaptar el nivel de rigor del flujo al tamaño y contexto real de mi proyecto desde el primer comando.
- **Criterios de Aceptación:**
  - **Dado** un directorio vacío (o sin archivos de código/manifiestos), **Cuando** el usuario ejecuta `okspec init`, **Entonces** el CLI detecta `mode = greenfield`, crea `docs/sdd/`, `.okspec/state.db` y `docs/sdd/lock.json` con perfil `full` por defecto.
  - **Dado** un repositorio Git con manifiestos o código fuente (ej. `Cargo.toml`, `package.json`, `pyproject.toml`), **Cuando** el usuario ejecuta `okspec init --profile lite`, **Entonces** el CLI detecta `mode = brownfield`, registra el perfil `lite` (`G1 → G3`) y añade `.okspec/` a `.gitignore` (si no existe ya).
  - **Dado** un proyecto que ya tiene `docs/sdd/lock.json`, **Cuando** el usuario ejecuta `okspec init` sin `--force`, **Entonces** el comando falla de forma segura sin sobrescribir artefactos ni base de datos.

---

### `REQ-002` — Máquina de Estados HITL, Bloqueo SHA-256 y Propagación `Stale`
- **Deriva de:** `INT-001`
- **Milestone:** `M1` | **Prioridad:** `Must`
- **Historia de Usuario:** **Como** desarrollador responsable de la calidad del diseño, **quiero** que cada fase SDD requiera mi aprobación explícita, se selle con hash `SHA-256` e invalide en cascada (`Stale`) las fases posteriores si modifico un documento previo, **para** garantizar que ningún plan ni artefacto avance sobre decisiones no aprobadas o desactualizadas.
- **Criterios de Aceptación:**
  - **Dado** un proyecto en perfil `full` donde `g0_intent` está en estado `Draft` o `ReadyForGate`, **Cuando** el usuario intenta generar `g1_spec`, **Entonces** el motor bloquea la transición e informa que primero debe aprobar `g0_intent` con `okspec approve`.
  - **Dado** un artefacto `g1_spec` en estado `ReadyForGate` que pasó el Spec Linter, **Cuando** el usuario ejecuta `okspec approve`, **Entonces** el motor calcula su hash `SHA-256`, actualiza el frontmatter (`status: approved`), persiste el sello en `docs/sdd/lock.json` y `.okspec/state.db`, y habilita `g2_arch`.
  - **Dado** un proyecto con `g0_intent`, `g1_spec` y `g2_arch` en estado `Approved`, **Cuando** el usuario edita `docs/sdd/00-intent.md` (cambiando su `SHA-256`) y ejecuta `okspec status` o re-aprueba `g0_intent`, **Entonces** el motor detecta la discrepancia de hash y marca automáticamente `g1_spec` y `g2_arch` en cascada como `Stale`.
  - **Dado** un gate en estado `Stale`, **Cuando** el usuario intenta aprobar una fase posterior o exportar `AGENTS.md` sin `--allow-stale`, **Entonces** el CLI bloquea la operación hasta reconciliar las fases `Stale` con `okspec next --refresh`.

---

### `REQ-003` — Flujo CLI Estilo Git e Interacción Conversacional en Gates
- **Deriva de:** `INT-001`, `INT-004`
- **Milestone:** `M1` | **Prioridad:** `Must`
- **Historia de Usuario:** **Como** desarrollador que trabaja desde la terminal, **quiero** operar todo el ciclo SDD con subcomandos estilo Git (`init`, `next`, `review`, `edit`, `approve`, `status`, `trace`, `export`, `metrics`, `ui`, `mcp`), clarificación conversacional en `G0` y edición en `$EDITOR`, **para** iterar rápido sobre los artefactos sin abandonar mi flujo de trabajo habitual.
- **Criterios de Aceptación:**
  - **Dado** un proyecto recién inicializado en `G0`, **Cuando** el usuario ejecuta `okspec next`, **Entonces** el agente hace preguntas de clarificación acotadas sobre problema, restricciones y alcance antes de redactar `docs/sdd/00-intent.md`.
  - **Dado** un artefacto en estado `ReadyForGate`, **Cuando** el usuario ejecuta `okspec edit`, **Entonces** el CLI abre el archivo en `$EDITOR` (o `notepad`/`code` por defecto en Windows) y, al cerrar el editor, vuelve a ejecutar automáticamente el Spec Linter.
  - **Dado** un artefacto con el que el usuario no está conforme, **Cuando** ejecuta `okspec next --feedback "Agregar requisito de rate limiting"`, **Entonces** el agente refina el borrador actual preservando los IDs estables y vuelve a pasar por el Spec Linter.
  - **Dado** un proyecto con varios gates generados, **Cuando** el usuario ejecuta `okspec status` o `okspec trace`, **Entonces** el CLI imprime en tabla legible el estado de cada gate (incluyendo `Stale`), hashes cortos y el árbol de trazabilidad `INT → REQ → ADR → TASK`.

---

### `REQ-004` — Escáner Determinista de Repositorios Brownfield
- **Deriva de:** `INT-001`
- **Milestone:** `M1` | **Prioridad:** `Must`
- **Historia de Usuario:** **Como** desarrollador trabajando en un repositorio existente, **quiero** que `okspec` escanee de forma determinista el stack tecnológico, estructura de directorios y documentación previa respetando `.gitignore` y un límite de tokens, **para** generar especificaciones alineadas al código real sin desperdiciar tokens ni desbordar el contexto de modelos locales.
- **Criterios de Aceptación:**
  - **Dado** un repositorio con `.gitignore`, `node_modules/` o `target/`, **Cuando** corre el escáner brownfield, **Entonces** omite todos los directorios ignorados y binarios sin cargarlos en memoria.
  - **Dado** un repositorio con manifiestos (`Cargo.toml`, `package.json`, `pyproject.toml`, `go.mod`, `pom.xml`), **Cuando** corre el escáner, **Entonces** extrae automáticamente lenguaje, dependencias principales, árbol de carpetas acotado, `README.md` y cualquier ADR existente en `docs/`.
  - **Dado** un repositorio grande (> 500 archivos), **Cuando** el escáner construye el contexto de prompt, **Entonces** trunca deterministamente el resumen al presupuesto configurado de tokens (por defecto `2,500` tokens de contexto de repo) priorizando manifiestos, README y estructura de módulos.

---

### `REQ-005` — Spec Linter Determinista y Auto-Reparación Acotada
- **Deriva de:** `INT-003`
- **Milestone:** `M1` | **Prioridad:** `Must`
- **Historia de Usuario:** **Como** desarrollador que utiliza modelos locales y externos, **quiero** validar automáticamente cada artefacto con un Spec Linter determinista (0 tokens) y un bucle de auto-reparación acotado antes de revisarlo, **para** detectar errores de formato, historias incompletas, referencias rotas o diagramas inválidos sin perder tiempo corrigiéndolos a mano.
- **Criterios de Aceptación:**
  - **Dado** un artefacto Markdown generado o editado manualmente, **Cuando** se ejecuta el Spec Linter, **Entonces** valida deterministamente:
    1. Frontmatter YAML presente y válido (`id`, `phase`, `status`, `upstream_hash` cuando aplique).
    2. IDs únicos con formato válido (`INT-NNN`, `REQ-NNN`, `NFR-NNN`, `ADR-NNN`, `TASK-NNN`).
    3. Estructura **Connextra** obligatoria en cada `REQ` de `G1` (`Como ... quiero ... para ...` o `As a ... I want ... so that ...`, insensible a mayúsculas y formato Markdown en negrita).
    4. Criterios de aceptación en formato `Dado`/`Cuando`/`Entonces` (o `Given`/`When`/`Then`) en cada `REQ` de `G1`.
    5. Sección obligatoria `Out of Scope` (o `Fuera de Alcance`) en `G0` y `G1`.
    6. Cobertura completa de trazabilidad sin referencias rotas ni `REQ` sin cubrir en `G3`.
    7. Bloques ` ```mermaid ` correctamente cerrados con un tipo de diagrama válido.
  - **Dado** un borrador generado por un modelo local `7B` con errores de linter (ej. un `REQ` sin formato Connextra `Como/Quiero/Para`, falta `Out of Scope` o un `TASK-003` apunta a un `REQ-999` inexistente), **Cuando** finaliza la generación, **Entonces** el motor envía únicamente los diagnósticos exactos al LLM hasta un máximo de `2` reintentos de auto-reparación antes de escalar el resultado al humano.
  - **Dado** un borrador que sigue teniendo errores tras `2` reintentos, **Cuando** termina el bucle, **Entonces** el CLI guarda el borrador en disco, muestra la lista exacta de errores con regla y ubicación, y bloquea `okspec approve` hasta que sean corregidos.

---

### `REQ-006` — Artefactos Versionables en Git y Exportador Multi-Agente
- **Deriva de:** `INT-003`
- **Milestone:** `M1` | **Prioridad:** `Must`
- **Historia de Usuario:** **Como** desarrollador que delega la implementación a distintos agentes de código, **quiero** guardar los artefactos SDD en Markdown versionable en Git y exportarlos a formatos de handoff (`AGENTS.md`, `CLAUDE.md`, `prompt-pack`), **para** que cualquier agente reciba reglas inviolables, límites de alcance y contexto focalizado por tarea.
- **Criterios de Aceptación:**
  - **Dado** un flujo con `g3_plan` en estado `Approved`, **Cuando** el usuario ejecuta `okspec export --target agents-md`, **Entonces** se genera `AGENTS.md` (o `CLAUDE.md` con `--target claude-md`) conteniendo contexto clave, reglas inviolables extraídas de los `ADR`, lista explícita de `Out of Scope` y el orden de ejecución de `TASK` con dependencias.
  - **Dado** un flujo con `g3_plan` aprobado, **Cuando** el usuario ejecuta `okspec export --target prompt-pack`, **Entonces** genera un archivo Markdown por tarea en `docs/sdd/prompts/TASK-NNN.md` inyectando únicamente los `REQ` y `ADR` vinculados a esa tarea.

---

### `REQ-007` — Proxy Híbrido Multi-Proveedor (Local + BYOK) con Fallback y Circuit Breaker
- **Deriva de:** `INT-002`
- **Milestone:** `M1` (`Ollama` + `OpenAiCompat`), `M2` (`Gemini` + `Anthropic` + Circuit Breaker) | **Prioridad:** `Must`
- **Historia de Usuario:** **Como** desarrollador que combina modelos locales en mi laptop y APIs externas BYOK, **quiero** que todas las llamadas a LLMs pasen por un Proxy unificado con gestión segura de claves, fallback automático y circuit breaker, **para** trabajar sin acoplarme a un solo proveedor ni interrumpir mi flujo ante caídas o límites de cuota.
- **Criterios de Aceptación:**
  - **Dado** una configuración válida en `~/.okspec/config.toml` con Ollama activo, **Cuando** `okspec` invoca una fase en modo Local-First, **Entonces** realiza la petición HTTP a `http://127.0.0.1:11434/api/chat` enviando `keep_alive` configurado y registrando latencia y tokens.
  - **Dado** un proveedor BYOK configurado con `api_key_env = "GEMINI_API_KEY"` (o `OPENROUTER_API_KEY` / `ANTHROPIC_API_KEY`), **Cuando** el proxy escala a ese proveedor, **Entonces** lee la clave exclusivamente desde la variable de entorno en memoria y nunca la imprime en terminal ni la persiste en `state.db` ni en `docs/sdd/`.
  - **Dado** que el proveedor primario devuelve error de red, timeout o HTTP `429`/`5xx`, **Cuando** existe un proveedor de respaldo permitido por la política de privacidad, **Entonces** el proxy ejecuta fallback automáticamente, registra `fallback_from` en `routing_decisions` y, tras `3` fallos consecutivos, abre el circuit breaker temporalmente durante `60s`.

---

### `REQ-008` — Base de Conocimiento Vectorial Embebida y Knowledge Promotion
- **Deriva de:** `INT-002`
- **Milestone:** `M2` | **Prioridad:** `Must`
- **Historia de Usuario:** **Como** desarrollador que acumula patrones y decisiones de arquitectura a lo largo del tiempo, **quiero** promover selectivamente ADRs y especificaciones aprobadas hacia una base de conocimiento vectorial local en SQLite, **para** reutilizar mi propio conocimiento curado en futuros proyectos y evitar pagar modelos pesados por decisiones ya resueltas.
- **Criterios de Aceptación:**
  - **Dado** un gate `g2_arch` o `g1_spec` recién aprobado con `okspec approve`, **Cuando** termina el sellado `SHA-256`, **Entonces** el CLI pregunta interactivamente qué ADRs o patrones desea promover a la KB global (`~/.okspec/kb.db`) y vectoriza únicamente los seleccionados.
  - **Dado** un borrador rechazado o no aprobado, **Cuando** el usuario ejecuta `okspec next` o `okspec edit`, **Entonces** ningún contenido no aprobado se inserta jamás en `~/.okspec/kb.db`.
  - **Dado** una KB global con al menos un ADR promovido (ej. arquitectura de caché o SQLite), **Cuando** el usuario inicia un segundo proyecto con un problema similar, **Entonces** el motor recupera los Top-K chunks más similares vía similitud coseno (`Vec<f32>` en BLOB), inyecta el contexto recuperado en el prompt y pasa `kb_top_similarity` al Proxy Router.

---

### `REQ-009` — Enrutamiento Inteligente, Cost & Privacy Gate y Telemetría
- **Deriva de:** `INT-002`, `INT-004`
- **Milestone:** `M2` | **Prioridad:** `Must`
- **Historia de Usuario:** **Como** desarrollador preocupado por el costo de APIs, la privacidad de mis repositorios y los 6 GB de VRAM de mi GPU, **quiero** que el Proxy elija dinámicamente entre modelos locales y BYOK aplicando políticas de privacidad, tope de presupuesto y métricas auditables, **para** maximizar el uso local y controlar exactamente cuándo y por qué se escala a la nube.
- **Criterios de Aceptación:**
  - **Dado** una solicitud con `kb_top_similarity >= 0.78` (umbral configurable) o una tarea mecánica de auto-reparación menor, **Cuando** evalúa el router, **Entonces** selecciona `LocalFast` (`qwen2.5:3b`) en lugar de un modelo más pesado y registra la razón exacta en `routing_decisions`.
  - **Dado** un repositorio con flag `--local-only` o `privacy_mode = "local_only"`, **Cuando** una tarea excede la complejidad o contexto recomendado para local, **Entonces** el proxy **nunca** invoca ningún proveedor BYOK; en su lugar advierte al usuario y usa `LocalStrong` o solicita acotar el contexto.
  - **Dado** `privacy_mode = "ask_before_cloud"`, **Cuando** el router propone escalar a `CloudByok`, **Entonces** muestra en terminal el motivo, el proveedor destino, un resumen del contexto saliente y el costo estimado en USD, requiriendo confirmación explícita antes de enviar la petición (si el usuario rechaza, cae a `LocalStrong`).
  - **Dado** un presupuesto mensual configurado (`monthly_budget_usd`), **Cuando** el gasto acumulado del mes en `routing_decisions` alcanza o superaría ese tope, **Entonces** bloquea el escalamiento a BYOK e informa claramente al usuario.
  - **Dado** uno o más runs completados, **Cuando** el usuario ejecuta `okspec metrics`, **Entonces** muestra un resumen con: porcentaje de llamadas locales vs. BYOK, tasa de hit de KB vectorial, latencia promedio por tier, costo real BYOK y ahorro estimado frente a ejecutar todo en cloud.

---

### `REQ-010` — Visor Web Local Embebido (`okspec ui`)
- **Deriva de:** `INT-004`
- **Milestone:** `M3` | **Prioridad:** `Should`
- **Historia de Usuario:** **Como** desarrollador revisando arquitectura y decisiones del Proxy, **quiero** abrir un visor web local embebido en el propio binario con `okspec ui`, **para** inspeccionar visualmente diagramas Mermaid, el grafo de trazabilidad y la telemetría de ahorro sin instalar Node.js ni servicios externos.
- **Criterios de Aceptación:**
  - **Dado** un proyecto inicializado con `okspec`, **Cuando** el usuario ejecuta `okspec ui`, **Entonces** el binario inicia un servidor en `127.0.0.1:<puerto>` (por defecto `7777`, o `--port`), abre la URL en el navegador predeterminado y sirve la UI sin requerir Node.js ni archivos externos en disco.
  - **Dado** `docs/sdd/02-architecture.md` con uno o más bloques ` ```mermaid `, **Cuando** el usuario abre la vista de Arquitectura en el visor web, **Entonces** los diagramas Mermaid se renderizan visualmente junto con el estado de cada gate (`approved`, `ready`, `stale`).
  - **Dado** datos de trazabilidad y telemetría en `.okspec/state.db`, **Cuando** el usuario abre las pestañas de Grafo y Métricas, **Entonces** visualiza las conexiones `INT → REQ → ADR → TASK` (resaltando nodos `stale`) y la distribución de decisiones del Proxy (Local Fast / Local Strong / BYOK, hits KB y costo).

---

### `REQ-011` — MCP Server Embebido con Tracking Ligero de Tareas (`okspec mcp`)
- **Deriva de:** `INT-003`
- **Milestone:** `M4` | **Prioridad:** `Must`
- **Historia de Usuario:** **Como** desarrollador que integra `okspec` con agentes de código (Antigravity, Claude Code, Cursor), **quiero** exponer specs, ADRs y tareas mediante un MCP Server local sobre `stdio` con herramientas de seguimiento ligero de progreso y reporte de desviaciones, **para** que el agente obtenga contexto exacto por tarea y mantenga actualizado el estado del plan sin que `okspec` toque el código fuente.
- **Criterios de Aceptación:**
  - **Dado** un cliente MCP (Antigravity, Claude Code, Cursor) conectado a `okspec mcp`, **Cuando** solicita `resources/list` y `resources/read`, **Entonces** expone en solo lectura `okspec://intent`, `okspec://spec`, `okspec://architecture`, `okspec://adrs/{id}` y `okspec://plan`.
  - **Dado** una llamada MCP a `get_task_context(task_id)`, **Cuando** `TASK-001` existe en `03-plan.md`, **Entonces** el servidor devuelve un paquete focalizado que incluye la definición de `TASK-001`, sus dependencias y **únicamente** los `REQ` y `ADR` vinculados a ella (más la lista `Out of Scope`).
  - **Dado** una llamada MCP a `mark_task_status(task_id, status, note)` o `report_spec_drift(ref_id, description)`, **Cuando** los parámetros son válidos (`todo | in_progress | done | blocked`), **Entonces** el servidor persiste el cambio en `task_progress` dentro de `.okspec/state.db` y se refleja inmediatamente en `okspec status` y `okspec ui`.
  - **Dado** cualquier operación interna, error o log de `tracing` durante `okspec mcp`, **Cuando** se emite salida de diagnóstico, **Entonces** el 100 % de los logs se escribe exclusivamente en `stderr`, manteniendo `stdout` estrictamente reservado para frames JSON-RPC 2.0 válidos.

---

## 2. Requisitos No Funcionales (`NFR`)

- **`NFR-001` — Eficiencia en Hardware Local (6 GB+ VRAM):** El flujo `G0 → G3` debe operar de forma estable con `nomic-embed-text` (CPU/RAM), `qwen2.5:3b` y `qwen2.5:7b` (`Q4_K_M`) sin superar el presupuesto disponible de 6 GB VRAM ni desencadenar errores OOM; debe minimizar cambios de modelo agrupando tareas del mismo tier y usando `keep_alive`.
- **`NFR-002` — Binario Único y Portabilidad en Windows:** Compila con `cargo build --release` en un solo archivo `okspec.exe` sin requerir Docker, servidores de base de datos, OpenSSL externo (`reqwest` con `rustls-tls`), librerías SQLite externas (`rusqlite` `bundled`) ni toolchain de Node.js.
- **`NFR-003` — Seguridad de Credenciales y Privacidad:** Las claves BYOK jamás se guardan en el repositorio Git ni en `state.db`/`kb.db`; se leen desde variables de entorno referenciadas en `~/.okspec/config.toml`. En modo `local_only`, cero tráfico HTTP sale fuera de `127.0.0.1`/`localhost`.
- **`NFR-004` — Rendimiento Determinista:** En hardware de consumo moderno (`8+` hilos CPU):
  - Ejecución completa del Spec Linter: `< 100 ms`.
  - Búsqueda por similitud coseno sobre `10,000` embeddings de `768` dimensiones: `< 5 ms`.
  - Escaneo brownfield de un repositorio de hasta `2,000` archivos: `< 500 ms`.
- **`NFR-005` — Calidad de Código y Testabilidad sin Red:** Los módulos de dominio (`state_machine`, `linter`, `vector`, `router`, `scanner`, `storage`, `mcp`) deben contar con pruebas automatizadas ejecutables con `cargo test` completamente offline mediante proveedores mock y SQLite `:memory:`.

---

## 3. Matriz de Casos Borde y Manejo de Excepciones

| Escenario / Excepción | Comportamiento Esperado |
| :--- | :--- |
| **Ollama no está ejecutándose** | Error claro y accionable (`"No se pudo conectar a Ollama en http://127.0.0.1:11434"`); si hay fallback BYOK permitido por política, ofrecer escalamiento vía Cost Gate. |
| **Modelo Ollama configurado no descargado** | Detectar HTTP `404` de Ollama y sugerir el comando exacto `ollama pull <modelo>`. |
| **API Key BYOK ausente o HTTP `401`/`403`** | Fallar con mensaje indicando el nombre de la variable de entorno faltante (sin imprimir secretos) y ofrecer fallback a `LocalStrong`. |
| **Rate limit (`429`) o timeout de proveedor** | Reintento corto con backoff exponencial (máx. 1) → fallback al siguiente proveedor permitido → abrir circuit breaker tras 3 fallos consecutivos. |
| **Presupuesto mensual BYOK agotado** | Bloquear escalamiento cloud antes de emitir request y sugerir continuar en modo `--local-only` o ajustar `monthly_budget_usd`. |
| **Edición manual de un Markdown fuera de `okspec`** | Al ejecutar `status`, `approve`, `export` o `next`, recalcular `SHA-256`; si un gate aprobado cambió, marcarlo `Draft`/`Modified` y propagar `Stale` a gates downstream. |
| **LLM devuelve Markdown sin frontmatter, sin Connextra o con Mermaid roto** | El Spec Linter captura los errores exactos (regla + línea/ID) y dispara hasta `2` intentos de auto-reparación; si persisten, bloquea `approve` y los muestra al humano. |
| **KB vectorial vacía (primer proyecto)** | `kb_top_similarity = 0.0` sin error; el router evalúa directamente política por fase, contexto y privacidad. |
| **Solicitud MCP con `task_id` inexistente** | Retornar error JSON-RPC estructurado con código estándar y lista de `task_id` válidos, sin cerrar el proceso ni contaminar `stdout`. |

---

## 4. Fuera de Alcance (Out of Scope)

En total consistencia con `docs/sdd/00-intent.md`:
- Generación, modificación o refactorización automática de código fuente de la aplicación destino.
- Despliegue en nube, aprovisionamiento de infraestructura (Azure/AWS/Terraform) o pipelines CI/CD.
- Gestión multi-usuario, cuentas corporativas, RBAC o edición colaborativa en tiempo real vía servidor remoto.
- Fine-tuning o entrenamiento de modelos locales.
- Auditoría automática de `git diff` contra ADRs post-implementación (reservado para una posible v2).

---

## 5. Matriz de Trazabilidad (`INT → REQ / NFR`)

| Objetivo (`G0`) | Requisitos Funcionales y No Funcionales Cubiertos |
| :--- | :--- |
| **`INT-001`** (Rigor SDD + HOTL) | `REQ-001`, `REQ-002`, `REQ-003`, `REQ-004`, `NFR-005` |
| **`INT-002`** (Proxy Híbrido + KB Vectorial) | `REQ-007`, `REQ-008`, `REQ-009`, `NFR-001`, `NFR-003`, `NFR-004` |
| **`INT-003`** (Spec Linter + Export & MCP) | `REQ-005`, `REQ-006`, `REQ-011`, `NFR-004`, `NFR-005` |
| **`INT-004`** (CLI + Visor `axum` en 1 binario Rust) | `REQ-003`, `REQ-009`, `REQ-010`, `NFR-002`, `NFR-004` |
