//! SDD artifact model: YAML frontmatter parsing, traceable ID extraction
//! (`INT-NNN`, `REQ-NNN`, `NFR-NNN`, `ADR-NNN`, `TASK-NNN`), deterministic
//! lowercase `SHA-256` hashing, and `docs/sdd/lock.json` persistence
//! (`REQ-002`, `REQ-005`, `ADR-001`).

use crate::config::Profile;
use crate::error::{LintError, OkspecError, Result};
use crate::storage::{GateStatus, Phase, ProjectMode};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::{self, Write as _};
use std::fs;
use std::path::{Path, PathBuf};

/// Current schema version for `docs/sdd/lock.json`.
pub const LOCKFILE_SCHEMA_VERSION: u32 = 1;

/// Canonical prefixes for traceable SDD identifiers (`LINT-002`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "UPPERCASE")]
pub enum IdPrefix {
    Int,
    Req,
    Nfr,
    Adr,
    Task,
}

impl IdPrefix {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Int => "INT",
            Self::Req => "REQ",
            Self::Nfr => "NFR",
            Self::Adr => "ADR",
            Self::Task => "TASK",
        }
    }

    fn from_prefix_str(s: &str) -> Option<Self> {
        match s {
            "INT" => Some(Self::Int),
            "REQ" => Some(Self::Req),
            "NFR" => Some(Self::Nfr),
            "ADR" => Some(Self::Adr),
            "TASK" => Some(Self::Task),
            _ => None,
        }
    }
}

impl fmt::Display for IdPrefix {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Strongly-typed traceable SDD identifier matching `^(INT|REQ|NFR|ADR|TASK)-\d{3}$`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct ArtifactId {
    pub prefix: IdPrefix,
    pub number: u16,
    pub raw: String,
}

impl ArtifactId {
    /// Parses a standalone token strictly matching `^(INT|REQ|NFR|ADR|TASK)-\d{3}$`.
    pub fn parse(token: &str) -> Option<Self> {
        let (prefix_str, num_str) = token.split_once('-')?;
        let prefix = IdPrefix::from_prefix_str(prefix_str)?;
        if num_str.len() != 3 || !num_str.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        let number = num_str.parse::<u16>().ok()?;
        Some(Self {
            prefix,
            number,
            raw: token.to_string(),
        })
    }
}

impl fmt::Display for ArtifactId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.raw)
    }
}

/// A traceable ID explicitly declared (defined) at a specific 1-based line in a Markdown artifact.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeclaredId {
    pub id: ArtifactId,
    /// 1-based line number in the body (or `0` when declared in YAML frontmatter `id:`).
    pub line: usize,
}

/// Typed YAML frontmatter shared by `00-intent.md`, `01-spec.md`, `02-architecture.md`,
/// `adrs/ADR-*.md`, and `03-plan.md`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArtifactFrontmatter {
    pub id: String,
    pub project: String,
    pub phase: Phase,

    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile: Option<Profile>,

    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<ProjectMode>,

    pub status: GateStatus,

    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub derived_from: Vec<String>,

    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub upstream_hash: Option<String>,

    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<u32>,

    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_at: Option<String>,

    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approved_at: Option<String>,
}

/// Parsed Markdown SDD artifact with frontmatter, body, and deterministic `SHA-256` digest.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArtifactDocument {
    pub path: Option<PathBuf>,
    pub frontmatter: ArtifactFrontmatter,
    pub body: String,
    /// Number of lines preceding `body` (i.e. frontmatter lines including `---` delimiters),
    /// so `body_line_offset + body_line` yields the exact 1-based line number in the full file.
    pub body_line_offset: usize,
    /// Lowercase 64-char hexadecimal `SHA-256` of the exact source bytes.
    pub sha256: String,
}

impl ArtifactDocument {
    /// Reads an artifact from disk, hashes its exact raw bytes, and parses YAML frontmatter.
    pub fn from_file(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref();
        let bytes = fs::read(path).map_err(|err| OkspecError::io_with_path(path, err))?;
        let sha256 = sha256_bytes(&bytes);
        let content = String::from_utf8(bytes).map_err(|err| LintError::InvalidFrontmatter {
            path: path.to_path_buf(),
            reason: format!("File does not contain valid UTF-8: {err}"),
        })?;

        Self::parse_with_hash(&content, Some(path.to_path_buf()), sha256)
    }

    /// Parses an in-memory Markdown artifact string and computes its `SHA-256` hash.
    pub fn parse(content: &str, path: Option<PathBuf>) -> Result<Self> {
        let sha256 = sha256_str(content);
        Self::parse_with_hash(content, path, sha256)
    }

    fn parse_with_hash(content: &str, path: Option<PathBuf>, sha256: String) -> Result<Self> {
        let display_path = path
            .clone()
            .unwrap_or_else(|| PathBuf::from("<in-memory.md>"));
        let (yaml_block, body) = split_frontmatter(content, &display_path)?;
        let body_byte_offset = (body.as_ptr() as usize).saturating_sub(content.as_ptr() as usize);
        let body_line_offset = content[..body_byte_offset]
            .bytes()
            .filter(|&b| b == b'\n')
            .count();

        let frontmatter: ArtifactFrontmatter =
            serde_yaml::from_str(yaml_block).map_err(|err| LintError::InvalidFrontmatter {
                path: display_path,
                reason: err.to_string(),
            })?;

        Ok(Self {
            path,
            frontmatter,
            body: body.to_string(),
            body_line_offset,
            sha256,
        })
    }

    /// Serializes frontmatter + body back to Markdown with LF line endings.
    pub fn render_markdown(&self) -> Result<String> {
        let yaml = serde_yaml::to_string(&self.frontmatter)
            .map_err(|err| OkspecError::Serialization(err.to_string()))?;
        let yaml_trimmed = yaml.trim_end_matches('\n');
        let mut rendered = String::with_capacity(yaml_trimmed.len() + self.body.len() + 16);
        rendered.push_str("---\n");
        rendered.push_str(yaml_trimmed);
        rendered.push_str("\n---\n");
        rendered.push_str(&self.body);
        Ok(rendered)
    }

    /// Extracts all unique valid traceable IDs mentioned across `derived_from` and body.
    pub fn all_mentioned_ids(&self) -> Vec<ArtifactId> {
        let mut seen = BTreeSet::new();
        let mut out = Vec::new();

        for raw in &self.frontmatter.derived_from {
            if let Some(id) = ArtifactId::parse(raw.trim())
                && seen.insert(id.raw.clone())
            {
                out.push(id);
            }
        }

        for id in extract_unique_ids(&self.body) {
            if seen.insert(id.raw.clone()) {
                out.push(id);
            }
        }

        out
    }

    /// Extracts IDs explicitly declared in this artifact (frontmatter `id` if it is a
    /// traceable ID such as `ADR-001`, plus heading/bullet declarations in the body).
    pub fn declared_ids(&self) -> Vec<DeclaredId> {
        let mut declared = Vec::new();
        let mut seen_frontmatter_id = false;

        if let Some(id) = ArtifactId::parse(self.frontmatter.id.trim()) {
            declared.push(DeclaredId { id, line: 0 });
            seen_frontmatter_id = true;
        }

        let body_declarations = extract_declared_ids(&self.body);
        let mut skipped_frontmatter_match = false;
        for item in body_declarations {
            // Avoid duplicating `INT-001` once when `00-intent.md` has both `id: INT-001` in
            // frontmatter and a single `- **`INT-001`**` declaration in Section 2.
            if seen_frontmatter_id
                && !skipped_frontmatter_match
                && item.id.raw == self.frontmatter.id.trim()
            {
                skipped_frontmatter_match = true;
                continue;
            }
            declared.push(item);
        }

        declared
    }
}

/// Splits leading YAML frontmatter delimited by `---` lines from the Markdown body.
pub fn split_frontmatter<'a>(content: &'a str, path: &Path) -> Result<(&'a str, &'a str)> {
    let trimmed_bom = content.strip_prefix('\u{feff}').unwrap_or(content);

    let after_open = if let Some(rest) = trimmed_bom.strip_prefix("---\r\n") {
        rest
    } else if let Some(rest) = trimmed_bom.strip_prefix("---\n") {
        rest
    } else {
        return Err(LintError::InvalidFrontmatter {
            path: path.to_path_buf(),
            reason: "Missing opening `---` YAML frontmatter delimiter".to_string(),
        }
        .into());
    };

    let mut offset = 0;
    for line in after_open.split_inclusive('\n') {
        let clean = line.trim_end_matches(['\r', '\n']);
        if clean == "---" {
            let yaml = &after_open[..offset];
            let body = &after_open[offset + line.len()..];
            if yaml.trim().is_empty() {
                return Err(LintError::InvalidFrontmatter {
                    path: path.to_path_buf(),
                    reason: "YAML frontmatter block is empty".to_string(),
                }
                .into());
            }
            if let Some(heading_line) = yaml.lines().find(|l| {
                let t = l.trim_start();
                t.starts_with("# ") || t.starts_with("## ") || t.starts_with("### ")
            }) {
                return Err(LintError::InvalidFrontmatter {
                    path: path.to_path_buf(),
                    reason: format!(
                        "YAML frontmatter contains Markdown headings ('{}'). \
                         Place the closing `---` line immediately after the last YAML field \
                         (e.g. `created_at`) and remove any stray `---` at the end of the document.",
                        heading_line.trim()
                    ),
                }
                .into());
            }
            return Ok((yaml, body));
        }
        offset += line.len();
    }

    // Handle closing `---` at EOF without trailing newline.
    if after_open.trim_end_matches('\r') == "---" {
        return Err(LintError::InvalidFrontmatter {
            path: path.to_path_buf(),
            reason: "YAML frontmatter block is empty".to_string(),
        }
        .into());
    }

    Err(LintError::InvalidFrontmatter {
        path: path.to_path_buf(),
        reason: "Missing closing `---` YAML frontmatter delimiter".to_string(),
    }
    .into())
}

/// Computes a deterministic lowercase 64-character hexadecimal `SHA-256` digest over bytes.
pub fn sha256_bytes(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut hex = String::with_capacity(64);
    for byte in digest {
        let _ = write!(&mut hex, "{byte:02x}");
    }
    hex
}

/// Computes a deterministic lowercase `SHA-256` digest over a UTF-8 string.
pub fn sha256_str(text: &str) -> String {
    sha256_bytes(text.as_bytes())
}

/// Computes the deterministic lowercase `SHA-256` digest of a file's raw bytes on disk.
pub fn sha256_file(path: impl AsRef<Path>) -> Result<String> {
    let path = path.as_ref();
    let bytes = fs::read(path).map_err(|err| OkspecError::io_with_path(path, err))?;
    Ok(sha256_bytes(&bytes))
}

/// Extracts all unique valid traceable IDs (`INT/REQ/NFR/ADR/TASK-NNN`) in order of appearance.
pub fn extract_unique_ids(text: &str) -> Vec<ArtifactId> {
    let mut seen = BTreeSet::new();
    let mut results = Vec::new();

    for id in scan_ids_in_str(text) {
        if seen.insert(id.raw.clone()) {
            results.push(id);
        }
    }

    results
}

/// Extracts all unique valid traceable IDs matching a specific [`IdPrefix`].
pub fn extract_ids_by_prefix(text: &str, prefix: IdPrefix) -> Vec<ArtifactId> {
    extract_unique_ids(text)
        .into_iter()
        .filter(|id| id.prefix == prefix)
        .collect()
}

/// Extracts IDs that are explicitly **declared** (defined) in Markdown headings (`### \`REQ-001\``)
/// or top-level definition bullets (`- **\`INT-001\`** — ...`, `- **\`NFR-001\`** — ...`).
///
/// Skips fenced code blocks (` ``` `) so Mermaid diagrams or examples are never treated as
/// duplicate declarations.
pub fn extract_declared_ids(body: &str) -> Vec<DeclaredId> {
    let mut declared = Vec::new();
    let mut in_code_fence = false;

    for (idx, raw_line) in body.lines().enumerate() {
        let line_num = idx + 1;
        let trimmed = raw_line.trim();

        if trimmed.starts_with("```") {
            in_code_fence = !in_code_fence;
            continue;
        }
        if in_code_fence {
            continue;
        }

        // Case 1: Markdown heading starting with `#`, e.g. `### `REQ-001` — ...` or `### TASK-001: ...`
        if trimmed.starts_with('#') {
            let heading_text = trimmed.trim_start_matches('#').trim();
            if let Some(id) = leading_artifact_id(heading_text) {
                declared.push(DeclaredId { id, line: line_num });
            }
            continue;
        }

        // Case 2: Unordered list definition item, e.g. `- **`INT-001`** — ...` or `- `NFR-001`: ...`
        if let Some(rest) = trimmed
            .strip_prefix("- ")
            .or_else(|| trimmed.strip_prefix("* "))
            && let Some(id) = leading_artifact_id(rest.trim())
        {
            declared.push(DeclaredId { id, line: line_num });
            continue;
        }

        // Case 3: Ordered list definition item, e.g. `1. ADR-001: ...` or `2) **ADR-002** — ...`
        let digit_len = trimmed.bytes().take_while(|b| b.is_ascii_digit()).count();
        if digit_len > 0 {
            let after_digits = &trimmed[digit_len..];
            if let Some(rest) = after_digits
                .strip_prefix(". ")
                .or_else(|| after_digits.strip_prefix(") "))
                && let Some(id) = leading_artifact_id(rest.trim())
            {
                declared.push(DeclaredId { id, line: line_num });
            }
        }
    }

    declared
}

/// Detects near-miss malformed IDs (e.g., `REQ-1`, `REQ-12`, `TASK-1000`) with 1-based line numbers.
///
/// Useful for Spec Linter rule `LINT-002`. Skips fenced code blocks.
pub fn find_malformed_ids(body: &str) -> Vec<(usize, String)> {
    let prefixes = ["INT-", "REQ-", "NFR-", "ADR-", "TASK-"];
    let mut malformed = Vec::new();
    let mut in_code_fence = false;

    for (idx, line) in body.lines().enumerate() {
        let line_num = idx + 1;
        if line.trim_start().starts_with("```") {
            in_code_fence = !in_code_fence;
            continue;
        }
        if in_code_fence {
            continue;
        }

        let bytes = line.as_bytes();
        let mut i = 0;
        while i < bytes.len() {
            if !line.is_char_boundary(i) {
                i += 1;
                continue;
            }
            let mut matched_prefix: Option<&str> = None;
            for prefix in prefixes {
                if line[i..].starts_with(prefix) && is_left_boundary(bytes, i) {
                    matched_prefix = Some(prefix);
                    break;
                }
            }

            if let Some(prefix) = matched_prefix {
                let digits_start = i + prefix.len();
                let mut end = digits_start;
                while end < bytes.len() && bytes[end].is_ascii_digit() {
                    end += 1;
                }
                let digit_count = end - digits_start;
                // Only flag tokens that actually have digits after the dash (avoids prose like `REQ-NNN`).
                if digit_count > 0 && is_right_boundary(bytes, end) && digit_count != 3 {
                    malformed.push((line_num, line[i..end].to_string()));
                }
                i = end.max(i + 1);
            } else {
                i += 1;
            }
        }
    }

    malformed
}

fn leading_artifact_id(text: &str) -> Option<ArtifactId> {
    let cleaned = text.trim_start_matches(['*', '_', '`', '[', ' ']);
    let token_end = cleaned
        .find(|c: char| !(c.is_ascii_alphanumeric() || c == '-'))
        .unwrap_or(cleaned.len());
    let candidate = &cleaned[..token_end];
    ArtifactId::parse(candidate)
}

fn scan_ids_in_str(text: &str) -> Vec<ArtifactId> {
    let prefixes = ["INT-", "REQ-", "NFR-", "ADR-", "TASK-"];
    let bytes = text.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;

    while i < bytes.len() {
        let mut found: Option<ArtifactId> = None;
        for prefix in prefixes {
            let total_len = prefix.len() + 3;
            if i + total_len <= bytes.len()
                && text.is_char_boundary(i)
                && text[i..].starts_with(prefix)
                && is_left_boundary(bytes, i)
                && is_right_boundary(bytes, i + total_len)
            {
                let candidate = &text[i..i + total_len];
                if let Some(id) = ArtifactId::parse(candidate) {
                    found = Some(id);
                    break;
                }
            }
        }

        if let Some(id) = found {
            let step = id.raw.len();
            out.push(id);
            i += step;
        } else {
            i += 1;
        }
    }

    out
}

fn is_left_boundary(bytes: &[u8], idx: usize) -> bool {
    if idx == 0 {
        return true;
    }
    let prev = bytes[idx - 1];
    !(prev.is_ascii_alphanumeric() || prev == b'_')
}

fn is_right_boundary(bytes: &[u8], idx: usize) -> bool {
    if idx >= bytes.len() {
        return true;
    }
    let next = bytes[idx];
    !(next.is_ascii_alphanumeric() || next == b'_')
}

// =============================================================================
// docs/sdd/lock.json — Git-versioned deterministic hash seal
// =============================================================================

/// Individual ADR file hash entry inside `g2_arch` in `docs/sdd/lock.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AdrLockEntry {
    pub id: String,
    pub path: String,
    pub sha256: String,
}

/// Lock state for a single gate inside `docs/sdd/lock.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GateLockEntry {
    pub status: GateStatus,
    pub artifact: String,

    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha256: Option<String>,

    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub adrs: Vec<AdrLockEntry>,

    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub upstream_hash: Option<String>,

    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approved_at: Option<String>,

    #[serde(default)]
    pub ids: Vec<String>,
}

/// Discrepancy detected when re-hashing an approved artifact on disk against `lock.json`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HashMismatch {
    pub phase: Phase,
    pub relative_path: String,
    pub expected_sha256: String,
    pub actual_sha256: Option<String>,
}

/// Deterministic Git-versioned lockfile (`docs/sdd/lock.json`) compatible with
/// the dogfooding lockfile sealed during `G0..G3`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LockFile {
    pub schema_version: u32,
    pub project: String,
    pub mode: ProjectMode,
    pub profile: Profile,
    pub gates: BTreeMap<Phase, GateLockEntry>,
}

impl LockFile {
    /// Returns the conventional path `<project_root>/docs/sdd/lock.json`.
    pub fn default_path(project_root: impl AsRef<Path>) -> PathBuf {
        project_root.as_ref().join("docs").join("sdd").join("lock.json")
    }

    /// Creates a new initialized lockfile with `Pending` gates for the selected [`Profile`].
    pub fn new(project: impl Into<String>, mode: ProjectMode, profile: Profile) -> Self {
        let mut gates = BTreeMap::new();
        for &phase in Phase::for_profile(profile) {
            gates.insert(
                phase,
                GateLockEntry {
                    status: GateStatus::Pending,
                    artifact: phase.artifact_rel_path().to_string(),
                    sha256: None,
                    adrs: Vec::new(),
                    upstream_hash: None,
                    approved_at: None,
                    ids: Vec::new(),
                },
            );
        }

        Self {
            schema_version: LOCKFILE_SCHEMA_VERSION,
            project: project.into(),
            mode,
            profile,
            gates,
        }
    }

    /// Loads and deserializes `docs/sdd/lock.json` from disk.
    pub fn load(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref();
        let raw = fs::read_to_string(path).map_err(|err| OkspecError::io_with_path(path, err))?;
        serde_json::from_str(&raw).map_err(|err| {
            OkspecError::Serialization(format!(
                "Error al parsear lockfile '{}': {err}",
                path.display()
            ))
        })
    }

    /// Serializes and writes `docs/sdd/lock.json` deterministically (pretty JSON + trailing LF).
    pub fn save(&self, path: impl AsRef<Path>) -> Result<()> {
        let path = path.as_ref();
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent).map_err(|err| OkspecError::io_with_path(parent, err))?;
        }

        let mut json = serde_json::to_string_pretty(self)
            .map_err(|err| OkspecError::Serialization(err.to_string()))?;
        json.push('\n');

        fs::write(path, json).map_err(|err| OkspecError::io_with_path(path, err))?;
        Ok(())
    }

    /// Recomputes `SHA-256` digests for every sealed artifact (and ADR) in `lock.json`
    /// and returns all mismatches (empty `Vec` means 100 % integrity).
    pub fn verify_hashes(&self, project_root: impl AsRef<Path>) -> Result<Vec<HashMismatch>> {
        let root = project_root.as_ref();
        let mut mismatches = Vec::new();

        for (&phase, entry) in &self.gates {
            if let Some(expected) = &entry.sha256 {
                let full_path = root.join(&entry.artifact);
                let actual = match sha256_file(&full_path) {
                    Ok(hash) => Some(hash),
                    Err(OkspecError::Io { source, .. })
                        if source.kind() == std::io::ErrorKind::NotFound =>
                    {
                        None
                    }
                    Err(err) => return Err(err),
                };

                if actual.as_deref() != Some(expected.as_str()) {
                    mismatches.push(HashMismatch {
                        phase,
                        relative_path: entry.artifact.clone(),
                        expected_sha256: expected.clone(),
                        actual_sha256: actual,
                    });
                }
            }

            for adr in &entry.adrs {
                let adr_path = root.join(&adr.path);
                let actual = match sha256_file(&adr_path) {
                    Ok(hash) => Some(hash),
                    Err(OkspecError::Io { source, .. })
                        if source.kind() == std::io::ErrorKind::NotFound =>
                    {
                        None
                    }
                    Err(err) => return Err(err),
                };

                if actual.as_deref() != Some(adr.sha256.as_str()) {
                    mismatches.push(HashMismatch {
                        phase,
                        relative_path: adr.path.clone(),
                        expected_sha256: adr.sha256.clone(),
                        actual_sha256: actual,
                    });
                }
            }
        }

        Ok(mismatches)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn repo_root() -> &'static Path {
        Path::new(env!("CARGO_MANIFEST_DIR"))
    }

    #[test]
    fn artifact_parses_real_repo_sdd_docs_and_reproduces_lockfile_hashes() {
        let root = repo_root();
        let lock_path = LockFile::default_path(root);
        let lock = LockFile::load(&lock_path)
            .expect("debe cargar docs/sdd/lock.json del dogfooding real");

        assert_eq!(lock.schema_version, 1);
        assert_eq!(lock.project, "okspec");
        assert_eq!(lock.mode, ProjectMode::Greenfield);
        assert_eq!(lock.profile, Profile::Full);
        assert_eq!(lock.gates.len(), 4);

        // Verify every gate artifact and ADR reproduces its exact SHA-256 hash.
        let mismatches = lock
            .verify_hashes(root)
            .expect("verify_hashes no debe fallar");
        assert!(
            mismatches.is_empty(),
            "Todos los hashes SHA-256 reales de docs/sdd/ deben coincidir con lock.json: {mismatches:?}"
        );

        // Parse each gate Markdown document and verify frontmatter & declared IDs.
        let g0 = ArtifactDocument::from_file(root.join("docs/sdd/00-intent.md"))
            .expect("parse 00-intent.md");
        assert_eq!(g0.frontmatter.phase, Phase::G0Intent);
        assert_eq!(g0.frontmatter.status, GateStatus::Approved);
        assert_eq!(
            Some(g0.sha256.as_str()),
            lock.gates[&Phase::G0Intent].sha256.as_deref()
        );
        let g0_ids: Vec<String> = g0.declared_ids().into_iter().map(|d| d.id.raw).collect();
        assert_eq!(g0_ids, lock.gates[&Phase::G0Intent].ids);

        let g1 = ArtifactDocument::from_file(root.join("docs/sdd/01-spec.md"))
            .expect("parse 01-spec.md");
        assert_eq!(g1.frontmatter.phase, Phase::G1Spec);
        assert_eq!(g1.frontmatter.version, Some(2));
        assert_eq!(
            Some(g1.sha256.as_str()),
            lock.gates[&Phase::G1Spec].sha256.as_deref()
        );
        let g1_ids: Vec<String> = g1.declared_ids().into_iter().map(|d| d.id.raw).collect();
        assert_eq!(g1_ids, lock.gates[&Phase::G1Spec].ids);

        let g2 = ArtifactDocument::from_file(root.join("docs/sdd/02-architecture.md"))
            .expect("parse 02-architecture.md");
        assert_eq!(g2.frontmatter.phase, Phase::G2Arch);
        assert_eq!(
            Some(g2.sha256.as_str()),
            lock.gates[&Phase::G2Arch].sha256.as_deref()
        );

        for adr_entry in &lock.gates[&Phase::G2Arch].adrs {
            let adr_doc = ArtifactDocument::from_file(root.join(&adr_entry.path))
                .expect("parse real ADR file");
            assert_eq!(adr_doc.frontmatter.id, adr_entry.id);
            assert_eq!(adr_doc.frontmatter.phase, Phase::G2Arch);
            assert_eq!(adr_doc.sha256, adr_entry.sha256);
        }

        let g3 = ArtifactDocument::from_file(root.join("docs/sdd/03-plan.md"))
            .expect("parse 03-plan.md");
        assert_eq!(g3.frontmatter.phase, Phase::G3Plan);
        assert_eq!(
            Some(g3.sha256.as_str()),
            lock.gates[&Phase::G3Plan].sha256.as_deref()
        );
        let g3_ids: Vec<String> = g3.declared_ids().into_iter().map(|d| d.id.raw).collect();
        assert_eq!(g3_ids, lock.gates[&Phase::G3Plan].ids);

        // Verify Spanish UTF-8 docs parse without panic and have zero malformed IDs.
        for doc in [&g0, &g1, &g2, &g3] {
            assert!(
                find_malformed_ids(&doc.body).is_empty(),
                "No debe haber IDs malformados en {:?}",
                doc.path
            );
        }
    }

    #[test]
    fn artifact_id_extraction_respects_boundaries_and_detects_malformed() {
        let sample = r#"
# Spec
Ver `REQ-001`, **ADR-002**, TASK-010 y NFR-005.
Ignorar MYREQ-001, REQ-0012, REQ-01 y REQ-NNN.
```mermaid
flowchart LR
    T1["TASK-001"] --> T2["TASK-99"]
```
- **`INT-001`** — Objetivo raíz
### `REQ-001` — Historia
"#;

        let all = extract_unique_ids(sample);
        let raw_all: Vec<&str> = all.iter().map(|i| i.raw.as_str()).collect();
        assert_eq!(
            raw_all,
            vec!["REQ-001", "ADR-002", "TASK-010", "NFR-005", "TASK-001", "INT-001"]
        );

        let declared: Vec<String> = extract_declared_ids(sample)
            .into_iter()
            .map(|d| d.id.raw)
            .collect();
        assert_eq!(declared, vec!["INT-001", "REQ-001"]);

        // Malformed IDs outside fenced code blocks (`REQ-0012` and `REQ-01`), ignoring `TASK-99` inside mermaid fence.
        let malformed = find_malformed_ids(sample);
        assert_eq!(
            malformed,
            vec![
                (4, "REQ-0012".to_string()),
                (4, "REQ-01".to_string()),
            ]
        );
    }

    #[test]
    fn artifact_lockfile_roundtrip_and_tamper_detection() {
        let temp = tempfile::tempdir().expect("tempdir");
        let intent_path = temp.path().join("docs/sdd/00-intent.md");
        fs::create_dir_all(intent_path.parent().expect("parent")).expect("mkdir");

        let original_md = "---\nid: INT-001\nproject: demo\nphase: g0_intent\nstatus: approved\n---\n\n# Intent\n";
        fs::write(&intent_path, original_md).expect("write intent");
        let original_hash = sha256_file(&intent_path).expect("hash");

        let mut lock = LockFile::new("demo", ProjectMode::Greenfield, Profile::Full);
        let g0 = lock.gates.get_mut(&Phase::G0Intent).expect("g0 gate");
        g0.status = GateStatus::Approved;
        g0.sha256 = Some(original_hash.clone());
        g0.approved_at = Some("2026-12-14".to_string());
        g0.ids = vec!["INT-001".to_string()];

        let lock_path = LockFile::default_path(temp.path());
        lock.save(&lock_path).expect("save lock.json");

        let reloaded = LockFile::load(&lock_path).expect("reload lock.json");
        assert_eq!(reloaded, lock);
        assert!(reloaded.verify_hashes(temp.path()).expect("verify").is_empty());

        // Manual edit outside okspec must be detected immediately via SHA-256 mismatch.
        fs::write(&intent_path, format!("{original_md}\nManual edit\n")).expect("tamper");
        let mismatches = reloaded.verify_hashes(temp.path()).expect("verify tampered");
        assert_eq!(mismatches.len(), 1);
        assert_eq!(mismatches[0].phase, Phase::G0Intent);
        assert_eq!(mismatches[0].expected_sha256, original_hash);
        assert_ne!(mismatches[0].actual_sha256.as_deref(), Some(original_hash.as_str()));
    }

    #[test]
    fn artifact_handles_crlf_frontmatter_and_rejects_missing_frontmatter() {
        let crlf_doc = "---\r\nid: SPEC-001\r\nproject: win\r\nphase: g1_spec\r\nstatus: draft\r\n---\r\n\r\n# Spec\r\n";
        let parsed = ArtifactDocument::parse(crlf_doc, None).expect("parse CRLF");
        assert_eq!(parsed.frontmatter.id, "SPEC-001");
        assert_eq!(parsed.frontmatter.phase, Phase::G1Spec);
        assert_eq!(parsed.frontmatter.status, GateStatus::Draft);

        let rerendered = parsed.render_markdown().expect("render");
        let reparsed = ArtifactDocument::parse(&rerendered, None).expect("reparse");
        assert_eq!(reparsed.frontmatter, parsed.frontmatter);

        let no_fm = "# Missing frontmatter\n";
        let err = ArtifactDocument::parse(no_fm, None).expect_err("must reject missing frontmatter");
        assert!(matches!(
            err,
            OkspecError::Lint(LintError::InvalidFrontmatter { .. })
        ));
    }

    #[test]
    fn artifact_sha256_matches_known_nist_test_vector() {
        assert_eq!(
            sha256_str("abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }
}
