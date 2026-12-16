---
id: ADR-002
project: okspec
phase: g2_arch
status: approved
derived_from:
  - REQ-007
  - NFR-002
  - NFR-005
upstream_hash: c1b39c2d8259239814741026eb20ec2eff70591409efcc8cfd91b9df0c659dff
created_at: 2026-12-13
approved_at: 2026-12-13
---

# ADR-002: Enum Dispatch (`ProviderClient`) en lugar de `async dyn Trait` para Proveedores LLM

## Contexto

El Proxy Híbrido (`REQ-007`) debe soportar un conjunto conocido y acotado de protocolos LLM: **Ollama** (`/api/chat`, `/api/embeddings`), **OpenAI-compatible** (LM Studio, OpenRouter, OpenAI, Groq, DeepSeek), **Google Gemini** REST API, **Anthropic** Messages API, más un proveedor **Mock** para pruebas unitarias offline (`NFR-005`). Todos los clientes ejecutan I/O asíncrono sobre `tokio` + `reqwest`.

En Rust, usar trait objects asíncronos (`Box<dyn LlmProvider + Send + Sync>`) requiere `async-trait` o boxing manual de `Pin<Box<dyn Future>>`, genera mensajes de error de lifetimes menos claros para quien empieza en Rust y añade asignaciones en el heap por cada llamada.

## Decisión

Implementar el polimorfismo de proveedores mediante **Enum Dispatch cerrado** (`enum ProviderClient`) en `src/proxy/providers/mod.rs`:

- Variantes: `Ollama(OllamaClient)`, `OpenAiCompat(OpenAiCompatClient)`, `Gemini(GeminiClient)`, `Anthropic(AnthropicClient)` y `Mock(MockClient)` (disponible para tests).
- Todos los clientes HTTP comparten un `reqwest::Client` compilado con **`rustls-tls`** (evitando OpenSSL nativo en Windows, `NFR-002`).
- Cada adaptador traduce el tipo interno `ChatRequest` a su payload HTTP específico y normaliza la respuesta a `ChatResponse` (contenido, tokens de entrada/salida, latencia y razón de finalización).

## Alternativas Descartadas

1. **`dyn LlmProvider` con `async_trait`:** Mayor complejidad de tipos (`Send + Sync + 'static`), boxing de futuros y poca ganancia práctica dado que `okspec` no necesita plugins binarios dinámicos de terceros en tiempo de ejecución.
2. **Delegar todo a una librería externa pesada tipo wrapper multi-LLM:** Oculta el control fino necesario para `keep_alive` de Ollama, métricas exactas por proveedor, circuit breaker y manejo de errores HTTP (`404`, `429`, `401`).

## Consecuencias

- **Positivas:** Zero-cost abstraction, código asíncrono directo (`pub async fn complete`), depuración trivial, compilación exhaustiva con `match` y mocks limpios sin frameworks externos.
- **Negativas:** Añadir un nuevo protocolo nativo requiere agregar una variante al `enum` y recompilar (aceptable porque el adaptador `OpenAiCompat` ya cubre la gran mayoría de proveedores nuevos sin tocar código).

## Regla Inviolable para Agentes de Código

> Todos los proveedores LLM en `src/proxy/providers/` deben despacharse a través de `enum ProviderClient` usando `reqwest` con `rustls-tls`. No introducir `async-trait` ni `Box<dyn LlmProvider>` ni depender de OpenSSL del sistema.
