//! PHP `composer.json` dependency & package identity extractor.

use super::{DependencyDeclaration, loc};
use std::path::Path;

/// Extract top-level `"name"` from `composer.json` (e.g. `"acme/billing"`).
pub fn extract_package_name(source: &[u8]) -> Option<String> {
    let text = std::str::from_utf8(source).ok()?;
    let v = serde_json::from_str::<serde_json::Value>(text).ok()?;
    v.get("name")
        .and_then(|n| n.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

/// Extract `require` (`runtime`) and `require-dev` (`dev`) dependencies from `composer.json`.
pub fn extract(path: &Path, source: &[u8]) -> Vec<DependencyDeclaration> {
    let Ok(text) = std::str::from_utf8(source) else {
        return Vec::new();
    };
    let Ok(v) = serde_json::from_str::<serde_json::Value>(text) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for (section, scope) in [("require", "runtime"), ("require-dev", "dev")] {
        let Some(obj) = v.get(section).and_then(|s| s.as_object()) else {
            continue;
        };
        for (name, ver) in obj {
            // Skip PHP platform constraints (`php`, `ext-*`, `lib-*`, `composer-*`).
            if name == "php"
                || name.starts_with("php-")
                || name.starts_with("ext-")
                || name.starts_with("lib-")
                || name.starts_with("composer-")
            {
                continue;
            }
            let version = ver.as_str().map(str::to_string);
            let line = find_line(text, name);
            out.push(DependencyDeclaration {
                name: name.clone(),
                version_requirement: version,
                scope: Some(scope.to_string()),
                ecosystem: "composer".to_string(),
                location: loc(path, line, line),
                optional: false,
                unresolved: false,
            });
        }
    }
    out
}

fn find_line(text: &str, name: &str) -> usize {
    let needle = format!("\"{name}\"");
    text.lines()
        .enumerate()
        .find_map(|(idx, line)| line.contains(&needle).then_some(idx + 1))
        .unwrap_or(1)
}
