# `okspec` — Local-First Agentic Spec-Driven Development (SDD) Workbench

[![Rust](https://img.shields.io/badge/Rust-Edition%202024%20(1.85%2B)-orange?logo=rust)](https://www.rust-lang.org/)
[![Single Binary](https://img.shields.io/badge/Binary-14.0%20MB%20Standalone%20(Zero%20Docker%2FNode)-blue)](#2-hexagonal-architecture--design-decisions-adrs)
[![Tests](https://img.shields.io/badge/Tests-100%20Offline%20Tests%20Passing-brightgreen)](#9-verification--quality)
[![License: MIT](https://img.shields.io/badge/License-MIT-green.svg)](Cargo.toml)

**`okspec`** is a CLI workbench, embedded offline web viewer (`axum`), and **MCP server (`stdio`)** compiled into a **single standalone Rust binary (`~14 MB`)** that governs the entire pre-code **Spec-Driven Development (SDD)** lifecycle before a single line of application code is written:

> **Intent (`G0`) → Formal Spec (`G1`) → Architecture & ADRs (`G2`) → Atomic Plan (`G3`) → Handoff (`AGENTS.md` / `CLAUDE.md` / `prompt-pack` / MCP)**

The entire project was built by dogfooding its own sealed artifacts in [`docs/sdd/`](docs/sdd/) and validated end-to-end on consumer hardware (**6 GB VRAM GPU** and **16 GB RAM**).

---

## 1. The Problem It Solves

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

## 2. Hexagonal Architecture & Design Decisions (ADRs)

`okspec` implements a **Single-Crate Modular Monolith with Pragmatic Hexagonal Architecture** (`ADR-001`): one transport-agnostic core served by **3 inbound adapters** (`cli`, `web`, `mcp`) and **2 outbound adapters** (`proxy::providers`, `storage` + `docs/sdd/`).

```mermaid
flowchart TD
    Dev["Developer (Terminal / $EDITOR)"] --> CLI["CLI Adapter (src/cli)"]
    Dev --> Browser["Local Browser"]
    Browser --> Web["Embedded Web Viewer (src/web - axum)"]
    Agent["Coding Agent (Antigravity / Claude Code / Cursor)"] --> MCP["Embedded MCP Server (src/mcp - stdio)"]

    CLI --> Domain["SDD Core & State Machine (src/domain)"]
    Web --> Domain
    MCP --> Domain

    Domain --> Scanner["Brownfield Repo Scanner (src/scanner)"]
    Domain --> Linter["Deterministic Spec Linter (src/linter)"]
    Domain --> Exporter["Artifact & Handoff Exporter (src/domain/export)"]
    Domain --> Proxy["Hybrid LLM Proxy Router (src/proxy)"]
    Domain --> StateDB["Project State DB (.okspec/state.db)"]
    Domain --> GitDocs["Git Artifacts (docs/sdd/*.md + lock.json)"]

    Proxy --> KB["Embedded Vector KB (src/kb - ~/.okspec/kb.db)"]
    Proxy --> Providers["ProviderClient Enum (src/proxy/providers)"]
    Proxy --> StateDB

    Providers --> Ollama["Ollama Local (GPU 6 GB+ VRAM)"]
    Providers --> OpenAI["OpenAI-Compat (LM Studio / OpenRouter / OpenAI)"]
    Providers --> Gemini["Google Gemini REST API"]
    Providers --> Anthropic["Anthropic Messages API"]
```

### Key Architecture Decisions (ADRs)

| ADR | Decision | Trade-off & Inviolable Rule |
| :--- | :--- | :--- |
| [**`ADR-001`**](docs/sdd/adrs/ADR-001-single-crate-modular.md) | **Single-Crate Hexagonal Modular Monolith** | Avoids multi-crate workspace overhead in v1 while enforcing strict boundaries: no `println!` or `inquire` outside `src/cli/`; `tracing` always writes to `stderr` so `stdout` stays 100% clean JSON-RPC in MCP mode. |
| [**`ADR-002`**](docs/sdd/adrs/ADR-002-enum-dispatch-providers.md) | **Enum Dispatch (`ProviderClient`) + `rustls-tls`** | Static dispatch across `Ollama`, `OpenAiCompat`, `Gemini`, `Anthropic`, and `Mock` with zero `async-trait`, zero `Box<dyn LlmProvider>`, and zero system OpenSSL dependency across Windows/Linux/macOS. |
| [**`ADR-003`**](docs/sdd/adrs/ADR-003-sqlite-pure-rust-vectors.md) | **Bundled SQLite + Pure-Rust Cosine Search** | `768 × f32` embeddings stored as little-endian `BLOB`s (`3,072` bytes/chunk) in `~/.okspec/kb.db` with exact Top-K search in `< 5 ms` across `10,000` vectors; zero Docker, zero external DB servers, zero native `.dll`/`.so` extensions. |
| [**`ADR-004`**](docs/sdd/adrs/ADR-004-hybrid-proxy-vram-policy.md) | **VRAM-Aware Local-First Policy + Cost & Privacy Gate** | `nomic-embed-text` runs with `options.num_gpu = 0` (CPU/RAM) so embeddings never evict `qwen2.5:7b` from 6 GB VRAM; every BYOK call goes through `CostPrivacyGuard::check()` (privacy mode + monthly USD cap), resolving API keys strictly from env vars in memory. |

---

## 3. Hybrid Proxy Pipeline & HITL State Machine

```mermaid
flowchart LR
    P["Pending"] -->|"okspec next"| D["Draft"]
    D -->|"Spec Linter (0 tokens)"| L["Linting"]
    L -->|"Errors & retries < 2"| R["AutoRepair"]
    R --> L
    L -->|"0 errors"| RG["ReadyForGate"]
    RG -->|"okspec edit / --feedback"| D
    RG -->|"okspec ok (SHA-256 + KB Promo)"| A["Approved"]
    A -->|"Upstream SHA-256 change"| S["Stale"]
    S -->|"okspec next --refresh"| D
```

**Deterministic routing rules (`src/proxy/router.rs`):**
1. **VRAM affinity (anti-thrashing):** during auto-repair loops, if `LocalStrong` (`qwen2.5:7b`) is already resident in VRAM, it is reused directly instead of swapping to `3B`.
2. **High Vector KB hit (`kb_top_similarity >= 0.78`) or lightweight task:** routes automatically to `LocalFast` (`qwen2.5:3b`) while injecting Top-K approved patterns.
3. **Context overflow (`> 8,000` tokens) or high complexity with low KB match:** proposes `CloudByok`, strictly gated by **Cost & Privacy Gate** (`local_only` blocks 100%; `ask_before_cloud` asks for confirmation; `auto_with_budget` enforces the monthly USD budget) with a **Circuit Breaker** (`3` failures → `Open` `60 s` → `HalfOpen`) and safe fallback to `LocalStrong`.
4. **Local-First default:** `LocalStrong` (`qwen2.5:7b` with `keep_alive = "5m"`, `temperature = 0.2`, `max_tokens = 2048`).

---

## 4. Recommended Hardware & Consumer Hardware Benchmark

**Recommended setup for *Local-First* mode (Ollama):**
- **OS:** Windows, Linux, or macOS (64-bit).
- **CPU:** Modern 64-bit processor (`8+` threads recommended for CPU embeddings and fast builds).
- **RAM:** `16 GB` recommended (`8 GB` minimum if using `qwen2.5:3b` only or BYOK cloud APIs).
- **GPU (optional for local acceleration):** Dedicated GPU with **`6 GB+` VRAM** (or Apple Silicon with unified memory). Without a dedicated GPU, `okspec` still runs cleanly with lighter CPU models or BYOK cloud providers.

The table below summarizes end-to-end validation on a reference consumer machine (**6 GB VRAM**, **16 GB RAM**, **local Ollama**). Full reproducible evidence in [`docs/sdd/benchmark-local.md`](docs/sdd/benchmark-local.md).

| E2E Scenario (`TASK-019`) | Measured Outcome | Peak VRAM | Offload (`ollama ps`) | Savings / Security |
| :--- | :--- | :---: | :---: | :--- |
| **1. Greenfield `G0 → G3` Local** | `G0..G3` sealed (`0 stale`), `5/5 REQs`, 9 calls `100%` local (`qwen2.5:7b`), **0 OOM** | `4.1 / 6.0 GB` (`~1.7 GB` free) | `84% GPU / 16% CPU` | **100.0% savings** (`$0.0000` vs. `$0.1726` cloud) |
| **2. Knowledge Promotion + Brownfield** | 5 entries promoted in `4.9 s` (`0 MB` VRAM evicted); brownfield repo (`Cargo.toml`) hits **`kb_top_similarity = 0.85`** → `LocalFast` (`qwen2.5:3b`) at **`52.2 tok/s`** | `2.1 / 6.0 GB` (`~3.7 GB` free) | `qwen2.5:3b` `100% GPU` · `nomic-embed-text` `100% CPU` | **100.0% savings** · `3/3` KB hits (`>= 0.78`) |
| **3. Hybrid *Cost & Privacy Gate*** | `0` outbound requests under `--local-only`, declined prompt, and `$0.0001` cap; BYOK escalation with graceful fallback past missing `GEMINI_API_KEY` | `4.1 / 6.0 GB` | `84% GPU / 16% CPU` | **89.3% savings** (`85.7%` local / `14.3%` BYOK) · **`0` secret leaks** (`NFR-003`) |
| **4. MCP `stdio` + `status` + `ui`** | 11 JSON-RPC frames in **`121 ms`**, `stdout` 100% JSON-RPC, `-32602` error on `TASK-999` listing 20 valid IDs; instant sync in `okspec status` and `okspec ui` | `0 GB` (CPU) | N/A | Offline `mermaid.min.js` bundle (`2.57 MB`), `4` G2 diagrams, `39` nodes / `111` edges |

### Deterministic Benchmarks (`NFR-004` — 0 Tokens)

| Operation | `NFR-004` Budget | Result |
| :--- | :---: | :---: |
| Full Spec Linter (`docs/sdd/00-intent.md`..`03-plan.md`) | `< 100 ms` | **PASS** (`< 10 ms`) |
| Pure-Rust Top-5 cosine search (`10,000 × 768` `f32`) | `< 5 ms` | **PASS** |
| Brownfield repo scanner capped to `2,500` tokens (respecting `.gitignore`) | `< 500 ms` | **PASS** |
| Standalone release binary size (`target/release/okspec`) | Single binary (`NFR-002`) | **`~14 MB`** |

---

## 5. Installation & Quick Start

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

## 6. Real Output Previews (CLI, `okspec ui`, and MCP)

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

2. **Traceability Graph:** interactive `INT → REQ → ADR → TASK` columns (`39` nodes, `111` edges on the `okspec` repo) with MCP status filtering (`done`, `in_progress`, `blocked`, `todo`) and full chain highlighting (`ADR-004` selected).

![okspec ui — Interactive INT-REQ-ADR-TASK traceability graph](docs/assets/ui-trace-graph.png)

3. **Proxy Metrics:** Local vs. BYOK KPIs, Vector KB hit rate, monthly spend vs. budget, estimated savings, and auditable `routing_decisions` log.

![okspec ui — Hybrid Proxy telemetry and savings dashboard](docs/assets/ui-metrics.png)

---

## 7. Native Coding Agent Integration (`okspec mcp`)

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

## 8. Repository Structure

```text
okspec/
├── AGENTS.md                        # Deterministic handoff generated by `okspec export --target agents-md`
├── Cargo.toml                       # Single Rust crate (Edition 2024, rusqlite bundled, rustls-tls, axum)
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

---

## 9. Verification & Quality

The entire test suite runs **100% offline** (`NFR-005`) using `Mock` providers and `:memory:` SQLite:

```bash
cargo test                 # 100 tests (71 unit + 29 integration across 6 suites)
cargo build --release      # Builds standalone target/release/okspec binary (~14 MB)
okspec status              # Verifies SHA-256 seals for G0..G3 (0 stale)
```

---

## 10. Out of Scope

Consistent with [`docs/sdd/00-intent.md`](docs/sdd/00-intent.md) and [`AGENTS.md`](AGENTS.md), `okspec` v1.0 intentionally excludes:
- Automatic generation, modification, or refactoring of target application source code.
- Cloud deployment, infrastructure provisioning (Docker/Terraform/CI/CD), or remote multi-user/RBAC servers.
- Fine-tuning or training local models.
- Post-implementation `git diff` auditing against ADRs (reserved for a potential v2).
