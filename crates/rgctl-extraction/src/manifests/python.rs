//! Python `pyproject.toml` dependency & package identity extractor (PEP 621 + Poetry).

use super::{DependencyDeclaration, loc};
use std::path::Path;
use toml_edit::DocumentMut;

/// Extract `[project].name` or `[tool.poetry].name` as the workspace package identity.
pub fn extract_package_name(source: &[u8]) -> Option<String> {
    let text = std::str::from_utf8(source).ok()?;
    let doc = text.parse::<DocumentMut>().ok()?;
    doc.get("project")
        .and_then(|p| p.get("name"))
        .and_then(|n| n.as_str())
        .or_else(|| {
            doc.get("tool")
                .and_then(|t| t.get("poetry"))
                .and_then(|p| p.get("name"))
                .and_then(|n| n.as_str())
        })
        .map(normalize_pypi_name)
        .filter(|s| !s.is_empty())
}

/// Extract declared dependencies from `pyproject.toml` (PEP 621, build-system, and Poetry).
pub fn extract(path: &Path, source: &[u8]) -> Vec<DependencyDeclaration> {
    let Ok(text) = std::str::from_utf8(source) else {
        return Vec::new();
    };
    let Ok(doc) = text.parse::<DocumentMut>() else {
        return Vec::new();
    };
    let mut out = Vec::new();

    // PEP 621: [project] dependencies
    if let Some(arr) = doc
        .get("project")
        .and_then(|p| p.get("dependencies"))
        .and_then(|v| v.as_array())
    {
        for item in arr.iter() {
            if let Some(spec) = item.as_str()
                && let Some((name, version)) = parse_pep508_spec(spec)
            {
                let line = find_line(text, &name);
                out.push(DependencyDeclaration {
                    name,
                    version_requirement: version,
                    scope: Some("runtime".to_string()),
                    ecosystem: "pypi".to_string(),
                    location: loc(path, line, line),
                    optional: false,
                    unresolved: false,
                });
            }
        }
    }

    // PEP 621: [project.optional-dependencies]
    if let Some(table) = doc
        .get("project")
        .and_then(|p| p.get("optional-dependencies"))
        .and_then(|v| v.as_table_like())
    {
        for (group, val) in table.iter() {
            let scope = if is_dev_group(group) {
                "dev"
            } else {
                "runtime"
            };
            if let Some(arr) = val.as_array() {
                for item in arr.iter() {
                    if let Some(spec) = item.as_str()
                        && let Some((name, version)) = parse_pep508_spec(spec)
                    {
                        let line = find_line(text, &name);
                        out.push(DependencyDeclaration {
                            name,
                            version_requirement: version,
                            scope: Some(scope.to_string()),
                            ecosystem: "pypi".to_string(),
                            location: loc(path, line, line),
                            optional: true,
                            unresolved: false,
                        });
                    }
                }
            }
        }
    }

    // PEP 518: [build-system] requires
    if let Some(arr) = doc
        .get("build-system")
        .and_then(|b| b.get("requires"))
        .and_then(|v| v.as_array())
    {
        for item in arr.iter() {
            if let Some(spec) = item.as_str()
                && let Some((name, version)) = parse_pep508_spec(spec)
            {
                let line = find_line(text, &name);
                out.push(DependencyDeclaration {
                    name,
                    version_requirement: version,
                    scope: Some("build".to_string()),
                    ecosystem: "pypi".to_string(),
                    location: loc(path, line, line),
                    optional: false,
                    unresolved: false,
                });
            }
        }
    }

    // Poetry: [tool.poetry.dependencies], [tool.poetry.dev-dependencies], [tool.poetry.group.*.dependencies]
    if let Some(poetry) = doc.get("tool").and_then(|t| t.get("poetry")) {
        collect_poetry_table(path, text, poetry.get("dependencies"), "runtime", &mut out);
        collect_poetry_table(path, text, poetry.get("dev-dependencies"), "dev", &mut out);
        if let Some(groups) = poetry.get("group").and_then(|g| g.as_table_like()) {
            for (group_name, group_val) in groups.iter() {
                let scope = if is_dev_group(group_name) {
                    "dev"
                } else {
                    "runtime"
                };
                collect_poetry_table(path, text, group_val.get("dependencies"), scope, &mut out);
            }
        }
    }

    out
}

fn collect_poetry_table(
    path: &Path,
    text: &str,
    item: Option<&toml_edit::Item>,
    scope: &str,
    out: &mut Vec<DependencyDeclaration>,
) {
    let Some(tbl) = item.and_then(|i| i.as_table_like()) else {
        return;
    };
    for (raw_name, val) in tbl.iter() {
        let name = normalize_pypi_name(raw_name);
        if name.is_empty() || name == "python" {
            continue;
        }
        let (version, optional) = if let Some(s) = val.as_str() {
            (Some(s.to_string()), false)
        } else if let Some(inline) = val.as_table_like() {
            let v = inline
                .get("version")
                .and_then(|x| x.as_str())
                .map(str::to_string);
            let opt = inline
                .get("optional")
                .and_then(|x| x.as_bool())
                .unwrap_or(false);
            (v, opt)
        } else {
            (None, false)
        };
        let line = find_line(text, raw_name);
        out.push(DependencyDeclaration {
            name,
            version_requirement: version,
            scope: Some(scope.to_string()),
            ecosystem: "pypi".to_string(),
            location: loc(path, line, line),
            optional,
            unresolved: false,
        });
    }
}

fn is_dev_group(group: &str) -> bool {
    let lower = group.to_ascii_lowercase();
    lower.contains("dev")
        || lower.contains("test")
        || lower.contains("lint")
        || lower.contains("doc")
        || lower.contains("typing")
        || lower.contains("check")
}

fn parse_pep508_spec(raw: &str) -> Option<(String, Option<String>)> {
    let s = raw.split(';').next().unwrap_or(raw).trim();
    if s.is_empty() {
        return None;
    }
    let name_end = s
        .find(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.')))
        .unwrap_or(s.len());
    let name = normalize_pypi_name(&s[..name_end]);
    if name.is_empty() {
        return None;
    }
    let mut rest = s[name_end..].trim();
    if let Some(after_extras) = rest
        .strip_prefix('[')
        .and_then(|r| r.split_once(']').map(|(_, tail)| tail.trim()))
    {
        rest = after_extras;
    }
    let version = (!rest.is_empty()).then(|| rest.to_string());
    Some((name, version))
}

fn normalize_pypi_name(raw: &str) -> String {
    raw.trim().to_ascii_lowercase().replace(['_', '.'], "-")
}

fn find_line(text: &str, needle: &str) -> usize {
    let lower_needle = needle.to_ascii_lowercase();
    text.lines()
        .enumerate()
        .find_map(|(idx, line)| {
            line.to_ascii_lowercase()
                .contains(&lower_needle)
                .then_some(idx + 1)
        })
        .unwrap_or(1)
}
