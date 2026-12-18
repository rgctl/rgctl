//! C# / .NET `*.csproj` dependency & package identity extractor (NuGet + ProjectReference).

use super::{DependencyDeclaration, loc};
use std::path::Path;

/// Extract `<PackageId>` / `<AssemblyName>` (falling back to the `.csproj` file stem).
pub fn extract_package_name(path: &Path, source: &[u8]) -> Option<String> {
    if let Ok(text) = std::str::from_utf8(source)
        && let Ok(doc) = roxmltree::Document::parse(text)
    {
        for tag in ["PackageId", "AssemblyName"] {
            if let Some(val) = doc
                .descendants()
                .find(|n| n.has_tag_name(tag))
                .and_then(|n| n.text())
                .map(str::trim)
                .filter(|s| !s.is_empty() && !s.contains("$("))
            {
                return Some(val.to_string());
            }
        }
    }
    path.file_stem()
        .and_then(|s| s.to_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

/// Extract `<PackageReference>` and intra-workspace `<ProjectReference>` entries from `*.csproj`.
pub fn extract(path: &Path, source: &[u8]) -> Vec<DependencyDeclaration> {
    let Ok(text) = std::str::from_utf8(source) else {
        return Vec::new();
    };
    let Ok(doc) = roxmltree::Document::parse(text) else {
        return Vec::new();
    };
    let mut out = Vec::new();

    for node in doc.descendants().filter(|n| n.is_element()) {
        match node.tag_name().name() {
            "PackageReference" => {
                let Some(name) = node
                    .attribute("Include")
                    .or_else(|| node.attribute("Update"))
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                else {
                    continue;
                };
                let version = node
                    .attribute("Version")
                    .or_else(|| {
                        node.children()
                            .find(|c| c.has_tag_name("Version"))
                            .and_then(|c| c.text())
                    })
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string);
                let private_assets = node
                    .attribute("PrivateAssets")
                    .or_else(|| {
                        node.children()
                            .find(|c| c.has_tag_name("PrivateAssets"))
                            .and_then(|c| c.text())
                    })
                    .map(str::trim)
                    .unwrap_or("");
                let scope = if private_assets.eq_ignore_ascii_case("all") {
                    "build"
                } else if is_dotnet_test_package(name) {
                    "dev"
                } else {
                    "runtime"
                };
                let line = line_of_offset(text, node.range().start);
                out.push(DependencyDeclaration {
                    name: name.to_string(),
                    version_requirement: version,
                    scope: Some(scope.to_string()),
                    ecosystem: "nuget".to_string(),
                    location: loc(path, line, line),
                    optional: false,
                    unresolved: false,
                });
            }
            "ProjectReference" => {
                let Some(inc) = node
                    .attribute("Include")
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                else {
                    continue;
                };
                let norm = inc.replace('\\', "/");
                let Some(stem) = Path::new(&norm)
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .filter(|s| !s.is_empty())
                else {
                    continue;
                };
                let line = line_of_offset(text, node.range().start);
                out.push(DependencyDeclaration {
                    name: stem.to_string(),
                    version_requirement: None,
                    scope: Some("runtime".to_string()),
                    ecosystem: "nuget".to_string(),
                    location: loc(path, line, line),
                    optional: false,
                    unresolved: false,
                });
            }
            _ => {}
        }
    }
    out
}

fn is_dotnet_test_package(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.starts_with("xunit")
        || lower.starts_with("nunit")
        || lower.starts_with("mstest")
        || lower.starts_with("coverlet")
        || lower.starts_with("moq")
        || lower == "microsoft.net.test.sdk"
        || lower == "fluentassertions"
}

fn line_of_offset(text: &str, offset: usize) -> usize {
    let end = offset.min(text.len());
    text.as_bytes()[..end]
        .iter()
        .filter(|&&b| b == b'\n')
        .count()
        + 1
}
