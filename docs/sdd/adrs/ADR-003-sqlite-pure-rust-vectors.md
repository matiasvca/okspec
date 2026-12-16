---
id: ADR-003
project: okspec
phase: g2_arch
status: approved
derived_from:
  - REQ-008
  - NFR-002
  - NFR-004
upstream_hash: c1b39c2d8259239814741026eb20ec2eff70591409efcc8cfd91b9df0c659dff
created_at: 2026-12-13
approved_at: 2026-12-13
---

# ADR-003: `SQLite` Embebido (`rusqlite bundled`) + Búsqueda Vectorial en Rust Puro sobre `BLOB` `f32`

## Contexto

`okspec` necesita persistencia local para dos propósitos: estado operativo/telemetría por proyecto (`.okspec/state.db`) y una **Base de Conocimiento Vectorial personal** (`~/.okspec/kb.db`, `REQ-008`) que almacene ADRs y patrones promovidos por el usuario junto con sus embeddings de `nomic-embed-text` (`768` dimensiones `f32`). El sistema debe compilar en Windows como un único binario portable sin Docker ni DLLs externas (`NFR-002`) y responder búsquedas vectoriales en `< 5 ms` para hasta `10,000` entradas (`NFR-004`).

## Decisión

1. Usar **`rusqlite` con la feature `bundled`** para compilar SQLite estáticamente dentro de `okspec.exe`, soportando además bases `:memory:` en pruebas unitarias.
2. Almacenar cada vector de embedding (`Vec<f32>`) serializado en little-endian como columna `BLOB` (`embedding_f32`) en la tabla `kb_entries` de `~/.okspec/kb.db` (`768 * 4 = 3,072` bytes por entrada).
3. Ejecutar la búsqueda Top-K calculando la **similitud coseno en Rust puro** en memoria (`src/kb/vector.rs`) sobre las entradas filtradas por ámbito/etiquetas.

## Alternativas Descartadas

1. **Qdrant / Chroma / pgvector vía Docker:** Viola `NFR-002` (añade infraestructura pesada y consumo de RAM en una laptop con 16 GB).
2. **Extensión nativa `sqlite-vec` o `sqlite-vss`:** Requiere compilar/cargar extensiones C dinámicas (`.dll`) en Windows, aumentando la fragilidad del build en un primer proyecto en Rust sin necesidad real para el volumen de datos personal.
3. **LanceDB embebido:** Excelente a gran escala, pero añade un árbol muy pesado de dependencias Arrow/Tokio y tiempos de compilación largos en Rust.

## Consecuencias

- **Positivas:** Cero dependencias externas en tiempo de ejecución, compilación predecible en Windows, pruebas unitarias deterministas de `cosine_similarity` y `f32 <-> BLOB`, y latencia `< 2 ms` para miles de ADRs/specs personales.
- **Negativas:** Es un *exact scan* lineal `O(N * D)`; si una KB creciera a cientos de miles de documentos (fuera del escenario personal de `okspec`), habría que migrar a un índice ANN (ej. HNSW) manteniendo el mismo contrato del módulo `src/kb/`.

## Regla Inviolable para Agentes de Código

> Toda persistencia relacional y vectorial debe usar `rusqlite` con feature `bundled` y almacenamiento de embeddings como `BLOB` little-endian `f32` con similitud coseno en `src/kb/vector.rs`. No introducir Docker, servidores externos ni extensiones nativas `.dll` en SQLite.
