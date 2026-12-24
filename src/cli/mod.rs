//! Git-style CLI adapter (`clap`) for `okspec` (`REQ-001`, `REQ-002`, `REQ-003`, `REQ-006`, `ADR-001`).

pub mod banner;
pub mod commands;
pub mod interactive;

use crate::cli::commands::{InitArgs, NextArgs};
use crate::config::{Config, Profile};
use crate::domain::export::ExportTarget;
use crate::error::Result;
use crate::storage::Phase;
use clap::{CommandFactory, FromArgMatches, Parser, Subcommand, ValueEnum};
use std::env;
use std::path::PathBuf;
use std::str::FromStr;

#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum CliProfile {
    Full,
    Lite,
}

impl From<CliProfile> for Profile {
    fn from(value: CliProfile) -> Self {
        match value {
            CliProfile::Full => Profile::Full,
            CliProfile::Lite => Profile::Lite,
        }
    }
}

#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum CliExportTarget {
    #[value(name = "agents-md")]
    AgentsMd,
    #[value(name = "claude-md")]
    ClaudeMd,
    #[value(name = "prompt-pack")]
    PromptPack,
    #[value(name = "all")]
    All,
}

impl From<CliExportTarget> for ExportTarget {
    fn from(value: CliExportTarget) -> Self {
        match value {
            CliExportTarget::AgentsMd => ExportTarget::AgentsMd,
            CliExportTarget::ClaudeMd => ExportTarget::ClaudeMd,
            CliExportTarget::PromptPack => ExportTarget::PromptPack,
            CliExportTarget::All => ExportTarget::All,
        }
    }
}

/// Top-level `okspec` CLI definition.
#[derive(Debug, Parser)]
#[command(
    name = "okspec",
    version,
    about = "Local-First Agentic Spec-Driven Development (SDD) CLI Workbench",
    propagate_version = true
)]
pub struct Cli {
    /// Optional path to a custom configuration file (defaults to ~/.okspec/config.toml).
    #[arg(long, global = true, value_name = "PATH")]
    pub config: Option<PathBuf>,

    /// Run as if okspec was started in <DIR> instead of the current working directory.
    #[arg(short = 'C', long = "project-dir", global = true, value_name = "DIR")]
    pub project_dir: Option<PathBuf>,

    #[command(subcommand)]
    pub command: Option<Commands>,
}

#[derive(Debug, Subcommand)]
pub enum Commands {
    /// Initialize docs/sdd/, .okspec/state.db, and lock.json (auto-detects greenfield or brownfield).
    Init {
        /// Logical project name (defaults to the directory name).
        #[arg(long)]
        name: Option<String>,

        /// SDD rigor profile (`full` = G0..G3, `lite` = G1 -> G3).
        #[arg(long, value_enum)]
        profile: Option<CliProfile>,

        /// Shorthand for `--profile lite`.
        #[arg(long, conflicts_with_all = ["full", "profile"])]
        lite: bool,

        /// Shorthand for `--profile full`.
        #[arg(long, conflicts_with_all = ["lite", "profile"])]
        full: bool,

        /// Overwrite an existing initialized workspace.
        #[arg(long)]
        force: bool,
    },

    /// Generate, refine (`--feedback`), or reconcile (`--refresh`) the next SDD phase with auto-repair.
    Next {
        /// Optional explicit phase (`g0`, `g1`, `g2`, `g3`).
        phase: Option<String>,

        /// Initial project idea or requirement (useful for G0 without interactive prompt).
        #[arg(long)]
        idea: Option<String>,

        /// Refine the current draft with human feedback while preserving stable IDs.
        #[arg(long)]
        feedback: Option<String>,

        /// Reconcile a `Stale` gate after upstream changes.
        #[arg(long)]
        refresh: bool,

        /// Strictly block any outbound requests to external BYOK providers.
        #[arg(long)]
        local_only: bool,

        /// Provider to use (`ollama`, `lm_studio`, or a key under `[byok.<name>]`).
        #[arg(long)]
        provider: Option<String>,

        /// Override the model name for the selected provider.
        #[arg(long)]
        model: Option<String>,

        /// Skip interactive prompts (`inquire`), ideal for scripts.
        #[arg(long)]
        no_interactive: bool,
    },

    /// Inspect a gate artifact and run the deterministic Spec Linter (0 tokens).
    Review {
        /// Optional phase (`g0`, `g1`, `g2`, `g3`).
        phase: Option<String>,
    },

    /// Open a gate artifact in `$EDITOR` and re-run the Spec Linter on exit.
    Edit {
        /// Optional phase (`g0`, `g1`, `g2`, `g3`).
        phase: Option<String>,
    },

    /// Approve and cryptographically seal a `ReadyForGate` artifact with `SHA-256`.
    #[command(alias = "approve")]
    Ok {
        /// Optional phase (`g0`, `g1`, `g2`, `g3`).
        phase: Option<String>,

        /// Skip interactive confirmation and interactive KB promotion (unless `--promote-all` is set).
        #[arg(short = 'y', long)]
        yes: bool,

        /// Skip the interactive Knowledge Promotion prompt to `~/.okspec/kb.db`.
        #[arg(long, conflicts_with = "promote_all")]
        no_promote: bool,

        /// Automatically promote all approved G1/G2 candidates to `~/.okspec/kb.db`.
        #[arg(long, conflicts_with = "no_promote")]
        promote_all: bool,
    },

    /// Display all gate statuses, `SHA-256` hashes, task progress, and `Stale` alerts.
    Status,

    /// Display the `INT -> REQ -> ADR -> TASK` traceability tree and coverage summary.
    Trace,

    /// Export approved artifacts to `AGENTS.md`, `CLAUDE.md`, and/or `docs/sdd/prompts/TASK-NNN.md`.
    Export {
        /// Target export format.
        #[arg(long, value_enum, default_value_t = CliExportTarget::AgentsMd)]
        target: CliExportTarget,

        /// Allow exporting even when gates are marked `Stale`.
        #[arg(long)]
        allow_stale: bool,

        /// Alternative output directory (defaults to the project root).
        #[arg(long, value_name = "DIR")]
        out_dir: Option<PathBuf>,
    },

    /// Show Hybrid Proxy telemetry: Local vs. BYOK share, KB hit rate, latency, and estimated savings.
    Metrics {
        /// Emit structured JSON output.
        #[arg(long)]
        json: bool,

        /// Aggregate routing decisions across all runs stored in `.okspec/state.db`.
        #[arg(long)]
        all_runs: bool,
    },

    /// Start the embedded local web viewer (`127.0.0.1:<port>`) with offline Mermaid, trace graph, and metrics.
    Ui {
        /// Local TCP port on `127.0.0.1` (defaults to `defaults.ui_port` = 7777).
        #[arg(long)]
        port: Option<u16>,

        /// Do not automatically open the default web browser on startup.
        #[arg(long)]
        no_open: bool,
    },

    /// Start the embedded MCP server (JSON-RPC 2.0 over stdio; logs strictly to stderr).
    Mcp,

    /// Interactively select the default LLM provider and model (shorthand for `okspec config model`).
    Model,

    /// View or interactively manage global configuration (`~/.okspec/config.toml`) from the terminal.
    Config {
        #[command(subcommand)]
        action: Option<ConfigAction>,
    },
}

#[derive(Debug, Subcommand)]
pub enum ConfigAction {
    /// Display the active configuration and BYOK environment variable status (never prints secrets).
    Show,

    /// Interactively select the default LLM provider and model (Ollama, LM Studio, Gemini, Claude, OpenRouter, OpenAI).
    Model,

    /// Interactively configure privacy mode (`local_only` / `ask_before_cloud` / `auto_with_budget`) and monthly USD budget.
    Privacy,

    /// Reset global configuration to clean Local-First defaults.
    Reset {
        /// Skip interactive confirmation prompt.
        #[arg(short = 'y', long)]
        yes: bool,
    },
}

/// Parses CLI arguments and dispatches the selected subcommand.
pub async fn run() -> Result<()> {
    let banner_header = banner::render_banner(banner::stdout_supports_color());
    let matches = Cli::command()
        .before_help(banner_header)
        .get_matches();
    let cli = Cli::from_arg_matches(&matches).map_err(|err| {
        crate::error::OkspecError::Serialization(format!("Failed to parse CLI arguments: {err}"))
    })?;
    execute(cli).await
}

/// Executes a parsed [`Cli`] command cleanly.
pub async fn execute(cli: Cli) -> Result<()> {
    let Some(command) = cli.command else {
        banner::print_welcome();
        return Ok(());
    };

    let is_config_cmd = matches!(command, Commands::Model | Commands::Config { .. });
    let (config_path, config) = match cli.config {
        Some(path) => {
            let loaded = if is_config_cmd {
                Config::load_or_default(&path)?
            } else {
                Config::load_from_path(&path)?
            };
            (path, loaded)
        }
        None => {
            let path = Config::default_config_path()?;
            let loaded = Config::load_or_default(&path)?;
            (path, loaded)
        }
    };

    let project_root = match cli.project_dir {
        Some(dir) => dir,
        None => env::current_dir().map_err(|err| crate::error::OkspecError::Io {
            path: None,
            source: err,
        })?,
    };

    match command {
        Commands::Init {
            name,
            profile,
            lite,
            full,
            force,
        } => {
            let resolved_profile = if lite {
                Profile::Lite
            } else if full {
                Profile::Full
            } else if let Some(p) = profile {
                p.into()
            } else {
                config.defaults.profile
            };

            commands::cmd_init(
                &project_root,
                &config,
                InitArgs {
                    name,
                    profile: resolved_profile,
                    force,
                },
            )
        }
        Commands::Next {
            phase,
            idea,
            feedback,
            refresh,
            local_only,
            provider,
            model,
            no_interactive,
        } => {
            let parsed_phase = phase.as_deref().map(Phase::from_str).transpose()?;
            commands::cmd_next(
                &project_root,
                &config,
                NextArgs {
                    phase: parsed_phase,
                    idea,
                    feedback,
                    refresh,
                    local_only,
                    provider,
                    model,
                    no_interactive,
                },
            )
            .await
        }
        Commands::Review { phase } => {
            let parsed = phase.as_deref().map(Phase::from_str).transpose()?;
            commands::cmd_review(&project_root, parsed)
        }
        Commands::Edit { phase } => {
            let parsed = phase.as_deref().map(Phase::from_str).transpose()?;
            commands::cmd_edit(&project_root, &config, parsed)
        }
        Commands::Ok {
            phase,
            yes,
            no_promote,
            promote_all,
        } => {
            let parsed = phase.as_deref().map(Phase::from_str).transpose()?;
            commands::cmd_approve(&project_root, &config, parsed, yes, no_promote, promote_all)
                .await
        }
        Commands::Status => commands::cmd_status(&project_root),
        Commands::Trace => commands::cmd_trace(&project_root),
        Commands::Export {
            target,
            allow_stale,
            out_dir,
        } => commands::cmd_export(&project_root, target.into(), allow_stale, out_dir),
        Commands::Metrics { json, all_runs } => {
            commands::cmd_metrics(&project_root, &config, json, all_runs)
        }
        Commands::Ui { port, no_open } => {
            commands::cmd_ui(&project_root, &config, port, no_open).await
        }
        Commands::Mcp => commands::cmd_mcp(&project_root),
        Commands::Model => commands::cmd_config_model(config, &config_path).await,
        Commands::Config { action } => match action {
            None => commands::cmd_config_interactive(config, &config_path).await,
            Some(ConfigAction::Show) => commands::cmd_config_show(&config, &config_path),
            Some(ConfigAction::Model) => commands::cmd_config_model(config, &config_path).await,
            Some(ConfigAction::Privacy) => commands::cmd_config_privacy(config, &config_path),
            Some(ConfigAction::Reset { yes }) => commands::cmd_config_reset(&config_path, yes),
        },
    }
}
