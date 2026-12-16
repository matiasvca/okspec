//! Core SDD domain logic (`ADR-001`): artifacts, YAML frontmatter, traceable IDs,
//! deterministic `SHA-256` hashing, `docs/sdd/lock.json`, and (in upcoming tasks)
//! the HITL state machine, prompts, repair workflow, and multi-agent exporter.
//!
//! Per `ADR-001`, nothing in `src/domain/` prints to `stdout` or calls `inquire`.

pub mod artifact;
pub mod export;
pub mod prompts;
pub mod state_machine;
pub mod workflow;
