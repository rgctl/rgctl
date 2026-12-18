//! Gradle build scripts — best-effort static dependency extraction.

use super::{DependencyDeclaration, loc};
use regex::Regex;
use std::path::Path;
use std::sync::LazyLock;

/// `implementation 'group:name:version'` / `"..."` / Kotlin `("...")`.
static DEP_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r#"(?x)
        (?P<scope>implementation|api|compileOnly|runtimeOnly|testImplementation|testCompileOnly|testRuntimeOnly)
        \s*
        (?:\(\s*)?
        ['"](?P<coord>[^'"]+)['"]
        "#,
    )
    .expect("gradle dep regex")
});

/// `implementation project(':subproject')` / `implementation(project(":subproject"))`.
static PROJECT_DEP_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r#"(?x)
        (?P<scope>implementation|api|compileOnly|runtimeOnly|testImplementation|testCompileOnly|testRuntimeOnly)
        \s*
        (?:\(\s*)?
        project\s*\(\s*['"]:?(?P<proj>[^'"]+)['"]\s*\)
        "#,
    )
    .expect("gradle project dep regex")
});

/// Extract Gradle subproject identity (parent directory name for `:subproject` resolution).
pub fn extract_package_name(path: &Path, _source: &[u8]) -> Option<String> {
    let dir_name = path
        .parent()
        .and_then(|p| p.file_name())
        .and_then(|s| s.to_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())?;
    // Subproject references in Gradle use `:subproject` (leaf module name), so keep the module name
    // canonical so `implementation project(':core')` resolves directly to `pkg:gradle:core`.
    Some(dir_name.to_string())
}

pub fn extract(path: &Path, source: &[u8]) -> Vec<DependencyDeclaration> {
    let Ok(text) = std::str::from_utf8(source) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for (idx, line) in text.lines().enumerate() {
        let line_no = idx + 1;
        for cap in PROJECT_DEP_RE.captures_iter(line) {
            let scope = cap.name("scope").map(|m| m.as_str().to_string());
            let raw_proj = cap.name("proj").map(|m| m.as_str()).unwrap_or("");
            let name = raw_proj
                .rsplit(':')
                .next()
                .unwrap_or(raw_proj)
                .trim()
                .to_string();
            if name.is_empty() {
                continue;
            }
            out.push(DependencyDeclaration {
                name,
                version_requirement: None,
                scope,
                ecosystem: "gradle".to_string(),
                location: loc(path, line_no, line_no),
                optional: false,
                unresolved: false,
            });
        }
        for cap in DEP_RE.captures_iter(line) {
            let scope = cap.name("scope").map(|m| m.as_str().to_string());
            let coord = cap.name("coord").map(|m| m.as_str()).unwrap_or("");
            let parts: Vec<&str> = coord.split(':').collect();
            if parts.len() < 2 {
                continue;
            }
            let name = if parts.len() >= 2 {
                format!("{}:{}", parts[0], parts[1])
            } else {
                coord.to_string()
            };
            let version = parts.get(2).map(|s| (*s).to_string());
            out.push(DependencyDeclaration {
                name,
                version_requirement: version,
                scope,
                ecosystem: "gradle".to_string(),
                location: loc(path, line_no, line_no),
                optional: false,
                unresolved: false,
            });
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gradle_implementation() {
        let src = b"dependencies {\n  implementation 'com.google.guava:guava:31.1-jre'\n}\n";
        let decls = extract(Path::new("build.gradle"), src);
        assert_eq!(decls.len(), 1);
        assert_eq!(decls[0].name, "com.google.guava:guava");
        assert_eq!(decls[0].version_requirement.as_deref(), Some("31.1-jre"));
    }
}
