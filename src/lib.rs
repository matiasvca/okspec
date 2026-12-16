//! `okspec` — Local-First Agentic Spec-Driven Development (SDD) Workbench.
//!
//! Structured as a single-crate modular monolith following a pragmatic hexagonal
//! architecture (`ADR-001`):
//! - Core modules (`config`, `error`, and upcoming `domain`, `storage`, `scanner`,
//!   `linter`, `proxy`, `kb`) never print directly to `stdout` and never depend on
//!   terminal prompts, HTTP web handlers, or MCP stdio transport.
//! - Input adapters (`cli`, `web`, `mcp`) live at the boundary and call into the core.

pub mod cli;
pub mod config;
pub mod domain;
pub mod error;
pub mod kb;
pub mod linter;
pub mod mcp;
pub mod proxy;
pub mod scanner;
pub mod storage;
pub mod web;
