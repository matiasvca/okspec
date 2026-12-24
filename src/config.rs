//! Global configuration loading (`~/.okspec/config.toml`) and secure BYOK
//! environment variable resolution (`REQ-001`, `REQ-007`, `NFR-003`, `ADR-004`).
//!
//! Security guarantees:
//! - Configuration files only store environment variable **names** (`api_key_env`),
//!   never literal API keys.
//! - Resolved secrets are wrapped in [`SecretString`], which always renders as
//!   `[REDACTED]` in both [`fmt::Debug`] and [`fmt::Display`] and does not
//!   implement `serde::Serialize`.

use crate::error::{ConfigError, OkspecError, Result};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::env;
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};

/// Default Ollama base URL (`127.0.0.1` local-first).
pub const DEFAULT_OLLAMA_BASE_URL: &str = "http://127.0.0.1:11434";
/// Default Google Gemini REST API base URL.
pub const DEFAULT_GEMINI_BASE_URL: &str = "https://generativelanguage.googleapis.com/v1beta";
/// Default Anthropic Messages API base URL.
pub const DEFAULT_ANTHROPIC_BASE_URL: &str = "https://api.anthropic.com/v1";

/// Wrapper for sensitive values (such as BYOK API keys) that redacts itself in
/// logs, `Debug`, and `Display` output and cannot be serialized with `serde`.
#[derive(Clone)]
pub struct SecretString(String);

impl SecretString {
    /// Creates a new redacted secret wrapper from an owned or borrowed string.
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }

    /// Exposes the underlying secret strictly at the HTTP header boundary.
    pub fn expose_secret(&self) -> &str {
        &self.0
    }

    /// Returns `true` if the secret is empty.
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Returns the byte length of the secret without exposing its contents.
    pub fn len(&self) -> usize {
        self.0.len()
    }
}

impl fmt::Debug for SecretString {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("[REDACTED]")
    }
}

impl fmt::Display for SecretString {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("[REDACTED]")
    }
}

impl Drop for SecretString {
    fn drop(&mut self) {
        self.0.clear();
    }
}

/// Rigor profile for the SDD state machine (`REQ-001`, `REQ-002`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Profile {
    /// Complete 4-gate pipeline: `G0 Intent -> G1 Spec -> G2 Architecture/ADRs -> G3 Plan`.
    #[default]
    Full,
    /// Fast 2-gate pipeline: `G1 Spec (with mini-intent) -> G3 Plan`.
    Lite,
}

impl fmt::Display for Profile {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Full => f.write_str("full"),
            Self::Lite => f.write_str("lite"),
        }
    }
}

/// Governance policy for escalating requests from local models to BYOK cloud APIs (`ADR-004`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PrivacyMode {
    /// Strictly blocks any HTTP request leaving `127.0.0.1` / `localhost`.
    LocalOnly,
    /// Shows provider, reason, context summary, and estimated USD cost before calling BYOK.
    #[default]
    AskBeforeCloud,
    /// Escalates automatically while accumulated monthly spend stays within `monthly_budget_usd`.
    AutoWithBudget,
}

impl fmt::Display for PrivacyMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::LocalOnly => f.write_str("local_only"),
            Self::AskBeforeCloud => f.write_str("ask_before_cloud"),
            Self::AutoWithBudget => f.write_str("auto_with_budget"),
        }
    }
}

/// Supported native BYOK protocol adapters (`ADR-002`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ByokKind {
    /// OpenAI `/chat/completions` compatible endpoints (OpenRouter, OpenAI, Groq, DeepSeek, etc.).
    OpenaiCompat,
    /// Google Gemini REST API.
    Gemini,
    /// Anthropic Messages API.
    Anthropic,
}

impl fmt::Display for ByokKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::OpenaiCompat => f.write_str("openai_compat"),
            Self::Gemini => f.write_str("gemini"),
            Self::Anthropic => f.write_str("anthropic"),
        }
    }
}

/// Root configuration loaded from `~/.okspec/config.toml`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Config {
    #[serde(default)]
    pub defaults: DefaultsConfig,

    #[serde(default)]
    pub local: LocalProvidersConfig,

    /// Named BYOK providers ordered deterministically by key name.
    #[serde(default)]
    pub byok: BTreeMap<String, ByokProviderConfig>,
}

/// Default behavioral, budget, and hardware-aware settings.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DefaultsConfig {
    #[serde(default)]
    pub profile: Profile,

    #[serde(default)]
    pub privacy_mode: PrivacyMode,

    #[serde(default = "default_monthly_budget_usd")]
    pub monthly_budget_usd: f64,

    #[serde(default = "default_kb_similarity_threshold")]
    pub kb_similarity_threshold: f32,

    #[serde(default = "default_local_context_token_limit")]
    pub local_context_token_limit: usize,

    #[serde(default = "default_repo_scan_token_budget")]
    pub repo_scan_token_budget: usize,

    #[serde(default = "default_max_repair_retries")]
    pub max_repair_retries: u8,

    #[serde(default = "default_ui_port")]
    pub ui_port: u16,

    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub editor: Option<String>,

    /// Optional preferred default provider (`"ollama"`, `"lm_studio"`, or a `[byok.<name>]` key).
    /// When omitted (`None`), `okspec next` uses the Local-First Hybrid Router automatically.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_provider: Option<String>,
}

impl Default for DefaultsConfig {
    fn default() -> Self {
        Self {
            profile: Profile::default(),
            privacy_mode: PrivacyMode::default(),
            monthly_budget_usd: default_monthly_budget_usd(),
            kb_similarity_threshold: default_kb_similarity_threshold(),
            local_context_token_limit: default_local_context_token_limit(),
            repo_scan_token_budget: default_repo_scan_token_budget(),
            max_repair_retries: default_max_repair_retries(),
            ui_port: default_ui_port(),
            editor: None,
            default_provider: None,
        }
    }
}

/// Built-in metadata preset for a supported BYOK cloud provider (used by `okspec model` / `okspec config`).
#[derive(Debug, Clone, Copy)]
pub struct ByokPreset {
    pub key: &'static str,
    pub display_name: &'static str,
    pub kind: ByokKind,
    pub base_url: Option<&'static str>,
    pub default_api_key_env: &'static str,
    pub suggested_models: &'static [&'static str],
    pub input_cost_per_1m_usd: f64,
    pub output_cost_per_1m_usd: f64,
}

/// Curated presets for native BYOK cloud adapters (`ADR-002`, `ADR-004`).
pub const BUILTIN_BYOK_PRESETS: &[ByokPreset] = &[
    ByokPreset {
        key: "gemini",
        display_name: "Google Gemini (Native API)",
        kind: ByokKind::Gemini,
        base_url: None,
        default_api_key_env: "GEMINI_API_KEY",
        suggested_models: &["gemini-2.5-flash", "gemini-2.5-pro", "gemini-2.0-flash"],
        input_cost_per_1m_usd: 1.25,
        output_cost_per_1m_usd: 10.00,
    },
    ByokPreset {
        key: "anthropic",
        display_name: "Anthropic Claude (Native API)",
        kind: ByokKind::Anthropic,
        base_url: None,
        default_api_key_env: "ANTHROPIC_API_KEY",
        suggested_models: &[
            "claude-sonnet-4-20250514",
            "claude-3-7-sonnet-latest",
            "claude-3-5-haiku-latest",
        ],
        input_cost_per_1m_usd: 3.00,
        output_cost_per_1m_usd: 15.00,
    },
    ByokPreset {
        key: "openrouter",
        display_name: "OpenRouter (OpenAI-compatible multi-model)",
        kind: ByokKind::OpenaiCompat,
        base_url: Some("https://openrouter.ai/api/v1"),
        default_api_key_env: "OPENROUTER_API_KEY",
        suggested_models: &[
            "anthropic/claude-3.7-sonnet",
            "google/gemini-2.5-pro",
            "openai/gpt-4o-mini",
            "deepseek/deepseek-chat",
        ],
        input_cost_per_1m_usd: 3.00,
        output_cost_per_1m_usd: 15.00,
    },
    ByokPreset {
        key: "openai",
        display_name: "OpenAI (Direct API)",
        kind: ByokKind::OpenaiCompat,
        base_url: Some("https://api.openai.com/v1"),
        default_api_key_env: "OPENAI_API_KEY",
        suggested_models: &["gpt-4.1-mini", "gpt-4.1", "gpt-4o-mini"],
        input_cost_per_1m_usd: 0.40,
        output_cost_per_1m_usd: 1.60,
    },
];

/// Local inference runtimes (Local-First default).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct LocalProvidersConfig {
    #[serde(default)]
    pub ollama: OllamaConfig,

    #[serde(default)]
    pub lm_studio: Option<LmStudioConfig>,
}

/// Local Ollama runtime configuration calibrated for consumer GPUs (6 GB+ VRAM).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OllamaConfig {
    #[serde(default = "default_ollama_base_url")]
    pub base_url: String,

    #[serde(default = "default_embed_model")]
    pub embed_model: String,

    /// `0` keeps embeddings on CPU/RAM so `qwen2.5:7b` stays resident in 6 GB VRAM (`ADR-004`).
    #[serde(default = "default_embed_num_gpu")]
    pub embed_num_gpu: u32,

    #[serde(default = "default_fast_model")]
    pub fast_model: String,

    #[serde(default = "default_strong_model")]
    pub strong_model: String,

    #[serde(default = "default_keep_alive")]
    pub keep_alive: String,

    #[serde(default = "default_ollama_timeout_secs")]
    pub request_timeout_secs: u64,
}

impl Default for OllamaConfig {
    fn default() -> Self {
        Self {
            base_url: default_ollama_base_url(),
            embed_model: default_embed_model(),
            embed_num_gpu: default_embed_num_gpu(),
            fast_model: default_fast_model(),
            strong_model: default_strong_model(),
            keep_alive: default_keep_alive(),
            request_timeout_secs: default_ollama_timeout_secs(),
        }
    }
}

/// Optional local LM Studio OpenAI-compatible runtime configuration.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LmStudioConfig {
    #[serde(default = "default_lm_studio_base_url")]
    pub base_url: String,

    pub fast_model: String,
    pub strong_model: String,

    #[serde(default = "default_ollama_timeout_secs")]
    pub request_timeout_secs: u64,
}

/// Configuration for a single external BYOK provider entry (`[byok.<name>]`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ByokProviderConfig {
    pub kind: ByokKind,

    #[serde(default)]
    pub base_url: Option<String>,

    /// Name of the environment variable holding the API key (never the literal secret).
    pub api_key_env: String,

    pub model: String,

    #[serde(default = "default_enabled")]
    pub enabled: bool,

    #[serde(default)]
    pub input_cost_per_1m_usd: Option<f64>,

    #[serde(default)]
    pub output_cost_per_1m_usd: Option<f64>,

    #[serde(default = "default_byok_timeout_secs")]
    pub timeout_secs: u64,
}

impl ByokProviderConfig {
    /// Returns the configured `base_url` or the official default for native Gemini/Anthropic adapters.
    pub fn effective_base_url(&self, provider_name: &str) -> std::result::Result<String, ConfigError> {
        if let Some(url) = self.base_url.as_deref().map(str::trim).filter(|u| !u.is_empty()) {
            return Ok(url.trim_end_matches('/').to_string());
        }

        match self.kind {
            ByokKind::Gemini => Ok(DEFAULT_GEMINI_BASE_URL.to_string()),
            ByokKind::Anthropic => Ok(DEFAULT_ANTHROPIC_BASE_URL.to_string()),
            ByokKind::OpenaiCompat => Err(ConfigError::Validation(format!(
                "El proveedor '{provider_name}' (kind = \"openai_compat\") requiere definir `base_url`"
            ))),
        }
    }

    /// Resolves the API key from the process environment into a redacted [`SecretString`].
    pub fn resolve_api_key(&self, provider_name: &str) -> Result<SecretString> {
        self.resolve_api_key_with(provider_name, |key| env::var(key))
    }

    /// Resolves the API key using an injected lookup function (enables race-free offline tests).
    pub fn resolve_api_key_with<F>(
        &self,
        provider_name: &str,
        env_lookup: F,
    ) -> Result<SecretString>
    where
        F: Fn(&str) -> std::result::Result<String, env::VarError>,
    {
        validate_env_var_name(provider_name, &self.api_key_env)?;

        let raw_value = env_lookup(&self.api_key_env).map_err(|_| ConfigError::MissingApiKeyEnv {
            provider: provider_name.to_string(),
            env_var: self.api_key_env.clone(),
        })?;

        let trimmed = raw_value.trim();
        if trimmed.is_empty() {
            return Err(ConfigError::EmptyApiKeyEnv {
                provider: provider_name.to_string(),
                env_var: self.api_key_env.clone(),
            }
            .into());
        }

        Ok(SecretString::new(trimmed.to_string()))
    }
}

/// Runtime-resolved BYOK provider ready to construct a `ProviderClient`.
///
/// Safe to pass to `tracing` or `{:?}` because `api_key` is a [`SecretString`].
#[derive(Debug, Clone)]
pub struct ResolvedByokProvider {
    pub name: String,
    pub kind: ByokKind,
    pub base_url: String,
    pub model: String,
    pub api_key_env: String,
    pub api_key: SecretString,
    pub input_cost_per_1m_usd: f64,
    pub output_cost_per_1m_usd: f64,
    pub timeout_secs: u64,
}

impl Config {
    /// Returns the global `okspec` configuration directory (`$OKSPEC_HOME` or `~/.okspec`).
    pub fn okspec_home_dir() -> Result<PathBuf> {
        if let Some(custom) = env::var_os("OKSPEC_HOME").filter(|v| !v.is_empty()) {
            return Ok(PathBuf::from(custom));
        }

        let user_home = env::var_os("USERPROFILE")
            .filter(|v| !v.is_empty())
            .or_else(|| env::var_os("HOME").filter(|v| !v.is_empty()))
            .ok_or(ConfigError::HomeDirUnavailable)?;

        Ok(PathBuf::from(user_home).join(".okspec"))
    }

    /// Returns the default global config path (`~/.okspec/config.toml`).
    pub fn default_config_path() -> Result<PathBuf> {
        Ok(Self::okspec_home_dir()?.join("config.toml"))
    }

    /// Returns the default global vector KB path (`~/.okspec/kb.db`).
    pub fn default_kb_path() -> Result<PathBuf> {
        Ok(Self::okspec_home_dir()?.join("kb.db"))
    }

    /// Parses and validates a [`Config`] from a TOML string.
    pub fn from_toml_str(content: &str, source_path: impl Into<PathBuf>) -> Result<Self> {
        let path = source_path.into();
        let config: Self = toml::from_str(content).map_err(|err| ConfigError::ParseFailed {
            path,
            message: err.to_string(),
        })?;
        config.validate()?;
        Ok(config)
    }

    /// Loads and validates a [`Config`] from an explicit path (errors if missing).
    pub fn load_from_path(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref();
        let content = fs::read_to_string(path).map_err(|source| ConfigError::ReadFailed {
            path: path.to_path_buf(),
            source,
        })?;
        Self::from_toml_str(&content, path.to_path_buf())
    }

    /// Loads a [`Config`] from `path`, or returns [`Config::default()`] if the file does not exist.
    pub fn load_or_default(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref();
        match fs::read_to_string(path) {
            Ok(content) => Self::from_toml_str(&content, path.to_path_buf()),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(source) => Err(ConfigError::ReadFailed {
                path: path.to_path_buf(),
                source,
            }
            .into()),
        }
    }

    /// Loads `~/.okspec/config.toml` if present, otherwise returns local-first defaults.
    pub fn load_default() -> Result<Self> {
        let path = Self::default_config_path()?;
        Self::load_or_default(path)
    }

    /// Validates and persists this [`Config`] to `path` as pretty TOML (`ADR-004`: never writes literal secrets).
    pub fn save_to_path(&self, path: impl AsRef<Path>) -> Result<()> {
        self.validate()?;
        let path = path.as_ref();
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent).map_err(|err| OkspecError::io_with_path(parent, err))?;
        }

        let body = toml::to_string_pretty(self)
            .map_err(|err| OkspecError::Serialization(format!("Failed to serialize config TOML: {err}")))?;
        let header = "# okspec — Global Configuration (managed by `okspec config` / `okspec model`)\n\
                      # Security (ADR-004): never store literal API keys here — only env var names in `api_key_env`.\n\n";
        let full = format!("{header}{body}");
        fs::write(path, full.as_bytes()).map_err(|err| OkspecError::io_with_path(path, err))?;
        Ok(())
    }

    /// Validates and persists this [`Config`] to `~/.okspec/config.toml` (or `$OKSPEC_HOME/config.toml`).
    pub fn save_default(&self) -> Result<PathBuf> {
        let path = Self::default_config_path()?;
        self.save_to_path(&path)?;
        Ok(path)
    }

    /// Inserts or updates a BYOK provider entry from a [`ByokPreset`].
    pub fn upsert_byok_preset(&mut self, preset: &ByokPreset, model: String, api_key_env: String) {
        let existing = self.byok.get(preset.key);
        let base_url = existing
            .and_then(|c| c.base_url.clone())
            .or_else(|| preset.base_url.map(str::to_string));
        let input_cost = existing
            .and_then(|c| c.input_cost_per_1m_usd)
            .or(Some(preset.input_cost_per_1m_usd));
        let output_cost = existing
            .and_then(|c| c.output_cost_per_1m_usd)
            .or(Some(preset.output_cost_per_1m_usd));
        let timeout_secs = existing.map(|c| c.timeout_secs).unwrap_or_else(default_byok_timeout_secs);

        self.byok.insert(
            preset.key.to_string(),
            ByokProviderConfig {
                kind: preset.kind,
                base_url,
                api_key_env: api_key_env.trim().to_string(),
                model: model.trim().to_string(),
                enabled: true,
                input_cost_per_1m_usd: input_cost,
                output_cost_per_1m_usd: output_cost,
                timeout_secs,
            },
        );
    }

    /// Returns `true` if the environment variable named `env_var` is currently set and non-empty
    /// (without exposing its value).
    pub fn is_env_var_set(env_var: &str) -> bool {
        env::var(env_var)
            .map(|v| !v.trim().is_empty())
            .unwrap_or(false)
    }

    /// Validates numeric ranges, URLs, and secret-handling invariants (`ADR-004`, `NFR-003`).
    pub fn validate(&self) -> Result<()> {
        if !self.defaults.monthly_budget_usd.is_finite() || self.defaults.monthly_budget_usd < 0.0 {
            return Err(ConfigError::Validation(
                "`defaults.monthly_budget_usd` must be a finite number >= 0.0"
                    .to_string(),
            )
            .into());
        }

        if !self.defaults.kb_similarity_threshold.is_finite()
            || self.defaults.kb_similarity_threshold <= 0.0
            || self.defaults.kb_similarity_threshold > 1.0
        {
            return Err(ConfigError::Validation(
                "`defaults.kb_similarity_threshold` must be in the range (0.0, 1.0]".to_string(),
            )
            .into());
        }

        if self.defaults.local_context_token_limit == 0 {
            return Err(ConfigError::Validation(
                "`defaults.local_context_token_limit` must be greater than 0".to_string(),
            )
            .into());
        }

        if self.defaults.repo_scan_token_budget == 0 {
            return Err(ConfigError::Validation(
                "`defaults.repo_scan_token_budget` must be greater than 0".to_string(),
            )
            .into());
        }

        if self.defaults.ui_port == 0 {
            return Err(ConfigError::Validation(
                "`defaults.ui_port` must be a valid TCP port (>= 1)".to_string(),
            )
            .into());
        }

        validate_http_url("local.ollama.base_url", &self.local.ollama.base_url)?;

        if self.local.ollama.embed_model.trim().is_empty()
            || self.local.ollama.fast_model.trim().is_empty()
            || self.local.ollama.strong_model.trim().is_empty()
        {
            return Err(ConfigError::Validation(
                "`local.ollama` requires non-empty `embed_model`, `fast_model`, and `strong_model`"
                    .to_string(),
            )
            .into());
        }

        if let Some(lm) = &self.local.lm_studio {
            validate_http_url("local.lm_studio.base_url", &lm.base_url)?;
            if lm.fast_model.trim().is_empty() || lm.strong_model.trim().is_empty() {
                return Err(ConfigError::Validation(
                    "`local.lm_studio` requires non-empty `fast_model` and `strong_model`"
                        .to_string(),
                )
                .into());
            }
        }

        for (name, provider) in &self.byok {
            if provider.model.trim().is_empty() {
                return Err(ConfigError::Validation(format!(
                    "`byok.{name}.model` cannot be empty"
                ))
                .into());
            }

            validate_env_var_name(name, &provider.api_key_env)?;

            let effective_url = provider.effective_base_url(name)?;
            validate_http_url(&format!("byok.{name}.base_url"), &effective_url)?;

            for (label, value) in [
                ("input_cost_per_1m_usd", provider.input_cost_per_1m_usd),
                ("output_cost_per_1m_usd", provider.output_cost_per_1m_usd),
            ] {
                if let Some(cost) = value
                    && (!cost.is_finite() || cost < 0.0)
                {
                    return Err(ConfigError::Validation(format!(
                        "`byok.{name}.{label}` must be a finite number >= 0.0"
                    ))
                    .into());
                }
            }
        }

        if let Some(default_prov) = self
            .defaults
            .default_provider
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let is_builtin_local = default_prov.eq_ignore_ascii_case("auto")
                || default_prov.eq_ignore_ascii_case("ollama")
                || (default_prov.eq_ignore_ascii_case("lm_studio") && self.local.lm_studio.is_some());
            let is_known_byok = self.byok.contains_key(default_prov);
            if !is_builtin_local && !is_known_byok {
                return Err(ConfigError::Validation(format!(
                    "`defaults.default_provider` ('{default_prov}') must be 'ollama', 'lm_studio' (configured), 'auto', or a defined `[byok.<name>]` key"
                ))
                .into());
            }
        }

        Ok(())
    }

    /// Resolves a named BYOK provider including its redacted API key from the environment.
    pub fn resolve_byok_provider(&self, name: &str) -> Result<ResolvedByokProvider> {
        self.resolve_byok_provider_with(name, |key| env::var(key))
    }

    /// Resolves a named BYOK provider using an injected environment variable lookup function.
    pub fn resolve_byok_provider_with<F>(
        &self,
        name: &str,
        env_lookup: F,
    ) -> Result<ResolvedByokProvider>
    where
        F: Fn(&str) -> std::result::Result<String, env::VarError>,
    {
        let provider = self
            .byok
            .get(name)
            .ok_or_else(|| ConfigError::UnknownProvider {
                name: name.to_string(),
            })?;

        if !provider.enabled {
            return Err(ConfigError::ProviderDisabled {
                name: name.to_string(),
            }
            .into());
        }

        let base_url = provider.effective_base_url(name)?;
        let api_key = provider.resolve_api_key_with(name, env_lookup)?;

        Ok(ResolvedByokProvider {
            name: name.to_string(),
            kind: provider.kind,
            base_url,
            model: provider.model.clone(),
            api_key_env: provider.api_key_env.clone(),
            api_key,
            input_cost_per_1m_usd: provider.input_cost_per_1m_usd.unwrap_or(3.0),
            output_cost_per_1m_usd: provider.output_cost_per_1m_usd.unwrap_or(15.0),
            timeout_secs: provider.timeout_secs,
        })
    }

    /// Lists enabled BYOK provider names in deterministic alphabetical order.
    pub fn enabled_byok_providers(&self) -> Vec<&str> {
        self.byok
            .iter()
            .filter(|(_, cfg)| cfg.enabled)
            .map(|(name, _)| name.as_str())
            .collect()
    }
}

/// Checks whether a URL targets loopback (`127.0.0.1`, `localhost`, or `[::1]`) (`NFR-003`).
pub fn is_localhost_url(url: &str) -> bool {
    let trimmed = url.trim();
    let without_scheme = trimmed
        .strip_prefix("http://")
        .or_else(|| trimmed.strip_prefix("https://"));

    let Some(rest) = without_scheme else {
        return false;
    };

    let authority = rest.split('/').next().unwrap_or("");
    // Reject credentials prefix such as `localhost@evil.com`
    if authority.contains('@') {
        return false;
    }

    if authority.starts_with('[') {
        let host = authority.split(']').next().unwrap_or("");
        return host.eq_ignore_ascii_case("[::1");
    }

    let host = authority.split(':').next().unwrap_or("");
    host.eq_ignore_ascii_case("localhost") || host == "127.0.0.1"
}

fn validate_http_url(field: &str, url: &str) -> std::result::Result<(), OkspecError> {
    let trimmed = url.trim();
    if !(trimmed.starts_with("http://") || trimmed.starts_with("https://")) {
        return Err(ConfigError::Validation(format!(
            "`{field}` must start with `http://` or `https://`"
        ))
        .into());
    }
    let after_scheme = trimmed
        .strip_prefix("http://")
        .or_else(|| trimmed.strip_prefix("https://"))
        .unwrap_or("");
    if after_scheme.is_empty() || after_scheme.starts_with('/') {
        return Err(ConfigError::Validation(format!(
            "`{field}` must include a valid host"
        ))
        .into());
    }
    Ok(())
}

fn validate_env_var_name(provider: &str, env_var: &str) -> std::result::Result<(), ConfigError> {
    let trimmed = env_var.trim();
    if trimmed.is_empty() {
        return Err(ConfigError::Validation(format!(
            "`byok.{provider}.api_key_env` cannot be empty"
        )));
    }

    // Detect common literal API key prefixes without ever echoing the value back.
    let suspicious_prefixes = ["sk-", "AIza", "gsk_", "xai-", "ghp_", "Bearer ", "bearer "];
    if suspicious_prefixes
        .iter()
        .any(|prefix| trimmed.starts_with(prefix))
    {
        return Err(ConfigError::LiteralSecretDetected {
            provider: provider.to_string(),
        });
    }

    let mut chars = trimmed.chars();
    let valid_first = chars
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_');
    let valid_rest = chars.all(|c| c.is_ascii_alphanumeric() || c == '_');

    if !valid_first || !valid_rest {
        return Err(ConfigError::Validation(format!(
            "`byok.{provider}.api_key_env` must be a valid environment variable name \
             (ASCII letters, digits, and `_` only, e.g. `OPENROUTER_API_KEY`)"
        )));
    }

    Ok(())
}

fn default_monthly_budget_usd() -> f64 {
    5.0
}

fn default_kb_similarity_threshold() -> f32 {
    0.78
}

fn default_local_context_token_limit() -> usize {
    8_000
}

fn default_repo_scan_token_budget() -> usize {
    2_500
}

fn default_max_repair_retries() -> u8 {
    2
}

fn default_ui_port() -> u16 {
    7777
}

fn default_ollama_base_url() -> String {
    DEFAULT_OLLAMA_BASE_URL.to_string()
}

fn default_embed_model() -> String {
    "nomic-embed-text".to_string()
}

fn default_embed_num_gpu() -> u32 {
    0
}

fn default_fast_model() -> String {
    "qwen2.5:3b".to_string()
}

fn default_strong_model() -> String {
    "qwen2.5:7b".to_string()
}

fn default_keep_alive() -> String {
    "5m".to_string()
}

fn default_ollama_timeout_secs() -> u64 {
    180
}

fn default_lm_studio_base_url() -> String {
    "http://127.0.0.1:1234/v1".to_string()
}

fn default_enabled() -> bool {
    true
}

fn default_byok_timeout_secs() -> u64 {
    120
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    #[test]
    fn config_parses_config_example_toml_from_disk() {
        let example_path = Path::new(env!("CARGO_MANIFEST_DIR")).join("config.example.toml");
        let cfg = Config::load_from_path(&example_path)
            .expect("config.example.toml debe parsearse y validarse sin errores");

        assert_eq!(cfg.defaults.profile, Profile::Full);
        assert_eq!(cfg.defaults.privacy_mode, PrivacyMode::AskBeforeCloud);
        assert!((cfg.defaults.monthly_budget_usd - 5.0).abs() < f64::EPSILON);
        assert!((cfg.defaults.kb_similarity_threshold - 0.78).abs() < 1e-6);
        assert_eq!(cfg.defaults.local_context_token_limit, 8_000);
        assert_eq!(cfg.defaults.repo_scan_token_budget, 2_500);
        assert_eq!(cfg.defaults.max_repair_retries, 2);
        assert_eq!(cfg.defaults.ui_port, 7777);

        assert_eq!(cfg.local.ollama.base_url, "http://127.0.0.1:11434");
        assert_eq!(cfg.local.ollama.embed_model, "nomic-embed-text");
        assert_eq!(cfg.local.ollama.embed_num_gpu, 0);
        assert_eq!(cfg.local.ollama.fast_model, "qwen2.5:3b");
        assert_eq!(cfg.local.ollama.strong_model, "qwen2.5:7b");
        assert_eq!(cfg.local.ollama.keep_alive, "5m");

        assert_eq!(
            cfg.enabled_byok_providers(),
            vec!["anthropic", "gemini", "openrouter"]
        );
        assert_eq!(cfg.byok["openrouter"].kind, ByokKind::OpenaiCompat);
        assert_eq!(cfg.byok["gemini"].kind, ByokKind::Gemini);
        assert_eq!(cfg.byok["anthropic"].kind, ByokKind::Anthropic);
    }

    #[test]
    fn config_empty_toml_uses_local_first_defaults() {
        let cfg = Config::from_toml_str("", "empty.toml").expect("TOML vacío debe usar defaults");

        assert_eq!(cfg.defaults.profile, Profile::Full);
        assert_eq!(cfg.defaults.privacy_mode, PrivacyMode::AskBeforeCloud);
        assert_eq!(cfg.local.ollama.embed_num_gpu, 0);
        assert_eq!(cfg.local.ollama.strong_model, "qwen2.5:7b");
        assert!(cfg.byok.is_empty());
    }

    #[test]
    fn config_load_or_default_handles_missing_file() {
        let temp = tempfile::tempdir().expect("tempdir");
        let missing = temp.path().join("does-not-exist.toml");

        let cfg = Config::load_or_default(&missing).expect("archivo ausente debe retornar default");
        assert_eq!(cfg.defaults.profile, Profile::Full);
        assert_eq!(cfg.local.ollama.base_url, DEFAULT_OLLAMA_BASE_URL);
    }

    #[test]
    fn config_secret_string_redacts_in_debug_and_display() {
        let raw_token = "sk-live-super-secret-value-987654";
        let secret = SecretString::new(raw_token);

        let debug_output = format!("{secret:?}");
        let display_output = format!("{secret}");

        assert_eq!(debug_output, "[REDACTED]");
        assert_eq!(display_output, "[REDACTED]");
        assert!(!debug_output.contains(raw_token));
        assert!(!display_output.contains(raw_token));
        assert_eq!(secret.expose_secret(), raw_token);
        assert_eq!(secret.len(), raw_token.len());
        assert!(!secret.is_empty());
    }

    #[test]
    fn config_resolved_byok_provider_hides_secret_in_debug() {
        let example_path = Path::new(env!("CARGO_MANIFEST_DIR")).join("config.example.toml");
        let cfg = Config::load_from_path(&example_path).expect("load example");

        let fake_secret = "AIzaSyFakeSecretDoNotLeak123456";
        let env_map = HashMap::from([("GEMINI_API_KEY", fake_secret)]);

        let resolved = cfg
            .resolve_byok_provider_with("gemini", |k| {
                env_map
                    .get(k)
                    .map(|v| (*v).to_string())
                    .ok_or(env::VarError::NotPresent)
            })
            .expect("resolve gemini");

        let debug_repr = format!("{resolved:?}");
        assert!(debug_repr.contains("[REDACTED]"));
        assert!(!debug_repr.contains(fake_secret));
        assert_eq!(resolved.base_url, DEFAULT_GEMINI_BASE_URL);
        assert_eq!(resolved.api_key.expose_secret(), fake_secret);
    }

    #[test]
    fn config_missing_and_empty_api_key_env_return_safe_errors() {
        let example_path = Path::new(env!("CARGO_MANIFEST_DIR")).join("config.example.toml");
        let cfg = Config::load_from_path(&example_path).expect("load example");

        let missing_err = cfg
            .resolve_byok_provider_with("anthropic", |_| Err(env::VarError::NotPresent))
            .expect_err("falta variable de entorno");
        let missing_msg = missing_err.to_string();
        assert!(missing_msg.contains("ANTHROPIC_API_KEY"));
        assert!(missing_msg.contains("anthropic"));

        let empty_err = cfg
            .resolve_byok_provider_with("anthropic", |_| Ok("   ".to_string()))
            .expect_err("variable vacía");
        assert!(matches!(
            empty_err,
            OkspecError::Config(ConfigError::EmptyApiKeyEnv { .. })
        ));
    }

    #[test]
    fn config_rejects_literal_secret_in_api_key_env_without_echoing_it() {
        let leaked_value = "sk-ant-api03-LITERAL-SECRET-NEVER-ECHO";
        let raw_toml = format!(
            r#"
[byok.anthropic]
kind = "anthropic"
api_key_env = "{leaked_value}"
model = "claude-sonnet-4-20250514"
"#
        );

        let err = Config::from_toml_str(&raw_toml, "bad.toml")
            .expect_err("debe rechazar clave literal en api_key_env");

        assert!(matches!(
            err,
            OkspecError::Config(ConfigError::LiteralSecretDetected { .. })
        ));
        assert!(!err.to_string().contains(leaked_value));
        assert!(!format!("{err:?}").contains(leaked_value));
    }

    #[test]
    fn config_rejects_invalid_budget_threshold_and_missing_openai_base_url() {
        let bad_budget = r#"
[defaults]
monthly_budget_usd = -1.0
"#;
        assert!(Config::from_toml_str(bad_budget, "bad_budget.toml").is_err());

        let bad_threshold = r#"
[defaults]
kb_similarity_threshold = 1.25
"#;
        assert!(Config::from_toml_str(bad_threshold, "bad_threshold.toml").is_err());

        let missing_url = r#"
[byok.openrouter]
kind = "openai_compat"
api_key_env = "OPENROUTER_API_KEY"
model = "openai/gpt-4o-mini"
"#;
        assert!(Config::from_toml_str(missing_url, "missing_url.toml").is_err());
    }

    #[test]
    fn config_disabled_byok_provider_returns_error_on_resolve() {
        let raw_toml = r#"
[byok.gemini]
kind = "gemini"
api_key_env = "GEMINI_API_KEY"
model = "gemini-2.5-pro"
enabled = false
"#;
        let cfg = Config::from_toml_str(raw_toml, "disabled.toml").expect("parse");
        assert!(cfg.enabled_byok_providers().is_empty());

        let err = cfg
            .resolve_byok_provider_with("gemini", |_| Ok("dummy".to_string()))
            .expect_err("proveedor deshabilitado no debe resolverse");
        assert!(matches!(
            err,
            OkspecError::Config(ConfigError::ProviderDisabled { .. })
        ));
    }

    #[test]
    fn config_detects_localhost_urls_strictly() {
        assert!(is_localhost_url("http://127.0.0.1:11434"));
        assert!(is_localhost_url("http://localhost:11434/api/chat"));
        assert!(is_localhost_url("https://[::1]:7777"));
        assert!(!is_localhost_url("https://openrouter.ai/api/v1"));
        assert!(!is_localhost_url("http://127.0.0.1.evil.com:11434"));
        assert!(!is_localhost_url("http://localhost@evil.com/api"));
    }

    #[test]
    fn config_save_and_reload_roundtrip_and_default_provider_validation() {
        let temp = tempfile::tempdir().expect("tempdir");
        let cfg_path = temp.path().join("nested").join("config.toml");

        let mut cfg = Config::default();
        let gemini_preset = BUILTIN_BYOK_PRESETS
            .iter()
            .find(|p| p.key == "gemini")
            .expect("gemini preset");
        cfg.upsert_byok_preset(
            gemini_preset,
            "gemini-2.5-flash".to_string(),
            "GEMINI_API_KEY".to_string(),
        );
        cfg.defaults.default_provider = Some("gemini".to_string());
        cfg.defaults.privacy_mode = PrivacyMode::AutoWithBudget;
        cfg.defaults.monthly_budget_usd = 10.0;

        cfg.save_to_path(&cfg_path).expect("save config.toml");
        let reloaded = Config::load_from_path(&cfg_path).expect("reload config.toml");

        assert_eq!(reloaded.defaults.default_provider.as_deref(), Some("gemini"));
        assert_eq!(reloaded.defaults.privacy_mode, PrivacyMode::AutoWithBudget);
        assert!((reloaded.defaults.monthly_budget_usd - 10.0).abs() < f64::EPSILON);
        assert_eq!(reloaded.byok["gemini"].model, "gemini-2.5-flash");
        assert_eq!(reloaded.byok["gemini"].api_key_env, "GEMINI_API_KEY");

        // Rejects unknown default_provider.
        let mut invalid_default = reloaded.clone();
        invalid_default.defaults.default_provider = Some("nonexistent".to_string());
        assert!(invalid_default.save_to_path(&cfg_path).is_err());

        // Rejects literal API key before writing to disk (`ADR-004`).
        let mut leaked = Config::default();
        leaked.upsert_byok_preset(
            gemini_preset,
            "gemini-2.5-flash".to_string(),
            "AIzaSyLiteralSecretMustNeverSave".to_string(),
        );
        let leak_err = leaked
            .save_to_path(temp.path().join("never.toml"))
            .expect_err("must reject literal secret on save");
        assert!(matches!(
            leak_err,
            OkspecError::Config(ConfigError::LiteralSecretDetected { .. })
        ));
        assert!(!temp.path().join("never.toml").exists());
    }
}
