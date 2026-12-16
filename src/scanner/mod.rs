//! Deterministic greenfield / brownfield repository scanner (`REQ-001`, `REQ-004`, `NFR-004`, `ADR-001`).
//!
//! Uses `ignore::WalkBuilder` (the `ripgrep` traversal engine) to respect `.gitignore`,
//! skip build/VCS directories (`target/`, `node_modules/`, `.git/`, `.okspec/`, etc.) and
//! binary files without loading them into memory, extract technology stacks from manifests,
//! collect `README.md` + existing ADRs in `docs/`, and deterministically truncate the
//! resulting prompt context to the configured token budget (default `2,500` tokens).

pub mod detectors;

use crate::error::{OkspecError, Result};
use crate::scanner::detectors::{
    DetectedStack, detect_manifest, is_known_manifest_filename, is_source_file_extension,
    language_for_extension,
};
use crate::storage::ProjectMode;
use ignore::WalkBuilder;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

/// Default prompt context token budget for repository scanning (`REQ-004`).
pub const DEFAULT_REPO_SCAN_TOKEN_BUDGET: usize = 2_500;

/// Calibrated character-to-token ratio for Spanish + code (`02-architecture.md` Section 7).
pub const CHARS_PER_TOKEN_ESTIMATE: f64 = 3.8;

const MAX_READ_BYTES: u64 = 512 * 1024; // 512 KiB safeguard for manifests/README/ADRs
const MAX_TREE_DEPTH: usize = 3;
const MAX_TREE_ENTRIES: usize = 160;
const TRUNCATION_NOTICE: &str = "\n... [truncado por presupuesto de tokens]";

const ALWAYS_IGNORED_DIRS: &[&str] = &[
    ".git",
    ".okspec",
    "target",
    "node_modules",
    ".venv",
    "venv",
    "__pycache__",
    "dist",
    "build",
    ".next",
    ".nuxt",
    ".idea",
    ".vscode",
    ".gradle",
    "bin",
    "obj",
];

const BINARY_EXTENSIONS: &[&str] = &[
    "exe", "dll", "pdb", "so", "dylib", "lib", "a", "o", "obj", "class", "jar", "war", "wasm",
    "png", "jpg", "jpeg", "gif", "webp", "ico", "bmp", "svgz", "pdf", "zip", "tar", "gz", "tgz",
    "bz2", "xz", "7z", "rar", "db", "db-wal", "db-shm", "sqlite", "sqlite3", "mp3", "mp4", "wav",
    "avi", "mov", "woff", "woff2", "ttf", "otf", "eot", "bin", "dat",
];

/// Calibrated offline token estimator (`chars / 3.8`, rounded up).
pub fn estimate_tokens(text: &str) -> usize {
    if text.is_empty() {
        return 0;
    }
    ((text.chars().count() as f64) / CHARS_PER_TOKEN_ESTIMATE).ceil() as usize
}

/// Concise summary of an existing ADR discovered under `docs/`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AdrExcerpt {
    pub path: String,
    pub title: String,
    pub excerpt: String,
}

/// Token-budgeted Markdown context ready to inject into SDD phase prompts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PromptContextSummary {
    pub markdown: String,
    pub estimated_tokens: usize,
    pub truncated: bool,
}

/// Full deterministic result returned by [`RepoScanner::scan`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RepoScanReport {
    pub root: PathBuf,
    pub mode: ProjectMode,
    pub stacks: Vec<DetectedStack>,
    pub languages: BTreeMap<String, usize>,
    pub directory_tree: Vec<String>,
    pub readme_excerpt: Option<String>,
    pub existing_adrs: Vec<AdrExcerpt>,
    pub total_files_scanned: usize,
    pub total_dirs_scanned: usize,
    pub prompt_summary: PromptContextSummary,
}

impl RepoScanReport {
    /// Deterministically renders and truncates a prompt summary respecting `token_budget`,
    /// prioritizing: (1) manifests/stack, (2) README, (3) directory/module structure, (4) ADRs.
    pub fn build_prompt_summary(&self, token_budget: usize) -> PromptContextSummary {
        build_budgeted_summary(
            self.mode,
            &self.stacks,
            &self.languages,
            self.readme_excerpt.as_deref(),
            &self.directory_tree,
            &self.existing_adrs,
            self.total_files_scanned,
            token_budget,
        )
    }
}

/// Stateless deterministic repository scanner.
pub struct RepoScanner;

impl RepoScanner {
    /// Scans `root` with the default token budget (`2,500` tokens).
    pub fn scan(root: impl AsRef<Path>) -> Result<RepoScanReport> {
        Self::scan_with_budget(root, DEFAULT_REPO_SCAN_TOKEN_BUDGET)
    }

    /// Scans `root` respecting `.gitignore` and builds a prompt summary within `token_budget`.
    pub fn scan_with_budget(root: impl AsRef<Path>, token_budget: usize) -> Result<RepoScanReport> {
        let root = root.as_ref();
        if !root.exists() || !root.is_dir() {
            return Err(OkspecError::io_with_path(
                root,
                std::io::Error::new(
                    std::io::ErrorKind::NotFound,
                    "Project root directory does not exist or is not a folder",
                ),
            ));
        }

        let mut stacks = Vec::new();
        let mut languages: BTreeMap<String, usize> = BTreeMap::new();
        let mut directory_tree = Vec::new();
        let mut readme_excerpt: Option<String> = None;
        let mut existing_adrs = Vec::new();
        let mut total_files_scanned = 0usize;
        let mut total_dirs_scanned = 0usize;
        let mut found_source_code = false;

        let walker = WalkBuilder::new(root)
            .hidden(true)
            .git_ignore(true)
            .git_global(false)
            .git_exclude(false)
            .require_git(false)
            .ignore(true)
            .parents(false)
            .sort_by_file_name(|a, b| a.cmp(b))
            .filter_entry(|entry| {
                if entry.depth() == 0 {
                    return true;
                }
                let Some(name) = entry.file_name().to_str() else {
                    return true;
                };
                if entry.file_type().is_some_and(|ft| ft.is_dir()) {
                    return !ALWAYS_IGNORED_DIRS.contains(&name);
                }
                true
            })
            .build();

        for entry_result in walker {
            let Ok(entry) = entry_result else {
                continue;
            };
            let depth = entry.depth();
            if depth == 0 {
                continue;
            }

            let path = entry.path();
            let Ok(rel) = path.strip_prefix(root) else {
                continue;
            };
            let rel_str = normalize_rel_path(rel);
            let is_dir = entry.file_type().is_some_and(|ft| ft.is_dir());

            if is_dir {
                total_dirs_scanned += 1;
                if depth <= MAX_TREE_DEPTH && directory_tree.len() < MAX_TREE_ENTRIES {
                    directory_tree.push(format!("{rel_str}/"));
                }
                continue;
            }

            let file_name = entry
                .file_name()
                .to_str()
                .unwrap_or_default();

            let ext_lower = path
                .extension()
                .and_then(|e| e.to_str())
                .map(str::to_ascii_lowercase);

            // Never load binary files into memory (`REQ-004`).
            if let Some(ref ext) = ext_lower
                && BINARY_EXTENSIONS.contains(&ext.as_str())
            {
                continue;
            }

            total_files_scanned += 1;

            if depth <= MAX_TREE_DEPTH && directory_tree.len() < MAX_TREE_ENTRIES {
                directory_tree.push(rel_str.clone());
            }

            if let Some(ref ext) = ext_lower
                && is_source_file_extension(ext)
            {
                found_source_code = true;
                if let Some(lang) = language_for_extension(ext) {
                    *languages.entry(lang.to_string()).or_insert(0) += 1;
                }
            }

            // 1. Recognized stack manifests
            if is_known_manifest_filename(file_name)
                && let Some(content) = read_bounded_utf8(path)
                && let Some(stack) = detect_manifest(&rel_str, file_name, &content)
            {
                stacks.push(stack);
            }

            // 2. Top-level README.md
            if depth == 1
                && readme_excerpt.is_none()
                && file_name.eq_ignore_ascii_case("readme.md")
                && let Some(content) = read_bounded_utf8(path)
            {
                let trimmed = content.trim();
                if !trimmed.is_empty() {
                    readme_excerpt = Some(trimmed.to_string());
                }
            }

            // 3. Existing ADRs inside docs/
            if is_adr_doc(&rel_str, file_name)
                && let Some(content) = read_bounded_utf8(path)
            {
                existing_adrs.push(extract_adr_excerpt(&rel_str, &content));
            }
        }

        let mode = if !stacks.is_empty() || found_source_code {
            ProjectMode::Brownfield
        } else {
            ProjectMode::Greenfield
        };

        let prompt_summary = build_budgeted_summary(
            mode,
            &stacks,
            &languages,
            readme_excerpt.as_deref(),
            &directory_tree,
            &existing_adrs,
            total_files_scanned,
            token_budget,
        );

        Ok(RepoScanReport {
            root: root.to_path_buf(),
            mode,
            stacks,
            languages,
            directory_tree,
            readme_excerpt,
            existing_adrs,
            total_files_scanned,
            total_dirs_scanned,
            prompt_summary,
        })
    }
}

fn normalize_rel_path(rel: &Path) -> String {
    rel.components()
        .map(|c| c.as_os_str().to_string_lossy())
        .collect::<Vec<_>>()
        .join("/")
}

fn read_bounded_utf8(path: &Path) -> Option<String> {
    let meta = fs::metadata(path).ok()?;
    if meta.len() > MAX_READ_BYTES {
        return None;
    }
    let bytes = fs::read(path).ok()?;
    // Skip files with NUL bytes (binary safety guard even without a binary extension).
    if bytes.contains(&0) {
        return None;
    }
    String::from_utf8(bytes).ok()
}

fn is_adr_doc(rel_path: &str, file_name: &str) -> bool {
    let lower_rel = rel_path.to_ascii_lowercase();
    let lower_name = file_name.to_ascii_lowercase();
    if !lower_name.ends_with(".md") {
        return false;
    }
    lower_rel.starts_with("docs/")
        && (lower_name.starts_with("adr-") || lower_rel.contains("/adrs/") || lower_rel.contains("/adr/"))
}

fn extract_adr_excerpt(rel_path: &str, content: &str) -> AdrExcerpt {
    let body = strip_frontmatter_if_present(content);
    let mut title = rel_path.to_string();
    let mut summary_lines = Vec::new();

    for raw in body.lines() {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        if title == rel_path && trimmed.starts_with("# ") {
            title = trimmed.trim_start_matches("# ").trim().to_string();
            continue;
        }
        if !trimmed.starts_with('#') {
            summary_lines.push(trimmed);
            if summary_lines.len() >= 3 {
                break;
            }
        }
    }

    let excerpt = truncate_chars(&summary_lines.join(" "), 260);
    AdrExcerpt {
        path: rel_path.to_string(),
        title,
        excerpt,
    }
}

fn strip_frontmatter_if_present(content: &str) -> &str {
    let trimmed = content.strip_prefix('\u{feff}').unwrap_or(content);
    let Some(after_open) = trimmed
        .strip_prefix("---\r\n")
        .or_else(|| trimmed.strip_prefix("---\n"))
    else {
        return content;
    };

    let mut offset = 0;
    for line in after_open.split_inclusive('\n') {
        if line.trim_end_matches(['\r', '\n']) == "---" {
            return &after_open[offset + line.len()..];
        }
        offset += line.len();
    }
    content
}

#[allow(clippy::too_many_arguments)]
fn build_budgeted_summary(
    mode: ProjectMode,
    stacks: &[DetectedStack],
    languages: &BTreeMap<String, usize>,
    readme: Option<&str>,
    directory_tree: &[String],
    adrs: &[AdrExcerpt],
    total_files: usize,
    token_budget: usize,
) -> PromptContextSummary {
    if token_budget == 0 {
        return PromptContextSummary {
            markdown: String::new(),
            estimated_tokens: 0,
            truncated: true,
        };
    }

    // Priority 1: Mode + Manifests & Stack
    let mut p1 = String::new();
    p1.push_str("## Repository Context\n");
    p1.push_str(&format!("- **Detected mode:** `{mode}`\n"));
    p1.push_str(&format!("- **Scanned files:** {total_files}\n"));

    if !languages.is_empty() {
        let langs: Vec<String> = languages
            .iter()
            .map(|(lang, count)| format!("{lang} ({count})"))
            .collect();
        p1.push_str(&format!("- **Languages:** {}\n", langs.join(", ")));
    }

    if !stacks.is_empty() {
        p1.push_str("\n### Detected Manifests & Tech Stack\n");
        for stack in stacks {
            let pkg = stack
                .package_name
                .as_deref()
                .map(|n| format!(" (`{n}`)"))
                .unwrap_or_default();
            p1.push_str(&format!(
                "- `{}` — {} / {}{}\n",
                stack.manifest_path, stack.language, stack.ecosystem, pkg
            ));
            if !stack.dependencies.is_empty() {
                let deps_preview: Vec<&str> =
                    stack.dependencies.iter().take(25).map(String::as_str).collect();
                let suffix = if stack.dependencies.len() > 25 {
                    format!(" (+{} more)", stack.dependencies.len() - 25)
                } else {
                    String::new()
                };
                p1.push_str(&format!(
                    "  - Dependencies: {}{suffix}\n",
                    deps_preview.join(", ")
                ));
            }
        }
    }

    // Priority 2: README.md
    let p2 = readme.map(|text| {
        let mut s = String::from("\n### README.md\n");
        s.push_str(text);
        s.push('\n');
        s
    });

    // Priority 3: Directory / Module Structure
    let p3 = if directory_tree.is_empty() {
        None
    } else {
        let mut s = String::from("\n### Directory & Module Structure\n```text\n");
        for entry in directory_tree {
            s.push_str(entry);
            s.push('\n');
        }
        s.push_str("```\n");
        Some(s)
    };

    // Priority 4: Existing ADRs
    let p4 = if adrs.is_empty() {
        None
    } else {
        let mut s = String::from("\n### Existing ADRs in `docs/`\n");
        for adr in adrs {
            if adr.excerpt.is_empty() {
                s.push_str(&format!("- `{}` — {}\n", adr.path, adr.title));
            } else {
                s.push_str(&format!(
                    "- `{}` — {}: {}\n",
                    adr.path, adr.title, adr.excerpt
                ));
            }
        }
        Some(s)
    };

    let mut sections = vec![p1];
    if let Some(s) = p2 {
        sections.push(s);
    }
    if let Some(s) = p3 {
        sections.push(s);
    }
    if let Some(s) = p4 {
        sections.push(s);
    }

    let max_chars = ((token_budget as f64) * CHARS_PER_TOKEN_ESTIMATE).floor() as usize;
    let notice_chars = TRUNCATION_NOTICE.chars().count();

    let mut markdown = String::new();
    let mut used_chars = 0usize;
    let mut truncated = false;

    for section in sections {
        let sec_chars = section.chars().count();
        if used_chars + sec_chars <= max_chars {
            markdown.push_str(&section);
            used_chars += sec_chars;
        } else {
            truncated = true;
            let allowed_total = max_chars.saturating_sub(notice_chars);
            let remaining = allowed_total.saturating_sub(used_chars);
            if remaining > 0 {
                let partial = truncate_preferring_newline(&section, remaining);
                markdown.push_str(&partial);
            }
            if max_chars >= notice_chars {
                markdown.push_str(TRUNCATION_NOTICE);
            } else {
                markdown = truncate_chars(&markdown, max_chars);
            }
            break;
        }
    }

    // Final hard guarantee against IEEE-754 boundary rounding.
    while estimate_tokens(&markdown) > token_budget && !markdown.is_empty() {
        let current_chars = markdown.chars().count();
        markdown = truncate_chars(&markdown, current_chars.saturating_sub(1));
        truncated = true;
    }

    let estimated_tokens = estimate_tokens(&markdown);
    PromptContextSummary {
        markdown,
        estimated_tokens,
        truncated,
    }
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    text.chars().take(max_chars).collect()
}

fn truncate_preferring_newline(text: &str, max_chars: usize) -> String {
    let prefix: String = text.chars().take(max_chars).collect();
    if let Some(last_nl) = prefix.rfind('\n')
        && last_nl > 0
    {
        return prefix[..last_nl].to_string();
    }
    prefix
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    #[test]
    fn scanner_detects_greenfield_on_empty_or_non_code_directory() {
        let temp = tempfile::tempdir().expect("tempdir");

        let empty_report = RepoScanner::scan(temp.path()).expect("scan empty dir");
        assert_eq!(empty_report.mode, ProjectMode::Greenfield);
        assert!(empty_report.stacks.is_empty());
        assert_eq!(empty_report.total_files_scanned, 0);
        assert!(!empty_report.prompt_summary.truncated);

        // A folder containing only a README.md (no code or manifests) is still greenfield.
        fs::write(temp.path().join("README.md"), "# Nueva idea\n").expect("write readme");
        let readme_only = RepoScanner::scan(temp.path()).expect("scan readme-only dir");
        assert_eq!(readme_only.mode, ProjectMode::Greenfield);
        assert!(readme_only.readme_excerpt.is_some());
    }

    #[test]
    fn scanner_detects_brownfield_respects_gitignore_skips_target_and_binaries() {
        let temp = tempfile::tempdir().expect("tempdir");
        let root = temp.path();

        fs::write(root.join(".gitignore"), "ignored_dir/\n*.log\n").expect("write gitignore");
        fs::write(
            root.join("Cargo.toml"),
            "[package]\nname = \"sample\"\nversion = \"0.1.0\"\n[dependencies]\nserde = \"1\"\n",
        )
        .expect("write Cargo.toml");
        fs::write(
            root.join("README.md"),
            "# Sample Service\nServicio de pagos local.\n",
        )
        .expect("write README");

        fs::create_dir_all(root.join("src")).expect("mkdir src");
        fs::write(root.join("src/main.rs"), "fn main() {}\n").expect("write main.rs");

        // Ignored via .gitignore
        fs::create_dir_all(root.join("ignored_dir")).expect("mkdir ignored_dir");
        fs::write(root.join("ignored_dir/secret.py"), "print('nope')\n").expect("write ignored");
        fs::write(root.join("debug.log"), "noise\n").expect("write log");

        // Ignored build/dependency directories + binaries
        fs::create_dir_all(root.join("target/debug")).expect("mkdir target");
        fs::write(root.join("target/debug/sample.rs"), "// generated\n").expect("write target");
        fs::create_dir_all(root.join("node_modules/pkg")).expect("mkdir node_modules");
        fs::write(root.join("node_modules/pkg/index.js"), "module.exports={}").expect("write nm");
        fs::write(root.join("logo.png"), [0x89u8, 0x50, 0x4E, 0x47, 0x00]).expect("write png");

        // Existing ADR in docs/
        fs::create_dir_all(root.join("docs/adrs")).expect("mkdir docs/adrs");
        fs::write(
            root.join("docs/adrs/ADR-001-sqlite.md"),
            "# ADR-001: SQLite Embebido\nUsamos SQLite embebido sin Docker.\n",
        )
        .expect("write ADR");

        let report = RepoScanner::scan(root).expect("scan brownfield fixture");
        assert_eq!(report.mode, ProjectMode::Brownfield);
        assert_eq!(report.stacks.len(), 1);
        assert_eq!(report.stacks[0].language, "Rust");
        assert_eq!(report.stacks[0].dependencies, vec!["serde"]);
        assert_eq!(report.existing_adrs.len(), 1);
        assert!(report.existing_adrs[0].title.contains("ADR-001"));

        // Verify ignored paths, target/, node_modules/, and binaries were completely omitted.
        let joined_tree = report.directory_tree.join("\n");
        assert!(joined_tree.contains("src/main.rs"));
        assert!(!joined_tree.contains("ignored_dir"));
        assert!(!joined_tree.contains("debug.log"));
        assert!(!joined_tree.contains("target/"));
        assert!(!joined_tree.contains("node_modules"));
        assert!(!joined_tree.contains("logo.png"));
        assert!(!report.languages.contains_key("Python"));
        assert!(!report.languages.contains_key("JavaScript"));
    }

    #[test]
    fn scanner_truncates_deterministically_within_token_budget_under_500ms() {
        let temp = tempfile::tempdir().expect("tempdir");
        let root = temp.path();

        fs::write(
            root.join("package.json"),
            r#"{"name":"big-monorepo","dependencies":{"react":"^19","typescript":"^5","zod":"^3"}}"#,
        )
        .expect("write package.json");

        // Large README (~12,000 chars) + 600 source files across modules.
        let big_readme = format!("# Big Monorepo\n{}", "Documentación detallada de arquitectura y módulos. ".repeat(300));
        fs::write(root.join("README.md"), big_readme).expect("write README");

        for module_idx in 0..12 {
            let dir = root.join("src").join(format!("mod_{module_idx:02}"));
            fs::create_dir_all(&dir).expect("mkdir mod");
            for file_idx in 0..50 {
                fs::write(
                    dir.join(format!("service_{file_idx:02}.ts")),
                    "export const x = 1;\n",
                )
                .expect("write ts");
            }
        }

        let start = Instant::now();
        let report_a = RepoScanner::scan_with_budget(root, DEFAULT_REPO_SCAN_TOKEN_BUDGET)
            .expect("scan big repo A");
        let elapsed = start.elapsed();

        let report_b = RepoScanner::scan_with_budget(root, DEFAULT_REPO_SCAN_TOKEN_BUDGET)
            .expect("scan big repo B");

        assert_eq!(report_a.mode, ProjectMode::Brownfield);
        assert_eq!(report_a.total_files_scanned, 602);
        assert!(report_a.prompt_summary.truncated);
        assert!(
            report_a.prompt_summary.estimated_tokens <= DEFAULT_REPO_SCAN_TOKEN_BUDGET,
            "Token count {} exceeded budget {}",
            report_a.prompt_summary.estimated_tokens,
            DEFAULT_REPO_SCAN_TOKEN_BUDGET
        );
        // Priority 1 (manifest) must always survive truncation.
        assert!(report_a.prompt_summary.markdown.contains("package.json"));
        assert!(report_a.prompt_summary.markdown.contains("big-monorepo"));
        // Deterministic output across runs.
        assert_eq!(
            report_a.prompt_summary.markdown,
            report_b.prompt_summary.markdown
        );
        // Performance target NFR-004 (< 500 ms).
        assert!(
            elapsed.as_millis() < 500,
            "Escaneo tomó {} ms (límite < 500 ms)",
            elapsed.as_millis()
        );
    }

    #[test]
    fn scanner_analyzes_real_okspec_repository_cleanly() {
        let repo_root = Path::new(env!("CARGO_MANIFEST_DIR"));
        let start = Instant::now();
        let report = RepoScanner::scan(repo_root).expect("scan real okspec repo");
        let elapsed = start.elapsed();

        assert_eq!(report.mode, ProjectMode::Brownfield);
        assert!(
            report
                .stacks
                .iter()
                .any(|s| s.manifest_path == "Cargo.toml" && s.package_name.as_deref() == Some("okspec"))
        );
        assert_eq!(report.existing_adrs.len(), 4);
        assert!(report.prompt_summary.estimated_tokens <= DEFAULT_REPO_SCAN_TOKEN_BUDGET);
        assert!(
            !report
                .directory_tree
                .iter()
                .any(|entry| entry.starts_with("target/"))
        );
        assert!(
            elapsed.as_millis() < 500,
            "Escaneo del propio repo okspec tomó {} ms",
            elapsed.as_millis()
        );
    }
}
