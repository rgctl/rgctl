//! Ruby `Gemfile` dependency extractor (tracking `group :development, :test` scopes).

use super::{DependencyDeclaration, loc};
use regex::Regex;
use std::path::Path;
use std::sync::LazyLock;

static GEM_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"^\s*gem\s+['"](?P<name>[^'"]+)['"](?:\s*,\s*['"](?P<ver>[^'"]+)['"])?"#)
        .expect("gemfile regex")
});

/// Extract gem dependencies from a Ruby `Gemfile`, mapping development/test groups to `dev`.
pub fn extract(path: &Path, source: &[u8]) -> Vec<DependencyDeclaration> {
    let Ok(text) = std::str::from_utf8(source) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    let mut group_stack: Vec<&'static str> = Vec::new();
    for (idx, raw_line) in text.lines().enumerate() {
        let line_no = idx + 1;
        let line = raw_line.split('#').next().unwrap_or(raw_line).trim();
        if line.is_empty() {
            continue;
        }
        if line.starts_with("group ") && (line.ends_with(" do") || line.contains(" do ")) {
            let scope = if line.contains("development") || line.contains("test") {
                "dev"
            } else {
                "runtime"
            };
            group_stack.push(scope);
            continue;
        }
        if line == "end" {
            let _ = group_stack.pop();
            continue;
        }
        if let Some(cap) = GEM_RE.captures(line) {
            let name = cap["name"].trim().to_string();
            if name.is_empty() {
                continue;
            }
            let version = cap.name("ver").map(|m| m.as_str().trim().to_string());
            let inline_dev = line.contains(":development") || line.contains(":test");
            let scope = if inline_dev || group_stack.contains(&"dev") {
                "dev"
            } else {
                "runtime"
            };
            out.push(DependencyDeclaration {
                name,
                version_requirement: version,
                scope: Some(scope.to_string()),
                ecosystem: "rubygems".to_string(),
                location: loc(path, line_no, line_no),
                optional: false,
                unresolved: false,
            });
        }
    }
    out
}
