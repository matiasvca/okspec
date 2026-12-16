//! Read-only MCP Resources (`okspec://*`) exposing SDD artifacts and ADRs (`REQ-011`, `ADR-001`).
//!
//! Supported URIs:
//! - `okspec://intent`       -> `docs/sdd/00-intent.md`
//! - `okspec://spec`         -> `docs/sdd/01-spec.md`
//! - `okspec://architecture` -> `docs/sdd/02-architecture.md`
//! - `okspec://adrs/{id}`    -> `docs/sdd/adrs/{ID}-*.md` (e.g. `okspec://adrs/ADR-002`)
//! - `okspec://plan`         -> `docs/sdd/03-plan.md`

use crate::domain::artifact::ArtifactDocument;
use crate::storage::Phase;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

/// MIME type returned for every SDD Markdown resource.
pub const MARKDOWN_MIME_TYPE: &str = "text/markdown";

/// MCP `Resource` descriptor returned by `resources/list`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpResource {
    pub uri: String,
    pub name: String,
    pub description: String,
    #[serde(rename = "mimeType")]
    pub mime_type: String,
}

/// MCP `ResourceTemplate` descriptor returned by `resources/templates/list`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpResourceTemplate {
    #[serde(rename = "uriTemplate")]
    pub uri_template: String,
    pub name: String,
    pub description: String,
    #[serde(rename = "mimeType")]
    pub mime_type: String,
}

/// Individual content item inside MCP `resources/read` responses.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpResourceContent {
    pub uri: String,
    #[serde(rename = "mimeType")]
    pub mime_type: String,
    pub text: String,
}

/// Structured error returned when resolving or reading an `okspec://*` resource fails.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResourceError {
    NotFound {
        uri: String,
        available_uris: Vec<String>,
    },
    InvalidUri {
        uri: String,
        reason: String,
    },
    Io {
        uri: String,
        detail: String,
    },
}

/// Lists all currently available read-only `okspec://*` resources under `project_root/docs/sdd/`.
pub fn list_resources(project_root: &Path) -> Vec<McpResource> {
    let mut resources = Vec::new();

    let fixed_gates = [
        (
            "okspec://intent",
            Phase::G0Intent,
            "G0 Intent (docs/sdd/00-intent.md)",
            "Project purpose, root goals INT-NNN, constraints, and Out of Scope",
        ),
        (
            "okspec://spec",
            Phase::G1Spec,
            "G1 Spec (docs/sdd/01-spec.md)",
            "Formal specification REQ-NNN (Connextra + Given/When/Then), NFR-NNN, and Out of Scope",
        ),
        (
            "okspec://architecture",
            Phase::G2Arch,
            "G2 Architecture (docs/sdd/02-architecture.md)",
            "Architecture design, internal contracts, data model, and Mermaid diagrams",
        ),
    ];

    for (uri, phase, name, desc) in fixed_gates {
        if project_root.join(phase.artifact_rel_path()).is_file() {
            resources.push(McpResource {
                uri: uri.to_string(),
                name: name.to_string(),
                description: desc.to_string(),
                mime_type: MARKDOWN_MIME_TYPE.to_string(),
            });
        }
    }

    // Dynamic ADR entries (`okspec://adrs/ADR-NNN`) sorted canonically by ID.
    for (adr_id, (title, _path)) in discover_adrs(project_root) {
        resources.push(McpResource {
            uri: format!("okspec://adrs/{adr_id}"),
            name: format!("{adr_id} — {title}"),
            description: format!("Architecture Decision Record {adr_id} and its inviolable rule"),
            mime_type: MARKDOWN_MIME_TYPE.to_string(),
        });
    }

    if project_root.join(Phase::G3Plan.artifact_rel_path()).is_file() {
        resources.push(McpResource {
            uri: "okspec://plan".to_string(),
            name: "G3 Plan (docs/sdd/03-plan.md)".to_string(),
            description: "Atomic execution plan TASK-NNN with dependencies and traceability"
                .to_string(),
            mime_type: MARKDOWN_MIME_TYPE.to_string(),
        });
    }

    resources
}

/// Returns the static MCP `ResourceTemplate` list advertising `okspec://adrs/{id}`.
pub fn list_resource_templates() -> Vec<McpResourceTemplate> {
    vec![McpResourceTemplate {
        uri_template: "okspec://adrs/{id}".to_string(),
        name: "Architecture Decision Record by ID".to_string(),
        description: "Read a single approved ADR by its identifier (e.g. okspec://adrs/ADR-002)"
            .to_string(),
        mime_type: MARKDOWN_MIME_TYPE.to_string(),
    }]
}

/// Reads the Markdown content of a single `okspec://*` URI strictly within `project_root/docs/sdd/`.
pub fn read_resource(project_root: &Path, raw_uri: &str) -> Result<McpResourceContent, ResourceError> {
    let uri = raw_uri.trim();
    if !uri.starts_with("okspec://") {
        return Err(ResourceError::InvalidUri {
            uri: uri.to_string(),
            reason: "URI must start with `okspec://`".to_string(),
        });
    }

    let (canonical_uri, file_path) = match uri {
        "okspec://intent" => (
            "okspec://intent".to_string(),
            project_root.join(Phase::G0Intent.artifact_rel_path()),
        ),
        "okspec://spec" => (
            "okspec://spec".to_string(),
            project_root.join(Phase::G1Spec.artifact_rel_path()),
        ),
        "okspec://architecture" => (
            "okspec://architecture".to_string(),
            project_root.join(Phase::G2Arch.artifact_rel_path()),
        ),
        "okspec://plan" => (
            "okspec://plan".to_string(),
            project_root.join(Phase::G3Plan.artifact_rel_path()),
        ),
        other => {
            if let Some(adr_segment) = other.strip_prefix("okspec://adrs/") {
                resolve_adr_resource(project_root, uri, adr_segment)?
            } else {
                return Err(ResourceError::NotFound {
                    uri: uri.to_string(),
                    available_uris: available_uri_list(project_root),
                });
            }
        }
    };

    if !file_path.is_file() {
        return Err(ResourceError::NotFound {
            uri: uri.to_string(),
            available_uris: available_uri_list(project_root),
        });
    }

    let text = fs::read_to_string(&file_path).map_err(|err| ResourceError::Io {
        uri: canonical_uri.clone(),
        detail: err.to_string(),
    })?;

    Ok(McpResourceContent {
        uri: canonical_uri,
        mime_type: MARKDOWN_MIME_TYPE.to_string(),
        text,
    })
}

fn resolve_adr_resource(
    project_root: &Path,
    full_uri: &str,
    adr_segment: &str,
) -> Result<(String, PathBuf), ResourceError> {
    let clean = adr_segment.trim();
    // Strictly block path traversal or arbitrary filenames (`NFR-003`).
    if clean.is_empty()
        || clean.contains('/')
        || clean.contains('\\')
        || clean.contains("..")
        || !clean
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        return Err(ResourceError::InvalidUri {
            uri: full_uri.to_string(),
            reason: "Invalid ADR identifier (expected format: `okspec://adrs/ADR-001`)"
                .to_string(),
        });
    }

    let normalized_id = clean.to_ascii_uppercase();
    let adrs = discover_adrs(project_root);
    if let Some((_, path)) = adrs.get(&normalized_id) {
        return Ok((format!("okspec://adrs/{normalized_id}"), path.clone()));
    }

    Err(ResourceError::NotFound {
        uri: full_uri.to_string(),
        available_uris: available_uri_list(project_root),
    })
}

fn available_uri_list(project_root: &Path) -> Vec<String> {
    list_resources(project_root)
        .into_iter()
        .map(|r| r.uri)
        .collect()
}

/// Discovers `docs/sdd/adrs/ADR-*.md` indexed canonically by uppercase ADR ID (e.g. `ADR-002`).
pub fn discover_adrs(project_root: &Path) -> BTreeMap<String, (String, PathBuf)> {
    let mut map = BTreeMap::new();
    let adrs_dir = project_root.join("docs").join("sdd").join("adrs");
    let Ok(entries) = fs::read_dir(&adrs_dir) else {
        return map;
    };

    let mut paths = Vec::new();
    for entry in entries.flatten() {
        let p = entry.path();
        if p.is_file()
            && p.extension().and_then(|e| e.to_str()) == Some("md")
            && p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.to_ascii_uppercase().starts_with("ADR-"))
        {
            paths.push(p);
        }
    }
    paths.sort();

    for path in paths {
        let fallback_id = path
            .file_stem()
            .and_then(|s| s.to_str())
            .map(|stem| {
                let parts: Vec<&str> = stem.split('-').collect();
                if parts.len() >= 2 {
                    format!("{}-{}", parts[0].to_ascii_uppercase(), parts[1])
                } else {
                    stem.to_ascii_uppercase()
                }
            })
            .unwrap_or_else(|| "ADR-000".to_string());

        let (id, title) = match ArtifactDocument::from_file(&path) {
            Ok(doc) => {
                let id = doc.frontmatter.id.trim().to_ascii_uppercase();
                let title = extract_h1_title(&doc.body).unwrap_or_else(|| id.clone());
                (id, title)
            }
            Err(_) => (fallback_id.clone(), fallback_id),
        };

        map.insert(id, (title, path));
    }

    map
}

fn extract_h1_title(body: &str) -> Option<String> {
    for line in body.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("# ") {
            let clean = rest.trim();
            if !clean.is_empty() {
                return Some(clean.to_string());
            }
        }
    }
    None
}
