//! Domain error hierarchy for `okspec` (`ADR-001`, `REQ-007`, `NFR-003`).
//!
//! All error variants produce actionable messages for the user and **never**
//! accept, store, or display raw API keys or credential values.

use std::path::PathBuf;
use thiserror::Error;

/// Crate-wide convenience `Result` alias.
pub type Result<T> = std::result::Result<T, OkspecError>;

/// Top-level domain error returned by all `okspec` core modules.
#[derive(Debug, Error)]
pub enum OkspecError {
    #[error(transparent)]
    Config(#[from] ConfigError),

    #[error(transparent)]
    State(#[from] StateError),

    #[error(transparent)]
    Lint(#[from] LintError),

    #[error(transparent)]
    Proxy(#[from] ProxyError),

    #[error(transparent)]
    Storage(#[from] StorageError),

    #[error("I/O error{}: {source}", format_optional_path(.path))]
    Io {
        path: Option<PathBuf>,
        #[source]
        source: std::io::Error,
    },

    #[error("Serialization error: {0}")]
    Serialization(String),
}

impl OkspecError {
    /// Builds an `Io` error with an associated filesystem path.
    pub fn io_with_path(path: impl Into<PathBuf>, source: std::io::Error) -> Self {
        Self::Io {
            path: Some(path.into()),
            source,
        }
    }
}

fn format_optional_path(path: &Option<PathBuf>) -> String {
    match path {
        Some(p) => format!(" at '{}'", p.display()),
        None => String::new(),
    }
}

/// Errors related to `~/.okspec/config.toml` loading, validation, and BYOK env resolution.
#[derive(Debug, Error)]
pub enum ConfigError {
    #[error("Failed to read configuration file '{}': {source}", path.display())]
    ReadFailed {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },

    #[error("Failed to parse TOML configuration at '{}': {message}", path.display())]
    ParseFailed { path: PathBuf, message: String },

    #[error("Could not determine user home directory (set OKSPEC_HOME, USERPROFILE, or HOME)")]
    HomeDirUnavailable,

    #[error("Invalid configuration: {0}")]
    Validation(String),

    #[error(
        "The `api_key_env` field for provider '{provider}' appears to contain a literal secret. \
         For security (ADR-004/NFR-003), store only the environment variable NAME \
         (e.g. \"GEMINI_API_KEY\"), never the secret value itself."
    )]
    LiteralSecretDetected { provider: String },

    #[error("BYOK provider '{name}' not found in configuration")]
    UnknownProvider { name: String },

    #[error("BYOK provider '{name}' is disabled (`enabled = false`) in configuration")]
    ProviderDisabled { name: String },

    #[error(
        "Missing required environment variable '{env_var}' for provider '{provider}'. \
         Export it before escalating to BYOK or continue with `--local-only`."
    )]
    MissingApiKeyEnv { provider: String, env_var: String },

    #[error(
        "Environment variable '{env_var}' for provider '{provider}' is empty. \
         Assign a valid key or continue with `--local-only`."
    )]
    EmptyApiKeyEnv { provider: String, env_var: String },
}

/// Errors produced by the HITL SDD state machine and hash lockfile (`REQ-001`, `REQ-002`).
#[derive(Debug, Error)]
pub enum StateError {
    #[error(
        "Project is already initialized at '{}' (docs/sdd/lock.json exists). \
         Use `--force` if you want to reinitialize deliberately.",
        path.display()
    )]
    AlreadyInitialized { path: PathBuf },

    #[error(
        "No initialized `okspec` workspace found at '{}'. Run `okspec init` first.",
        path.display()
    )]
    NotInitialized { path: PathBuf },

    #[error(
        "Cannot advance to '{target_phase}' because '{blocking_phase}' has not been approved yet. \
         Run `okspec ok` on '{blocking_phase}' first."
    )]
    UpstreamNotApproved {
        target_phase: String,
        blocking_phase: String,
    },

    #[error("Invalid state transition in '{phase}': from '{from}' to '{to}'")]
    InvalidTransition {
        phase: String,
        from: String,
        to: String,
    },

    #[error(
        "Stale gates are blocking this operation ({}). \
         Reconcile them with `okspec next --refresh` or pass `--allow-stale` when exporting.",
        phases.join(", ")
    )]
    StaleGatesPresent { phases: Vec<String> },

    #[error(
        "Artifact for '{phase}' was modified outside its SHA-256 seal \
         (expected: {expected}, actual: {actual})."
    )]
    ArtifactModifiedOutsideLock {
        phase: String,
        expected: String,
        actual: String,
    },

    #[error("Unknown SDD phase: '{0}'")]
    UnknownPhase(String),

    #[error("Phase '{phase}' is not active in profile '{profile}'")]
    PhaseNotInProfile { phase: String, profile: String },
}

/// Errors produced by the deterministic Spec Linter (`REQ-005`).
#[derive(Debug, Error)]
pub enum LintError {
    #[error("Spec Linter found {count} blocking error(s): {summary}")]
    ValidationFailed { count: usize, summary: String },

    #[error("Invalid YAML frontmatter in '{}': {reason}", path.display())]
    InvalidFrontmatter { path: PathBuf, reason: String },
}

/// Errors produced by the Hybrid LLM Proxy, providers, circuit breaker, and Cost/Privacy Guard.
#[derive(Debug, Error)]
pub enum ProxyError {
    #[error(
        "Could not connect to Ollama at {base_url}: {detail}. \
         Verify Ollama is running or configure an allowed BYOK fallback."
    )]
    OllamaUnreachable { base_url: String, detail: String },

    #[error(
        "Model '{model}' is not pulled in Ollama (HTTP 404). \
         Download it by running: `ollama pull {model}`"
    )]
    OllamaModelNotFound { model: String },

    #[error(
        "Missing environment variable '{env_var}' for BYOK provider '{provider}'. \
         Set it or continue in `--local-only` mode."
    )]
    MissingApiKeyEnv { provider: String, env_var: String },

    #[error(
        "Authentication rejected by '{provider}' (HTTP {status}). \
         Check the credential in environment variable {}.",
        env_var.as_deref().unwrap_or("<api_key_env>")
    )]
    AuthenticationFailed {
        provider: String,
        status: u16,
        env_var: Option<String>,
    },

    #[error(
        "Rate limit (HTTP 429) reached for '{provider}'{}",
        retry_after_secs.map(|s| format!(" (retry in {s}s)")).unwrap_or_default()
    )]
    RateLimited {
        provider: String,
        retry_after_secs: Option<u64>,
    },

    #[error(
        "Monthly BYOK budget exhausted or exceeded: spent ${spent_usd:.4} + estimated ${estimated_usd:.4} \
         exceeds the ${monthly_budget_usd:.2} limit. Continue in `--local-only` mode or adjust `monthly_budget_usd`."
    )]
    BudgetExceeded {
        spent_usd: f64,
        estimated_usd: f64,
        monthly_budget_usd: f64,
    },

    #[error(
        "Request to external provider '{provider}' blocked by privacy policy `{privacy_mode}`."
    )]
    PrivacyBlocked {
        provider: String,
        privacy_mode: String,
    },

    #[error("Cloud escalation to provider '{provider}' was declined by the user at the Cost & Privacy Gate.")]
    CloudEscalationRejected { provider: String },

    #[error(
        "Circuit breaker open for '{provider}' after consecutive failures \
         (retry available in ~{retry_after_secs}s)."
    )]
    CircuitBreakerOpen {
        provider: String,
        retry_after_secs: u64,
    },

    #[error("No available provider permitted under the current policy: {reason}")]
    NoAvailableProvider { reason: String },

    #[error(
        "HTTP error from provider '{provider}'{}: {detail}",
        status.map(|s| format!(" (HTTP {s})")).unwrap_or_default()
    )]
    Http {
        provider: String,
        status: Option<u16>,
        detail: String,
    },

    #[error("Invalid response from provider '{provider}': {detail}")]
    InvalidResponse { provider: String, detail: String },
}

/// Errors produced by the embedded SQLite storage layer (`ADR-003`).
#[derive(Debug, Error)]
pub enum StorageError {
    #[error("Failed to open SQLite database '{path}': {detail}")]
    OpenFailed { path: String, detail: String },

    #[error("SQLite migration v{version} failed: {detail}")]
    MigrationFailed { version: i64, detail: String },

    #[error("SQLite query failed ({operation}): {detail}")]
    QueryFailed { operation: String, detail: String },

    #[error("Record '{entity}' with id '{id}' not found in SQLite")]
    NotFound { entity: String, id: String },
}
