//! Build-manifest extractors → `SymbolType::Dependency` + `DependsOn`.

mod cargo;
mod csharp;
mod go_mod;
mod gradle;
mod maven;
mod npm;
mod php;
mod python;
mod ruby;

use rgctl_plugin_api::{Relation, RelationType, SourceLocation, Symbol, SymbolType};
use std::path::Path;

/// Declared dependency from a build manifest (v1: no lockfile/transitive closure).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DependencyDeclaration {
    /// Coordinate name (e.g. `io.quarkus:quarkus-hibernate-orm`, `serde`).
    pub name: String,
    /// Version requirement string when present.
    pub version_requirement: Option<String>,
    /// Scope/configuration (`compile`, `test`, `dev`, …).
    pub scope: Option<String>,
    /// Ecosystem id: `maven` | `cargo` | `npm` | `golang` | `gradle`.
    pub ecosystem: String,
    pub location: SourceLocation,
    pub optional: bool,
    /// Extra honesty flags (e.g. unresolved workspace inheritance).
    pub unresolved: bool,
}

/// Parse a known build manifest into dependency declarations (no graph emit).
pub fn extract_declarations(path: &Path, source: &[u8]) -> Vec<DependencyDeclaration> {
    let basename = path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    match basename.as_str() {
        "pom.xml" => maven::extract(path, source),
        "cargo.toml" => cargo::extract(path, source),
        "package.json" => npm::extract(path, source),
        "go.mod" => go_mod::extract(path, source),
        "build.gradle" | "build.gradle.kts" => gradle::extract(path, source),
        "pyproject.toml" => python::extract(path, source),
        "composer.json" => php::extract(path, source),
        "gemfile" => ruby::extract(path, source),
        _ if basename.ends_with(".csproj") => csharp::extract(path, source),
        _ => Vec::new(),
    }
}

/// Normalize ecosystem dependency scopes to canonical values (`runtime` | `dev` | `build` | `peer`).
pub fn normalize_dep_scope(raw: Option<&str>) -> &'static str {
    let Some(s) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return "runtime";
    };
    match s.to_ascii_lowercase().as_str() {
        "dev" | "test" | "development" | "require-dev" | "devdependencies"
        | "testimplementation" | "testcompileonly" | "testruntimeonly" => "dev",
        "build" | "build-dependencies" | "builddependencies" | "build-system" => "build",
        "peer" | "peerdependencies" => "peer",
        _ => "runtime",
    }
}

/// Extract declared package identity `(ecosystem, package_name)` from a build manifest.
pub fn extract_package_identity(path: &Path, source: &[u8]) -> Option<(&'static str, String)> {
    let basename = path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    match basename.as_str() {
        "cargo.toml" => cargo::extract_package_name(source).map(|n| ("cargo", n)),
        "package.json" => npm::extract_package_name(source).map(|n| ("npm", n)),
        "pom.xml" => maven::extract_package_name(source).map(|n| ("maven", n)),
        "go.mod" => go_mod::extract_package_name(source).map(|n| ("golang", n)),
        "build.gradle" | "build.gradle.kts" => {
            gradle::extract_package_name(path, source).map(|n| ("gradle", n))
        }
        "pyproject.toml" => python::extract_package_name(source).map(|n| ("pypi", n)),
        "composer.json" => php::extract_package_name(source).map(|n| ("composer", n)),
        _ if basename.ends_with(".csproj") => {
            csharp::extract_package_name(path, source).map(|n| ("nuget", n))
        }
        _ => None,
    }
}

/// Extract Dependency symbols, workspace Package symbols, and `DependsOn` relations.
pub fn extract_manifest(path: &Path, source: &[u8]) -> (Vec<Symbol>, Vec<Relation>) {
    let pkg = extract_package_identity(path, source);
    declarations_to_graph(path, pkg, extract_declarations(path, source))
}

fn declarations_to_graph(
    path: &Path,
    package_identity: Option<(&'static str, String)>,
    decls: Vec<DependencyDeclaration>,
) -> (Vec<Symbol>, Vec<Relation>) {
    let file = path.to_string_lossy().to_string();
    let mut symbols = Vec::with_capacity(decls.len() + usize::from(package_identity.is_some()));
    let mut relations = Vec::with_capacity(decls.len() * 2);

    let pkg_qn = package_identity.map(|(eco, name)| {
        let qn = format!("pkg:{eco}:{name}");
        symbols.push(Symbol {
            name: name.clone(),
            symbol_type: SymbolType::Module,
            qualified_name: Some(qn.clone()),
            location: loc(path, 1, 1),
            signature: Some(format!("{eco}:{name}")),
            metadata: serde_json::json!({
                "ecosystem": eco,
                "manifest_package": true,
            }),
            ..Default::default()
        });
        qn
    });

    for d in decls {
        let norm_scope = normalize_dep_scope(d.scope.as_deref());
        let qn = format!("{}:{}", d.ecosystem, d.name);
        let mut meta = serde_json::json!({
            "ecosystem": d.ecosystem,
            "optional": d.optional,
            "scope": norm_scope,
        });
        if let Some(v) = &d.version_requirement {
            meta["version"] = serde_json::Value::String(v.clone());
        }
        if let Some(raw_s) = &d.scope
            && raw_s != norm_scope
        {
            meta["raw_scope"] = serde_json::Value::String(raw_s.clone());
        }
        if d.unresolved {
            meta["unresolved"] = serde_json::Value::Bool(true);
        }
        symbols.push(Symbol {
            name: d.name.clone(),
            symbol_type: SymbolType::Dependency,
            qualified_name: Some(qn),
            location: d.location.clone(),
            signature: d.version_requirement.clone(),
            return_type: None,
            parameters: vec![],
            fields: vec![],
            modifiers: vec![],
            documentation: None,
            metadata: meta,
            ..Default::default()
        });
        let rel_meta = serde_json::json!({
            "ecosystem": d.ecosystem,
            "scope": norm_scope,
        });
        relations.push(Relation {
            from: file.clone(),
            to: d.name.clone(),
            relation_type: RelationType::DependsOn,
            location: d.location.clone(),
            metadata: rel_meta.clone(),
            to_qualified_hint: None,
            to_type_hint: Some("dependency".to_string()),
            ..Default::default()
        });
        if let Some(ref from_pkg_qn) = pkg_qn {
            relations.push(Relation {
                from: from_pkg_qn.clone(),
                to: d.name.clone(),
                relation_type: RelationType::DependsOn,
                location: d.location,
                metadata: rel_meta,
                to_qualified_hint: Some(format!("pkg:{}:{}", d.ecosystem, d.name)),
                to_type_hint: Some("manifest_package".to_string()),
                ..Default::default()
            });
        }
    }
    (symbols, relations)
}

pub(crate) fn loc(path: &Path, start_line: usize, end_line: usize) -> SourceLocation {
    SourceLocation {
        file: path.to_string_lossy().to_string(),
        start_line: start_line.max(1),
        end_line: end_line.max(start_line.max(1)),
        start_column: 1,
        end_column: 1,
    }
}
