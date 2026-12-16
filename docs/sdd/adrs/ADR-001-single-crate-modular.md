---
id: ADR-001
project: okspec
phase: g2_arch
status: approved
derived_from:
  - REQ-001
  - REQ-003
  - REQ-010
  - REQ-011
  - NFR-002
  - NFR-005
upstream_hash: c1b39c2d8259239814741026eb20ec2eff70591409efcc8cfd91b9df0c659dff
created_at: 2026-12-13
approved_at: 2026-12-13
---

# ADR-001: Monolito Modular Single-Crate con Arquitectura Hexagonal Pragmática

## Contexto

`okspec` es el primer proyecto serio en Rust del autor y debe exponer tres interfaces distintas sobre el mismo núcleo SDD: un CLI interactivo (`clap`), un visor web local embebido (`axum`) y un servidor MCP sobre `stdio`. Al mismo tiempo, debe compilar en un único binario `okspec.exe` en Windows (`NFR-002`) y mantenerse fácil de testear (`NFR-005`) y refactorizar.

## Decisión

Estructurar `okspec` como un **único crate binario/librería (`src/lib.rs` + `src/main.rs`)** con módulos estrictamente desacoplados por responsabilidad (`domain`, `scanner`, `linter`, `proxy`, `kb`, `storage`, `cli`, `web`, `mcp`), aplicando la regla de dependencia hexagonal:

- Los adaptadores de entrada (`cli`, `web`, `mcp`) dependen de los módulos del núcleo (`domain`, `proxy`, `kb`, `linter`, `storage`).
- Los módulos del núcleo **nunca** importan tipos de `cli`, `web` ni `mcp` (ni escriben a `stdout` con `println!`).
- Exponer `src/lib.rs` permite que `tests/` ejecute pruebas de integración limpias sobre la API interna sin duplicar código.

## Alternativas Descartadas

1. **Cargo Workspace multi-crate desde el día 1 (`okspec-core`, `okspec-proxy`, `okspec-cli`, `okspec-web`, `okspec-mcp`):** Añade fricción innecesaria de visibilidad entre crates, versiones de dependencias y boilerplate de errores para un primer proyecto en Rust, sin aportar beneficios reales en v0.1–v1.0.
2. **Arquitectura plana orientada a comandos CLI:** Mezclaría lógica de máquina de estados y formateo de terminal, dificultando reutilizar el núcleo desde `axum` (`REQ-010`) y `mcp` (`REQ-011`).

## Consecuencias

- **Positivas:** Compilación rápida y simple (`cargo build` / `cargo test`), un único ejecutable, separación limpia que se puede explicar en entrevistas de *System Design* y extraer a Cargo workspace en el futuro si se requiere.
- **Negativas:** La disciplina de límites entre módulos depende de convenciones claras (revisables en code review) y no de fronteras de compilación entre crates separados.

## Regla Inviolable para Agentes de Código

> Ningún módulo fuera de `src/cli/` puede usar `println!` o `inquire` directamente, y ningún módulo fuera de `src/mcp/` puede escribir en `stdout` durante el modo MCP. Toda lógica de negocio vive en `src/domain/`, `src/linter/`, `src/proxy/`, `src/kb/` o `src/scanner/` y devuelve tipos propios o `Result<T, OkspecError>`.
