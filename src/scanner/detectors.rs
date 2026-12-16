//! Deterministic manifest detectors for brownfield repository analysis (`REQ-004`).
//!
//! Extracts language, ecosystem, package name, and primary dependencies from:
//! - `Cargo.toml` (Rust)
//! - `package.json` (JavaScript / TypeScript)
//! - `pyproject.toml` (Python)
//! - `go.mod` (Go)
//! - `pom.xml` (Java / Maven)

use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

/// Supported manifest filenames recognized during brownfield scanning.
pub const KNOWN_MANIFESTS: &[&str] = &[
    "Cargo.toml",
    "package.json",
    "pyproject.toml",
    "go.mod",
    "pom.xml",
];

/// Stack metadata extracted deterministically from a single manifest file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DetectedStack {
    pub manifest_path: String,
    pub language: String,
    pub ecosystem: String,
    pub package_name: Option<String>,
    pub dependencies: Vec<String>,
}

/// Returns `true` if `file_name` is a recognized stack manifest.
pub fn is_known_manifest_filename(file_name: &str) -> bool {
    KNOWN_MANIFESTS.contains(&file_name)
}

/// Returns `true` if `ext` (lowercase, without leading dot) is a common source code extension.
pub fn is_source_file_extension(ext: &str) -> bool {
    matches!(
        ext,
        "rs" | "ts"
            | "tsx"
            | "js"
            | "jsx"
            | "mjs"
            | "cjs"
            | "py"
            | "go"
            | "java"
            | "kt"
            | "kts"
            | "cs"
            | "cpp"
            | "cc"
            | "cxx"
            | "c"
            | "h"
            | "hpp"
            | "rb"
            | "php"
            | "swift"
            | "scala"
            | "dart"
            | "ex"
            | "exs"
            | "zig"
    )
}

/// Maps a lowercase source file extension to a human-readable language label.
pub fn language_for_extension(ext: &str) -> Option<&'static str> {
    match ext {
        "rs" => Some("Rust"),
        "ts" | "tsx" => Some("TypeScript"),
        "js" | "jsx" | "mjs" | "cjs" => Some("JavaScript"),
        "py" => Some("Python"),
        "go" => Some("Go"),
        "java" => Some("Java"),
        "kt" | "kts" => Some("Kotlin"),
        "cs" => Some("C#"),
        "cpp" | "cc" | "cxx" | "hpp" => Some("C++"),
        "c" | "h" => Some("C"),
        "rb" => Some("Ruby"),
        "php" => Some("PHP"),
        "swift" => Some("Swift"),
        "scala" => Some("Scala"),
        "dart" => Some("Dart"),
        "ex" | "exs" => Some("Elixir"),
        "zig" => Some("Zig"),
        _ => None,
    }
}

/// Parses a recognized manifest file into a [`DetectedStack`], returning `None` if unrecognized
/// or malformed (malformed manifests never abort a repository scan).
pub fn detect_manifest(rel_path: &str, file_name: &str, content: &str) -> Option<DetectedStack> {
    match file_name {
        "Cargo.toml" => parse_cargo_toml(rel_path, content),
        "package.json" => parse_package_json(rel_path, content),
        "pyproject.toml" => parse_pyproject_toml(rel_path, content),
        "go.mod" => parse_go_mod(rel_path, content),
        "pom.xml" => parse_pom_xml(rel_path, content),
        _ => None,
    }
}

fn parse_cargo_toml(rel_path: &str, content: &str) -> Option<DetectedStack> {
    let parsed: toml::Value = toml::from_str(content).ok()?;

    let package_name = parsed
        .get("package")
        .and_then(|p| p.get("name"))
        .and_then(toml::Value::as_str)
        .map(str::to_string);

    let mut deps = BTreeSet::new();
    if let Some(table) = parsed.get("dependencies").and_then(toml::Value::as_table) {
        for key in table.keys() {
            deps.insert(key.clone());
        }
    }
    if let Some(table) = parsed
        .get("workspace")
        .and_then(|w| w.get("dependencies"))
        .and_then(toml::Value::as_table)
    {
        for key in table.keys() {
            deps.insert(key.clone());
        }
    }

    Some(DetectedStack {
        manifest_path: rel_path.to_string(),
        language: "Rust".to_string(),
        ecosystem: "Cargo".to_string(),
        package_name,
        dependencies: deps.into_iter().collect(),
    })
}

fn parse_package_json(rel_path: &str, content: &str) -> Option<DetectedStack> {
    let parsed: serde_json::Value = serde_json::from_str(content).ok()?;

    let package_name = parsed
        .get("name")
        .and_then(serde_json::Value::as_str)
        .map(str::to_string);

    let mut deps = BTreeSet::new();
    for section in ["dependencies", "devDependencies", "peerDependencies"] {
        if let Some(obj) = parsed.get(section).and_then(serde_json::Value::as_object) {
            for key in obj.keys() {
                deps.insert(key.clone());
            }
        }
    }

    let language = if deps.contains("typescript") {
        "TypeScript"
    } else {
        "JavaScript"
    };

    Some(DetectedStack {
        manifest_path: rel_path.to_string(),
        language: language.to_string(),
        ecosystem: "npm/Node".to_string(),
        package_name,
        dependencies: deps.into_iter().collect(),
    })
}

fn parse_pyproject_toml(rel_path: &str, content: &str) -> Option<DetectedStack> {
    let parsed: toml::Value = toml::from_str(content).ok()?;

    let package_name = parsed
        .get("project")
        .and_then(|p| p.get("name"))
        .and_then(toml::Value::as_str)
        .or_else(|| {
            parsed
                .get("tool")
                .and_then(|t| t.get("poetry"))
                .and_then(|p| p.get("name"))
                .and_then(toml::Value::as_str)
        })
        .map(str::to_string);

    let mut deps = BTreeSet::new();

    // PEP 621 `[project].dependencies = ["fastapi>=0.110", "pydantic[email]==2.7"]`
    if let Some(arr) = parsed
        .get("project")
        .and_then(|p| p.get("dependencies"))
        .and_then(toml::Value::as_array)
    {
        for item in arr.iter().filter_map(toml::Value::as_str) {
            if let Some(dep_name) = extract_pep508_package_name(item) {
                deps.insert(dep_name);
            }
        }
    }

    // Poetry `[tool.poetry.dependencies]`
    if let Some(table) = parsed
        .get("tool")
        .and_then(|t| t.get("poetry"))
        .and_then(|p| p.get("dependencies"))
        .and_then(toml::Value::as_table)
    {
        for key in table.keys() {
            if !key.eq_ignore_ascii_case("python") {
                deps.insert(key.clone());
            }
        }
    }

    Some(DetectedStack {
        manifest_path: rel_path.to_string(),
        language: "Python".to_string(),
        ecosystem: "Python (pyproject)".to_string(),
        package_name,
        dependencies: deps.into_iter().collect(),
    })
}

fn extract_pep508_package_name(spec: &str) -> Option<String> {
    let trimmed = spec.trim();
    if trimmed.is_empty() {
        return None;
    }
    let end = trimmed
        .find(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.')))
        .unwrap_or(trimmed.len());
    let name = trimmed[..end].trim();
    if name.is_empty() {
        None
    } else {
        Some(name.to_string())
    }
}

fn parse_go_mod(rel_path: &str, content: &str) -> Option<DetectedStack> {
    let mut module_name = None;
    let mut deps = BTreeSet::new();
    let mut in_require_block = false;

    for raw_line in content.lines() {
        let line = raw_line.split("//").next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }

        if let Some(rest) = line.strip_prefix("module ") {
            let candidate = rest.trim().trim_matches('"');
            if !candidate.is_empty() {
                module_name = Some(candidate.to_string());
            }
            continue;
        }

        if line.starts_with("require (") || line == "require(" {
            in_require_block = true;
            continue;
        }

        if in_require_block {
            if line == ")" {
                in_require_block = false;
                continue;
            }
            if let Some(dep) = line.split_whitespace().next() {
                deps.insert(dep.trim_matches('"').to_string());
            }
            continue;
        }

        if let Some(rest) = line.strip_prefix("require ")
            && let Some(dep) = rest.split_whitespace().next()
        {
            deps.insert(dep.trim_matches('"').to_string());
        }
    }

    if module_name.is_none() && deps.is_empty() {
        return None;
    }

    Some(DetectedStack {
        manifest_path: rel_path.to_string(),
        language: "Go".to_string(),
        ecosystem: "Go Modules".to_string(),
        package_name: module_name,
        dependencies: deps.into_iter().collect(),
    })
}

fn parse_pom_xml(rel_path: &str, content: &str) -> Option<DetectedStack> {
    let mut deps = BTreeSet::new();

    // Extract dependencies inside `<dependencies>...</dependencies>`.
    if let Some(deps_block) = extract_between_tags(content, "dependencies") {
        let mut cursor = deps_block;
        while let Some(start) = cursor.find("<dependency>") {
            let after_start = &cursor[start + "<dependency>".len()..];
            let Some(end) = after_start.find("</dependency>") else {
                break;
            };
            let dep_xml = &after_start[..end];
            let group = extract_between_tags(dep_xml, "groupId").map(str::trim);
            let artifact = extract_between_tags(dep_xml, "artifactId").map(str::trim);
            match (group, artifact) {
                (Some(g), Some(a)) if !g.is_empty() && !a.is_empty() => {
                    deps.insert(format!("{g}:{a}"));
                }
                (_, Some(a)) if !a.is_empty() => {
                    deps.insert(a.to_string());
                }
                _ => {}
            }
            cursor = &after_start[end + "</dependency>".len()..];
        }
    }

    // Extract project's own `<artifactId>` outside `<parent>` and `<dependencies>`.
    let without_deps = strip_tag_block(content, "dependencies");
    let without_parent = strip_tag_block(&without_deps, "parent");
    let package_name = extract_between_tags(&without_parent, "artifactId")
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);

    if package_name.is_none() && deps.is_empty() {
        return None;
    }

    Some(DetectedStack {
        manifest_path: rel_path.to_string(),
        language: "Java".to_string(),
        ecosystem: "Maven".to_string(),
        package_name,
        dependencies: deps.into_iter().collect(),
    })
}

fn extract_between_tags<'a>(xml: &'a str, tag: &str) -> Option<&'a str> {
    let open = format!("<{tag}>");
    let close = format!("</{tag}>");
    let start = xml.find(&open)? + open.len();
    let end = xml[start..].find(&close)?;
    Some(&xml[start..start + end])
}

fn strip_tag_block(xml: &str, tag: &str) -> String {
    let open = format!("<{tag}>");
    let close = format!("</{tag}>");
    let mut out = xml.to_string();
    while let Some(start) = out.find(&open) {
        if let Some(rel_end) = out[start..].find(&close) {
            let end = start + rel_end + close.len();
            out.replace_range(start..end, "");
        } else {
            break;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scanner_detectors_parse_all_five_manifest_types() {
        let cargo = r#"
[package]
name = "okspec"
version = "0.1.0"

[dependencies]
tokio = "1"
clap = { version = "4", features = ["derive"] }
"#;
        let rust = detect_manifest("Cargo.toml", "Cargo.toml", cargo).expect("cargo");
        assert_eq!(rust.language, "Rust");
        assert_eq!(rust.package_name.as_deref(), Some("okspec"));
        assert_eq!(rust.dependencies, vec!["clap", "tokio"]);

        let pkg = r#"{
  "name": "web-app",
  "dependencies": { "react": "^19.0.0" },
  "devDependencies": { "typescript": "^5.7.0", "vitest": "^2.0.0" }
}"#;
        let ts = detect_manifest("package.json", "package.json", pkg).expect("pkg");
        assert_eq!(ts.language, "TypeScript");
        assert_eq!(ts.package_name.as_deref(), Some("web-app"));
        assert_eq!(ts.dependencies, vec!["react", "typescript", "vitest"]);

        let py = r#"
[project]
name = "ml-service"
dependencies = ["fastapi>=0.115.0", "pydantic[email]==2.9.0"]
"#;
        let python = detect_manifest("pyproject.toml", "pyproject.toml", py).expect("py");
        assert_eq!(python.language, "Python");
        assert_eq!(python.package_name.as_deref(), Some("ml-service"));
        assert_eq!(python.dependencies, vec!["fastapi", "pydantic"]);

        let gomod = r#"
module github.com/matiasvca/demo

go 1.23

require (
    github.com/gin-gonic/gin v1.10.0 // indirect
    go.uber.org/zap v1.27.0
)
"#;
        let go = detect_manifest("go.mod", "go.mod", gomod).expect("go");
        assert_eq!(go.language, "Go");
        assert_eq!(go.package_name.as_deref(), Some("github.com/matiasvca/demo"));
        assert_eq!(
            go.dependencies,
            vec!["github.com/gin-gonic/gin", "go.uber.org/zap"]
        );

        let pom = r#"
<project>
  <parent>
    <groupId>org.springframework.boot</groupId>
    <artifactId>spring-boot-starter-parent</artifactId>
  </parent>
  <artifactId>billing-api</artifactId>
  <dependencies>
    <dependency>
      <groupId>org.springframework.boot</groupId>
      <artifactId>spring-boot-starter-web</artifactId>
    </dependency>
  </dependencies>
</project>
"#;
        let java = detect_manifest("pom.xml", "pom.xml", pom).expect("pom");
        assert_eq!(java.language, "Java");
        assert_eq!(java.package_name.as_deref(), Some("billing-api"));
        assert_eq!(
            java.dependencies,
            vec!["org.springframework.boot:spring-boot-starter-web"]
        );
    }
}
