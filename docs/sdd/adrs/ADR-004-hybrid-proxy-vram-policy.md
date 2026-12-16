---
id: ADR-004
project: okspec
phase: g2_arch
status: approved
derived_from:
  - REQ-007
  - REQ-009
  - NFR-001
  - NFR-003
upstream_hash: c1b39c2d8259239814741026eb20ec2eff70591409efcc8cfd91b9df0c659dff
created_at: 2026-12-13
approved_at: 2026-12-13
---

# ADR-004: Política Local-First Consciente de VRAM (6 GB+), Cost/Privacy Gate y Anti-Thrashing

## Contexto

El perfil de hardware objetivo para inferencia local parte de una **GPU de consumo con 6 GB de VRAM** y **16 GB de RAM** (o Apple Silicon con memoria unificada). En las pruebas de calibración sobre Ollama:
- `qwen2.5:7b` (`Q4_K_M`, 4.7 GB) ocupa `4,219 MiB` de VRAM (`26/29` capas en GPU) y genera a `~27 tokens/s` una vez residente (`load_duration: 20 ms`), pero la carga en frío desde disco tarda `~45 s`.
- Alternar constantemente entre `qwen2.5:3b` y `qwen2.5:7b` o cargar embeddings en VRAM expulsaría capas del modelo principal (*VRAM thrashing*), degradando severamente la experiencia.
- Además, en repositorios `brownfield` privados (`REQ-009`, `NFR-003`), el usuario necesita garantía estricta de que su código no salga a APIs externas sin permiso ni rebase su presupuesto mensual.

## Decisión

Implementar el enrutamiento del Proxy Híbrido con una **política determinista en 4 reglas ordenadas** y controles explícitos de VRAM y privacidad:

1. **Separación VRAM vs. CPU/RAM para embeddings:** Las llamadas a `nomic-embed-text` (`~275 MB`) envían `options.num_gpu = 0` cuando un modelo LLM está configurado para GPU, evitando desplazar `qwen2.5:7b` de la VRAM.
2. **Gestión de `keep_alive` y afinidad de tier:** Enviar `keep_alive = "5m"` (configurable) y mantener afinidad dentro de una misma sesión/bucle de auto-reparación (si `LocalStrong` ya está cargado en GPU para la fase actual, evitar bajar a `LocalFast` si implica expulsar `7B` de VRAM; usar `LocalFast` al inicio de la fase cuando `kb_top_similarity >= 0.78` o en tareas de resumen/triage previas).
3. **Cost & Privacy Gate obligatorio antes de cualquier llamada BYOK:**
   - `local_only` (o flag `--local-only`): bloquea **toda** salida fuera de `127.0.0.1`/`localhost` (incluso ante fallback).
   - `ask_before_cloud` (default): antes de invocar `CloudByok`, muestra proveedor, motivo del escalamiento, resumen de contexto y costo estimado en USD, pidiendo confirmación interactiva (`inquire`); si el usuario niega, degrada limpiamente a `LocalStrong`.
   - `auto_with_budget`: permite escalamiento automático únicamente mientras `spent_this_month_usd + estimated_cost_usd <= monthly_budget_usd`.
4. **Credenciales solo en memoria:** `config.toml` guarda únicamente el **nombre** de la variable de entorno (`api_key_env`), jamás el secreto literal.

## Alternativas Descartadas

1. **Usar un modelo LLM clasificador adicional antes de cada prompt:** En 6 GB de VRAM provocaría *VRAM thrashing* constante al cargar un modelo router de 1.5B antes de cargar `qwen2.5:7b`, añadiendo decenas de segundos de latencia por turno.
2. **Escalamiento silencioso a Cloud sin confirmación:** Riesgo de filtración de código propietario en repos brownfield y consumo imprevisto de saldo de API.

## Consecuencias

- **Positivas:** Comportamiento predecible y auditable (`routing_decisions`), 0 sorpresas de facturación o privacidad, aprovechamiento eficiente de GPUs de 6 GB VRAM sin OOM y métricas claras para demostrar ahorro de costos en portafolio.
- **Negativas:** Las reglas deterministas requieren calibrar bien el umbral `kb_similarity_threshold` (default `0.78`) y el límite de contexto local (default `8,000` tokens) mediante pruebas reales en M2.

## Regla Inviolable para Agentes de Código

> Toda invocación a un proveedor BYOK debe pasar obligatoriamente por `CostPrivacyGuard::check()` verificando `PrivacyMode` y presupuesto mensual. Ninguna clave API puede escribirse en logs, archivos de `docs/sdd/` ni tablas SQLite.
