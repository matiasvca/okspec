# `okspec`

[![Rust](https://img.shields.io/badge/Rust-Edition%202024%20(1.85%2B)-orange?logo=rust)](https://www.rust-lang.org/)
[![SDD](https://img.shields.io/badge/SDD-Spec--Driven%20Development-8B5CF6)](#the-problem-it-solves)
[![CLI](https://img.shields.io/badge/CLI-Single%20Binary%20%2B%20MCP-475569)](#installation--quick-start)
[![License: MIT](https://img.shields.io/badge/License-MIT-green.svg)](LICENSE)

**`okspec`** is a CLI workbench, embedded offline web viewer (`axum`), and **MCP server (`stdio`)** compiled into a **single standalone Rust binary** that governs the entire pre-code **Spec-Driven Development (SDD)** lifecycle before a single line of application code is written:

> **Intent (`G0`) → Formal Spec (`G1`) → Architecture & ADRs (`G2`) → Atomic Plan (`G3`) → Handoff (`AGENTS.md` / `CLAUDE.md` / `prompt-pack` / MCP)**
> https://github.com/user-attachments/assets/94e8adf7-0107-4983-a3bd-55f29f5a1c05

---

## The Problem It Solves

Modern coding agents (**Antigravity**, **Claude Code**, **Cursor**, **Codex**) produce outstanding results when given verifiable specifications, explicit Architecture Decision Records (ADRs), and well-scoped atomic tasks — but when fed ambiguous prompts they introduce technical debt, architectural drift, and out-of-scope changes.

Keeping pre-code rigor usually breaks down for three reasons:
1. **Manual friction:** writing and keeping specs, ADRs, diagrams, and execution plans synchronized with end-to-end traceability takes too long.
2. **Format hallucinations & drift:** small local LLMs can omit acceptance criteria, break ID references, or ignore upstream edits.
3. **Cloud cost & privacy:** sending private brownfield repositories or every design iteration to remote APIs drives up cost and exposes proprietary code.

**`okspec`** solves all three with:
- **Human-on-the-Loop (HOTL) gates** cryptographically sealed with **`SHA-256`** in `docs/sdd/lock.json` and automatic cascading **`Stale`** invalidation whenever an upstream artifact changes.
- **Deterministic Spec Linter (0 tokens, `< 10 ms`)** enforcing 7 rules (`LINT-001`..`LINT-007`: YAML frontmatter, unique IDs, **Connextra** user stories, `Given/When/Then` acceptance criteria, `Out of Scope`, `INT → REQ → ADR → TASK` referential integrity, and Mermaid syntax) coupled to a **bounded auto-repair loop (`<= 2` retries)**.
- **Local-First Hybrid LLM Proxy + Embedded SQLite Vector KB** (`~/.okspec/kb.db`) tailored for **6 GB+ VRAM** (`nomic-embed-text` on CPU, `qwen2.5:3b` and `qwen2.5:7b` on GPU), with human-curated *Knowledge Promotion*, **Circuit Breaker**, graceful fallback, and a strict **Cost & Privacy Gate**.
- **Native multi-agent delivery:** deterministic export (`AGENTS.md`, `CLAUDE.md`, `docs/sdd/prompts/TASK-NNN.md`) + **embedded MCP Server (`okspec mcp`)** with focused per-task context and lightweight progress / *spec drift* tracking.

---

## Installation & Quick Start

### Option A — Download Prebuilt Binary (Windows, Linux, macOS)
Download the latest archive for your OS from **GitHub Releases**, extract `okspec` (or `okspec.exe`), and add it to your `PATH`. No Rust, Node.js, or Docker required.

### Option B — Install with Cargo (Rust 1.85+ / Edition 2024)

```bash
cargo install --git https://github.com/matiasvca/okspec
```

Or build from source:

```bash
git clone https://github.com/matiasvca/okspec.git
cd okspec
cargo build --release
# Standalone binary generated at target/release/okspec (or okspec.exe on Windows)
```

### Optional Local Models (Ollama)
For *Local-First* mode, install [Ollama](https://ollama.com/) and pull the recommended models:

```bash
ollama pull qwen2.5:7b
ollama pull qwen2.5:3b
ollama pull nomic-embed-text
```

### Configuration (`okspec model` / `okspec config`)
Configure providers, models, privacy mode, and monthly budget interactively right from the terminal — no manual TOML editing required:

```bash
okspec model          # Interactive arrow-key selector (Ollama, LM Studio, Gemini, Claude, OpenRouter, OpenAI)
okspec config         # Full interactive configuration wizard
okspec config show    # Inspect active provider, models, and BYOK env var status
okspec config privacy # Adjust local_only / ask_before_cloud / auto_with_budget and USD budget
okspec config reset   # Restore Local-First defaults
```

Settings are saved to `~/.okspec/config.toml` (Linux/macOS) or `%USERPROFILE%\.okspec\config.toml` (Windows); see [`config.example.toml`](config.example.toml) for reference.

> **Security (`ADR-004` / `NFR-003`):** never store literal API keys in `config.toml`; specify only the environment variable **name** in `api_key_env` (e.g. `GEMINI_API_KEY`, `OPENROUTER_API_KEY`, `ANTHROPIC_API_KEY`).

### Daily Pre-Code Workflow (Git-Style CLI)

```bash
# 0. Show welcome banner & quick command overview
okspec

# 1. Initialize workspace (auto-detects greenfield/brownfield and updates .gitignore)
okspec init --name my-project               # Full profile (G0 -> G1 -> G2 -> G3)
okspec init --lite                          # Lite profile (G1 -> G3) for quick features

# 2. Advance gate by gate with deterministic Spec Linter & bounded auto-repair (<= 2 retries)
okspec next                                 # Conversational G0 clarification + draft
okspec next --local-only                    # Strict guarantee: 0 traffic outside 127.0.0.1
okspec next --feedback "Add rate limiting"  # Refine draft while preserving stable IDs

# 3. Review, edit in $EDITOR (auto re-lint on close), and seal with SHA-256
okspec review
okspec edit
okspec ok                                   # Seals SHA-256 and offers Knowledge Promotion to kb.db

# 4. Inspect status, traceability, telemetry, and reconcile Stale gates
okspec status
okspec trace
okspec metrics
okspec next g2 --refresh                    # Reconciles a Stale gate after upstream edits

# 5. Export multi-agent handoff and launch the offline Web Viewer
okspec export --target all                  # Generates AGENTS.md, CLAUDE.md, and docs/sdd/prompts/TASK-*.md
okspec ui --port 7777                       # Opens 100% offline terminal-themed viewer on http://127.0.0.1:7777
```

---

## Real Output Previews (CLI, `okspec ui`, and MCP)

### `okspec status` & `okspec trace`

```text
$ okspec status
okspec status — project `okspec` (mode: `greenfield`, profile: `full`)

GATE         STATUS           SHA-256        APPROVED     ARTIFACT
--------------------------------------------------------------------------------
g0_intent    approved         e91d6fcdbd00   2026-12-13   docs/sdd/00-intent.md
g1_spec      approved         c1b39c2d8259   2026-12-13   docs/sdd/01-spec.md
g2_arch      approved         8f9031599992   2026-12-13   docs/sdd/02-architecture.md
g3_plan      approved         fd927917ca0a   2026-12-13   docs/sdd/03-plan.md

All gates approved and sealed (0 stale). Ready for `okspec export`.
```

```text
$ okspec trace
okspec trace — traceability graph `INT → REQ → ADR → TASK` (okspec)

INT-001
  └─ REQ-001 -> ADRs: [ADR-001] -> TASKs: [TASK-001, TASK-004, TASK-005, TASK-010, TASK-019]
  └─ REQ-002 -> ADRs: [—] -> TASKs: [TASK-002, TASK-003, TASK-004, TASK-010]
  └─ REQ-003 -> ADRs: [ADR-001] -> TASKs: [TASK-008, TASK-010]
  └─ REQ-004 -> ADRs: [—] -> TASKs: [TASK-005, TASK-019]
INT-002
  └─ REQ-007 -> ADRs: [ADR-002, ADR-004] -> TASKs: [TASK-001, TASK-007, TASK-013, TASK-019]
  └─ REQ-008 -> ADRs: [ADR-003] -> TASKs: [TASK-011, TASK-012, TASK-019]
  └─ REQ-009 -> ADRs: [ADR-004] -> TASKs: [TASK-014, TASK-019, TASK-020]
...

Traceability summary:
  Declared REQs : 11
  Covered REQs  : 11/11
  Sealed ADRs   : 4
  Planned TASKs : 20
  Traced ADRs   : 4/4
```

### `okspec metrics` (Hybrid Routing Telemetry)

```text
=== Hybrid Proxy Metrics — hybrid-gate-demo (current run) ===
  Total calls         : 7
  Local vs. BYOK      : 6 local (85.7%) [fast: 0, strong: 6] | 1 BYOK (14.3%)
  Vector KB hit rate  : 0/7 (0.0%) [threshold >= 0.78]
  Fallbacks triggered : 5
  Average latency     : local_fast — | local_strong 27694 ms | cloud_byok 230 ms
  Total tokens        : 6854 in + 3226 out
  Actual BYOK cost    : $0.0073 USD (current month: $0.0073 / $5.00 USD)
  100% Cloud baseline : $0.0690 USD (ref. $3.00/1M in, $15.00/1M out)
  Estimated savings   : $0.0616 USD (89.3%)
```

### Embedded Local Web Viewer (`okspec ui`)

Run `okspec ui` (defaults to `http://127.0.0.1:7777`, strictly loopback) to open the 100% offline terminal-themed interface embedded via `include_str!` (zero Node.js, zero CDNs) with keyboard navigation (`1`–`3` views, `/` search, `r` refresh, `t` theme) and three interactive tabs:

1. **Artifacts & Mermaid:** browse `G0..G3` and ADRs with offline SVG Mermaid diagrams (`mermaid.min.js` embedded), `SHA-256` seals, and MCP *spec drift* alerts.

![okspec ui — Artifacts and offline Mermaid diagrams](docs/assets/ui-architecture.png)

2. **Traceability Graph:** interactive `INT → REQ → ADR → TASK` columns with MCP status filtering (`done`, `in_progress`, `blocked`, `todo`) and full upstream/downstream chain highlighting (`ADR-003` selected).

![okspec ui — Interactive INT-REQ-ADR-TASK traceability graph](docs/assets/ui-trace-graph.png)

3. **Proxy Metrics:** Local vs. BYOK KPIs, Vector KB hit rate, monthly spend vs. budget, estimated savings, and auditable `routing_decisions` log.

![okspec ui — Hybrid Proxy telemetry and savings dashboard](docs/assets/ui-metrics.png)

---

## Native Coding Agent Integration (`okspec mcp`)

`okspec mcp` exposes a **JSON-RPC 2.0 server over `stdio`** (logs strictly on `stderr`) compatible with **Antigravity**, **Claude Code**, and **Cursor**:

```json
{
  "mcpServers": {
    "okspec": {
      "command": "okspec",
      "args": ["-C", "/path/to/your/project", "mcp"]
    }
  }
}
```

### Exposed Resources & Tools

- **Resources (read-only):** `okspec://intent`, `okspec://spec`, `okspec://architecture`, `okspec://adrs/{id}`, `okspec://plan`.
- **Tools:**
  - `list_tasks(status?)` — lists `TASK-NNN` items with dependencies, linked `REQ`/`ADR` IDs, and current status in `.okspec/state.db`.
  - `get_task_context(task_id)` — returns a focused context pack containing the task, direct dependencies, **only** its linked `REQ`/`NFR`/`ADR` entries, relevant drift reports, and `Out of Scope`.
  - `mark_task_status(task_id, status, note?)` — persists lightweight progress (`todo | in_progress | done | blocked`), immediately visible in `okspec status` and `okspec ui`.
  - `report_spec_drift(ref_id, description)` — records traceable deviations against `REQ-NNN`, `ADR-NNN`, or `NFR-NNN` visible in `okspec status` and `okspec ui`.

---

## Repository Structure

```text
okspec/
├── AGENTS.md                        # Deterministic handoff generated by `okspec export --target agents-md`
├── Cargo.toml                       # Single Rust crate (Edition 2024, rusqlite bundled, rustls-tls, axum)
├── LICENSE                          # MIT License
├── config.example.toml              # Safe ~/.okspec/config.toml template (zero literal secrets)
├── .github/workflows/               # Cross-platform CI (Linux/Windows/macOS) & Release binaries
├── docs/sdd/
│   ├── 00-intent.md                 # Sealed Gate G0 (INT-001..INT-004)
│   ├── 01-spec.md                   # Sealed Gate G1 (REQ-001..REQ-011, NFR-001..NFR-005)
│   ├── 02-architecture.md           # Sealed Gate G2 (ARCH-001 + 4 Mermaid diagrams)
│   ├── 03-plan.md                   # Sealed Gate G3 (TASK-001..TASK-020)
│   ├── lock.json                    # Git-versioned SHA-256 seal
│   ├── benchmark-local.md           # Reproducible consumer hardware benchmark (6 GB VRAM)
│   └── adrs/ADR-001..004.md         # Sealed Architecture Decision Records
├── src/
│   ├── config.rs · error.rs         # Configuration, safe env var resolution, and typed domain errors
│   ├── domain/                      # Artifacts, SHA-256, HITL state machine, prompts, repair, export
│   ├── scanner/                     # Deterministic greenfield/brownfield scanner (.gitignore + 5 manifests)
│   ├── linter/                      # Deterministic Spec Linter (LINT-001..LINT-007)
│   ├── proxy/                       # HybridRouter, CostPrivacyGuard, CircuitBreaker, ProviderClient enum
│   ├── kb/                          # ~/.okspec/kb.db, CPU embeddings, and pure-Rust cosine search
│   ├── storage/                     # Embedded SQLite (.okspec/state.db) + idempotent migrations
│   ├── cli/                         # CLI adapter (clap + inquire + colored welcome banner + $EDITOR)
│   ├── web/                         # Loopback axum server + embedded terminal-themed HTML/CSS/JS/Mermaid UI
│   └── mcp/                         # JSON-RPC 2.0 MCP server over stdio (resources + tools)
└── tests/                           # 6 offline integration suites (state_machine, linter, cli, kb, router, mcp)
```
