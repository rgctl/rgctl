//! Cross-repo `park-and-resolve` merge (`rgctl merge`).

use crate::parked_relations::{PARKED_RELATIONS_FILE, ParkedRelationRecord, load_parked_relations};
use rgctl_error::{Error, Result};
use rgctl_graph::backend::MemoryBackend;
use rgctl_graph::paths::{ARTIFACT_DIR_NAME, artifact_dir};
use rgctl_graph::schema::{Edge, EdgeType, Node, NodeType};
use rgctl_graph::snapshot::{MmappedGraphSnapshot, SNAPSHOT_FILE};
use rgctl_graph::stable_key::deterministic_node_id_with_discriminator;
use rgctl_graph::write_columnar_from_backend;
use rgctl_plugin_api::RelationType;
use rustc_hash::{FxHashMap, FxHashSet};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use uuid::Uuid;

/// Candidate export for cross-repo name / module-path matching.
#[derive(Debug, Clone)]
pub struct ExportCandidate {
    /// Input repository index.
    pub repo_idx: usize,
    /// Node UUID in the merged graph (post-namespace copy).
    pub node_id: Uuid,
    /// Node kind.
    pub node_type: NodeType,
    /// Qualified name (may be namespaced).
    pub qualified_name: String,
    /// Namespaced file path (`<repo>/<rel>`).
    pub file_path: String,
    /// Normalized module path segments from `<repo_name>/<file_path>` (+ qn).
    pub norm_segments: Vec<String>,
    go_package_function: bool,
}

#[derive(Debug, Default)]
struct GoFileImports {
    defaults: FxHashSet<Box<str>>,
    // GO111MODULE=off chooses the first matching directory in GOPATH.
    // Preserve that choice even when only a shadowed copy is admitted so far.
    selected_directories: Option<Box<FxHashMap<Box<str>, Box<str>>>>,
}

#[derive(Debug)]
struct GoExportPackage {
    path: Box<str>,
    name: Option<Box<str>>,
    directory: Option<Box<str>>,
}

/// Export indexes built across all input repositories.
#[derive(Debug, Default)]
pub struct CrossRepoExportIndex {
    /// Portable Go module/package of each input source file, when known.
    go_packages: FxHashMap<String, GoExportPackage>,
    /// Default imports for a source file from its own input snapshot.
    go_file_imports: FxHashMap<usize, FxHashMap<Box<str>, GoFileImports>>,
    /// Exact qualified-name → candidates.
    pub by_qualified: FxHashMap<String, Vec<(usize, Uuid)>>,
    /// Route qualified names (`route::METHOD /path`) → candidates.
    pub by_route: FxHashMap<String, Vec<(usize, Uuid)>>,
    /// Simple name → export candidates.
    pub by_name: FxHashMap<String, Vec<ExportCandidate>>,
}

/// Summary of a cross-repo merge.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct MergeReport {
    /// Number of input repositories merged.
    pub repos_merged: usize,
    /// Nodes in the merged snapshot.
    pub total_nodes: usize,
    /// Edges in the merged snapshot.
    pub total_edges: usize,
    /// Parked relations evaluated across inputs.
    pub parked_relations_evaluated: usize,
    /// Parked relations resolved to cross-repo edges.
    pub cross_repo_edges_resolved: usize,
    /// External stubs rewired (and typically pruned).
    pub stubs_rewired: usize,
    /// Ambiguous bare / tied candidates skipped (no false edge).
    pub ambiguous_skipped: usize,
}

/// Normalize an import or file module path into lowercase path segments.
///
/// Strips scopes (`@`), relative prefixes, file extensions, and structural
/// noise directories (`src`, `lib`, `app`, …).
pub fn normalize_module_path_segments(raw: &str) -> Vec<String> {
    let mut s = raw.trim().to_string();
    if s.is_empty() {
        return Vec::new();
    }
    // Strip quotes if present.
    s = s.trim_matches(['"', '\'']).to_string();
    while s.starts_with("./") || s.starts_with(".\\") {
        s = s[2..].to_string();
    }
    while s.starts_with("../") || s.starts_with("..\\") {
        s = s[3..].to_string();
    }
    if let Some(rest) = s.strip_prefix('@') {
        s = rest.to_string();
    }

    const EXTS: &[&str] = &[
        ".ts", ".tsx", ".js", ".jsx", ".mjs", ".cjs", ".py", ".rs", ".go", ".java", ".kt", ".cs",
        ".rb",
    ];
    for ext in EXTS {
        if let Some(stripped) = s.strip_suffix(ext) {
            s = stripped.to_string();
            break;
        }
    }
    for suffix in [
        "/index",
        "/mod",
        "/__init__",
        "\\index",
        "\\mod",
        "\\__init__",
    ] {
        if let Some(stripped) = s.strip_suffix(suffix) {
            s = stripped.to_string();
            break;
        }
    }

    const NOISE: &[&str] = &[
        "src", "lib", "app", "pkg", "internal", "main", "java", "kotlin", "python", "crates",
    ];

    let mut segs: Vec<String> = s
        .split(['/', '\\', '.', ':'])
        .filter(|p| !p.is_empty() && *p != ":")
        .map(|p| p.to_ascii_lowercase())
        .filter(|p| !NOISE.contains(&p.as_str()))
        .collect();
    // Collapse accidental empty / duplicate noise after split on `::`.
    segs.retain(|p| !p.is_empty());
    segs
}

fn trailing_suffix_overlap(a: &[String], b: &[String]) -> usize {
    let mut score = 0usize;
    for (x, y) in a.iter().rev().zip(b.iter().rev()) {
        if x == y {
            score += 1;
        } else {
            break;
        }
    }
    score
}

fn simple_name(to_name: &str) -> &str {
    to_name
        .rsplit(['.', ':', '#'])
        .next()
        .filter(|s| !s.is_empty())
        .unwrap_or(to_name)
}

fn relation_type_to_edge_type(relation_type: RelationType) -> EdgeType {
    match relation_type {
        RelationType::Calls => EdgeType::Calls,
        RelationType::Uses => EdgeType::Uses,
        RelationType::Extends => EdgeType::Extends,
        RelationType::Implements => EdgeType::Implements,
        RelationType::Injects => EdgeType::Injects,
        _ => EdgeType::References,
    }
}

fn node_type_compatible(relation: RelationType, node_type: NodeType) -> bool {
    match relation {
        RelationType::Calls => matches!(node_type, NodeType::Function),
        RelationType::Extends | RelationType::Implements | RelationType::Injects => matches!(
            node_type,
            NodeType::Class
                | NodeType::Interface
                | NodeType::Struct
                | NodeType::Enum
                | NodeType::Module
                | NodeType::Annotation
        ),
        RelationType::Uses => true,
        _ => true,
    }
}

fn is_external_stub(node: &Node) -> bool {
    node.properties.get("is_external_stub").map(String::as_str) == Some("true")
        || node.file_path.as_deref() == Some("<external>")
}

fn is_route_node(node: &Node) -> bool {
    node.qualified_name
        .as_deref()
        .is_some_and(|q| q.starts_with("route::"))
        || node.labels.iter().any(|l| l.as_str() == "route")
}

fn resolve_repo_rgctl_dir(path: &Path) -> Result<PathBuf> {
    if path.join(SNAPSHOT_FILE).is_file() {
        return Ok(path.to_path_buf());
    }
    if path.file_name().and_then(|s| s.to_str()) == Some(ARTIFACT_DIR_NAME)
        && path.join(SNAPSHOT_FILE).is_file()
    {
        return Ok(path.to_path_buf());
    }
    let art = artifact_dir(path);
    if art.join(SNAPSHOT_FILE).is_file() {
        return Ok(art);
    }
    Err(Error::GraphError(format!(
        "no {} under {}",
        SNAPSHOT_FILE,
        path.display()
    )))
}

fn repo_display_name(path: &Path, rgctl_dir: &Path) -> String {
    // Prefer the repository root name (parent of `.rgctl`).
    if rgctl_dir.ends_with(ARTIFACT_DIR_NAME)
        && let Some(name) = rgctl_dir
            .parent()
            .and_then(|p| p.file_name())
            .and_then(|s| s.to_str())
    {
        return name.to_string();
    }
    path.file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("repo")
        .to_string()
}

/// Namespace paths with `<repo>/…` and recompute deterministic ids so identical
/// relative paths across repos do not collide in the merged backend.
fn namespace_node(mut node: Node, repo_name: &str) -> (Uuid, Node) {
    let old_id = node.id;
    node.properties
        .insert("repo_name".to_string(), repo_name.to_string());
    if is_external_stub(&node) {
        // External stubs have a reserved file sentinel. Namespace the input
        // identity (including any prior merge) without inventing a source file.
        node.file_path = Some("<external>".into());
        node.id = deterministic_node_id_with_discriminator(
            node.file_path.as_deref(),
            node.name.as_str(),
            node.node_type,
            node.qualified_name.as_deref(),
            Some(&format!("{repo_name}/{old_id}")),
        );
        return (old_id, node);
    }
    if let Some(fp) = node.file_path.as_deref() {
        let namespaced = format!("{repo_name}/{fp}");
        node.file_path = Some(namespaced.clone().into());
        if node.node_type == NodeType::File {
            node.name = namespaced.into();
        }
    } else if node.node_type == NodeType::File {
        let namespaced = format!("{repo_name}/{}", node.name.as_str());
        node.name = namespaced.clone().into();
        node.file_path = Some(namespaced.into());
    }
    if node.file_path.is_some() {
        node.id = deterministic_node_id_with_discriminator(
            node.file_path.as_deref(),
            node.name.as_ref(),
            node.node_type,
            node.qualified_name.as_deref(),
            node.identity_discriminator(),
        );
    }
    (old_id, node)
}

fn candidate_norm_segments(repo_name: &str, file_path: &str, qualified_name: &str) -> Vec<String> {
    let from_file = normalize_module_path_segments(&format!("{repo_name}/{file_path}"));
    if !from_file.is_empty() {
        return from_file;
    }
    normalize_module_path_segments(qualified_name)
}

impl CrossRepoExportIndex {
    /// Build export indexes from merged (already namespaced) non-stub nodes.
    pub fn build<S: std::hash::BuildHasher>(
        nodes: &[Node],
        node_repo: &HashMap<Uuid, usize, S>,
        repo_names: &[String],
    ) -> Self {
        let mut index = Self::default();
        for node in nodes {
            if node.node_type == NodeType::File {
                if let Some(path) = node.file_path.as_deref()
                    && let Some(package) = node.get_property("go_import_path")
                {
                    index.go_packages.insert(
                        path.to_owned(),
                        GoExportPackage {
                            path: package.into(),
                            name: node.get_property("go_package").map(Into::into),
                            directory: node.get_property("go_gopath_directory").map(Into::into),
                        },
                    );
                }
                continue;
            }
            if is_external_stub(node) {
                continue;
            }
            let Some(&repo_idx) = node_repo.get(&node.id) else {
                continue;
            };
            let repo_name = repo_names.get(repo_idx).map(String::as_str).unwrap_or("");
            let qn = node
                .qualified_name
                .as_deref()
                .unwrap_or(node.name.as_str())
                .to_string();
            let file_path = node.file_path.as_deref().unwrap_or("").to_string();
            if node.node_type == NodeType::Import
                && file_path.ends_with(".go")
                && let Some(module) = node.qualified_name.as_deref()
                && let Some(source) = file_path
                    .strip_prefix(repo_name)
                    .and_then(|p| p.strip_prefix('/'))
            {
                let imports = index
                    .go_file_imports
                    .entry(repo_idx)
                    .or_default()
                    .entry(source.into())
                    .or_default();
                if node.get_property("import_alias").is_none() {
                    imports.defaults.insert(module.into());
                }
                if let Some(directory) = node.get_property("go_resolved_directory") {
                    imports
                        .selected_directories
                        .get_or_insert_with(Default::default)
                        .insert(module.into(), directory.into());
                }
            }
            let simple = simple_name(node.name.as_str()).to_string();
            let norm_segments = candidate_norm_segments(repo_name, &file_path, &qn);

            index
                .by_qualified
                .entry(qn.clone())
                .or_default()
                .push((repo_idx, node.id));

            if node.node_type == NodeType::Function
                && node.get_property("callable_role") != Some("declaration")
                && node.get_property("superseded_definition") != Some("true")
            {
                let identity = node.identity_discriminator().unwrap_or("");
                let keys = std::iter::once(format!("{qn}\u{1f}{identity}")).chain(
                    node.get_property("parameter_identity")
                        .or_else(|| (!identity.is_empty()).then_some(identity))
                        .map(|arguments| format!("{qn}\u{1f}args:{arguments}")),
                );
                for key in keys {
                    let ids = index.by_qualified.entry(key).or_default();
                    if !ids.contains(&(repo_idx, node.id)) {
                        ids.push((repo_idx, node.id));
                    }
                }
            }

            if is_route_node(node) || qn.starts_with("route::") {
                index
                    .by_route
                    .entry(qn.clone())
                    .or_default()
                    .push((repo_idx, node.id));
            }

            index
                .by_name
                .entry(simple)
                .or_default()
                .push(ExportCandidate {
                    go_package_function: node.node_type == NodeType::Function
                        && file_path.ends_with(".go")
                        && node.get_property("receiver_type").is_none(),
                    repo_idx,
                    node_id: node.id,
                    node_type: node.node_type,
                    qualified_name: qn,
                    file_path,
                    norm_segments,
                });
        }
        index
    }

    fn resolve_package_binding(
        &self,
        rec: &ParkedRelationRecord,
        src_repo: usize,
    ) -> Option<ResolveOutcome> {
        use rgctl_plugin_api::DeferredBinding::{
            DefaultPackageCallable, PackageCallable, PackageType,
        };
        if !matches!(
            rec.binding,
            PackageCallable | DefaultPackageCallable | PackageType
        ) {
            return None;
        }
        let Some(module) = rec.import_module_hint.as_deref() else {
            return Some(ResolveOutcome::Unresolved);
        };
        let source_imports = self
            .go_file_imports
            .get(&src_repo)
            .and_then(|files| files.get(rec.from_file.as_str()));
        let selected_directory = |path: &str| {
            source_imports
                .and_then(|imports| {
                    imports
                        .selected_directories
                        .as_deref()
                        .and_then(|dirs| dirs.get(path))
                })
                .map(AsRef::as_ref)
        };
        let selected = |package: &GoExportPackage| {
            selected_directory(&package.path)
                .is_none_or(|dir| package.directory.as_deref() == Some(dir))
        };
        if matches!(rec.binding, PackageCallable | DefaultPackageCallable) {
            let from_source = rec.binding == DefaultPackageCallable;
            let mut exact = smallvec::SmallVec::<[Uuid; 1]>::new();
            for target in self.by_name.get(&rec.to_name).into_iter().flatten() {
                if target.repo_idx != src_repo
                    && target.go_package_function
                    && self
                        .go_packages
                        .get(&target.file_path)
                        .is_some_and(|package| {
                            let imported = if from_source {
                                source_imports
                                    .is_some_and(|imports| imports.defaults.contains(&package.path))
                            } else {
                                package.path.as_ref() == module
                            };
                            imported
                                && selected(package)
                                && rec
                                    .to_type_hint
                                    .as_deref()
                                    .is_none_or(|name| package.name.as_deref() == Some(name))
                        })
                {
                    exact.push(target.node_id);
                }
            }
            return Some(match exact.as_slice() {
                [] => ResolveOutcome::Unresolved,
                [id] => ResolveOutcome::Resolved(*id),
                _ => ResolveOutcome::GoBuildAlternatives(exact),
            });
        }
        // A Go import identifies a package independent of clone basenames.
        // Two modules can export the exact same package, type and file names.
        if rec.binding == PackageType
            && let Some(candidates) = self.by_name.get(simple_name(&rec.to_name))
        {
            let mut exact = smallvec::SmallVec::<[Uuid; 1]>::new();
            let mut all_known = true;
            for candidate in candidates.iter().filter(|c| {
                c.repo_idx != src_repo
                    && (node_type_compatible(rec.relation_type, c.node_type)
                        || c.node_type == NodeType::TypeAlias)
            }) {
                match self.go_packages.get(&candidate.file_path) {
                    Some(package) if package.path.as_ref() == module && selected(package) => {
                        exact.push(candidate.node_id)
                    }
                    None => all_known = false,
                    _ => {}
                }
            }
            match exact.as_slice() {
                [id] => return Some(ResolveOutcome::Resolved(*id)),
                [] => {}
                // Build-constrained source files may each declare the imported type.
                _ => return Some(ResolveOutcome::GoBuildAlternatives(exact)),
            }
            if all_known || selected_directory(module).is_some() {
                return Some(ResolveOutcome::Unresolved);
            }
        }
        None
    }

    fn resolve_parked(&self, rec: &ParkedRelationRecord, src_repo: usize) -> ResolveOutcome {
        if rec.binding.requires_source() {
            return ResolveOutcome::Unresolved;
        }
        if let Some(result) = self.resolve_package_binding(rec, src_repo) {
            return result;
        }
        // Tier 1 — exact cross-repo qualified hint.
        if let Some(hint) = rec.to_qualified_hint.as_deref()
            && let Some(cands) = self.by_qualified.get(hint)
        {
            let cross: Vec<_> = cands
                .iter()
                .copied()
                .filter(|(ri, _)| *ri != src_repo)
                .collect();
            if cross.len() == 1 {
                return ResolveOutcome::Resolved(cross[0].1);
            }
            if cross.len() > 1 {
                return ResolveOutcome::Ambiguous;
            }
        }

        if rec
            .to_qualified_hint
            .as_deref()
            .is_some_and(|hint| hint.contains('\u{1f}'))
        {
            return ResolveOutcome::Unresolved;
        }

        let simple = simple_name(&rec.to_name).to_string();

        // Tier 2 — module-path trailing suffix disambiguation.
        if let Some(hint) = rec.import_module_hint.as_deref() {
            let hint_segs = normalize_module_path_segments(hint);
            if !hint_segs.is_empty()
                && let Some(cands) = self.by_name.get(&simple)
            {
                let mut best_score = 0usize;
                let mut best: Vec<Uuid> = Vec::new();
                for cand in cands.iter().filter(|c| c.repo_idx != src_repo) {
                    let score = trailing_suffix_overlap(&hint_segs, &cand.norm_segments);
                    if score < 1 {
                        continue;
                    }
                    if score > best_score {
                        best_score = score;
                        best.clear();
                        best.push(cand.node_id);
                    } else if score == best_score {
                        best.push(cand.node_id);
                    }
                }
                best.sort();
                best.dedup();
                if best.len() == 1 {
                    return ResolveOutcome::Resolved(best[0]);
                }
                if best.len() > 1 {
                    return ResolveOutcome::Ambiguous;
                }
            }
        }

        // Tier 3 — type hint + member match.
        if let Some(type_hint) = rec.to_type_hint.as_deref()
            && let Some(cands) = self.by_name.get(&simple)
        {
            let mut matches: Vec<&ExportCandidate> = cands
                .iter()
                .filter(|c| c.repo_idx != src_repo)
                .filter(|c| {
                    let q = &c.qualified_name;
                    q.contains(&format!("{type_hint}::{simple}"))
                        || q.contains(&format!("{type_hint}.{simple}"))
                        || q.eq_ignore_ascii_case(&format!("{type_hint}.{simple}"))
                        || (c.name_matches_owner(type_hint) && c.name_is(&simple))
                })
                .collect();
            if let Some(hint) = rec.import_module_hint.as_deref() {
                let hint_segs = normalize_module_path_segments(hint);
                if matches.len() > 1 && !hint_segs.is_empty() {
                    let mut best_score = 0usize;
                    let mut filtered = Vec::new();
                    for cand in &matches {
                        let score = trailing_suffix_overlap(&hint_segs, &cand.norm_segments);
                        if score > best_score {
                            best_score = score;
                            filtered.clear();
                            filtered.push(*cand);
                        } else if score == best_score && score >= 1 {
                            filtered.push(*cand);
                        }
                    }
                    if best_score >= 1 {
                        matches = filtered;
                    }
                }
            }
            if matches.len() == 1 {
                return ResolveOutcome::Resolved(matches[0].node_id);
            }
            if matches.len() > 1 {
                return ResolveOutcome::Ambiguous;
            }
        }

        // Tier 4 — unique bare name (only when no conflicting module hint mismatch).
        let tier2_attempted = rec.import_module_hint.is_some();
        if !tier2_attempted || rec.import_module_hint.is_none() {
            // Always allow tier 4 when no import hint; when hint exists but tier 2
            // missed, still allow unique bare fallback per spec.
        }
        if let Some(cands) = self.by_name.get(&simple) {
            let cross: Vec<_> = cands
                .iter()
                .filter(|c| c.repo_idx != src_repo)
                .filter(|c| node_type_compatible(rec.relation_type, c.node_type))
                .collect();
            // Spec: only when import_module_hint is none OR no tier-2 match, and
            // exactly one candidate. If ≥2 and no module hint → ambiguous.
            if cross.len() == 1 && rec.import_module_hint.is_none() {
                return ResolveOutcome::Resolved(cross[0].node_id);
            }
            if cross.len() >= 2 && rec.import_module_hint.is_none() {
                return ResolveOutcome::Ambiguous;
            }
            // Hint present but tiers 1–3 missed: do not guess among multiples.
            if cross.len() >= 2 {
                return ResolveOutcome::Ambiguous;
            }
            if cross.len() == 1 {
                // Unique after failed tier-2 — still resolve (spec tier 4 "or no candidate matched Tier 2").
                return ResolveOutcome::Resolved(cross[0].node_id);
            }
        }

        ResolveOutcome::Unresolved
    }
}

impl ExportCandidate {
    fn name_matches_owner(&self, type_hint: &str) -> bool {
        let q = self.qualified_name.to_ascii_lowercase();
        let hint = type_hint.to_ascii_lowercase();
        q.contains(&hint) || self.file_path.to_ascii_lowercase().contains(&hint)
    }

    fn name_is(&self, simple: &str) -> bool {
        self.qualified_name
            .rsplit(['.', ':', '#'])
            .next()
            .map(|s| s.eq_ignore_ascii_case(simple))
            .unwrap_or(false)
            || simple_name(self.qualified_name.as_str()).eq_ignore_ascii_case(simple)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum ResolveOutcome {
    Resolved(Uuid),
    GoBuildAlternatives(smallvec::SmallVec<[Uuid; 1]>),
    Ambiguous,
    Unresolved,
}

// Reserve every input basename before suffixing repeated names, so a generated
// namespace cannot take the name of another repository (e.g. "service-2").
fn merge_inputs(repos: &[PathBuf]) -> Result<Vec<(PathBuf, String)>> {
    let mut inputs = Vec::with_capacity(repos.len());
    let mut reserved = HashSet::new();
    for repo in repos {
        let dir = resolve_repo_rgctl_dir(repo)?;
        let name = repo_display_name(repo, &dir);
        reserved.insert(name.clone());
        inputs.push((dir, name));
    }
    let mut counts = HashMap::new();
    // Assign suffixes in path order independently of merge argument order.
    let mut indices: Vec<_> = (0..inputs.len()).collect();
    indices.sort_by(|&a, &b| inputs[a].0.cmp(&inputs[b].0));
    for index in indices {
        let name = &mut inputs[index].1;
        let count = counts.entry(name.clone()).or_insert(0);
        *count += 1;
        if *count > 1 {
            loop {
                let candidate = format!("{name}-{count}");
                if reserved.insert(candidate.clone()) {
                    *name = candidate;
                    break;
                }
                *count += 1;
            }
        }
    }
    Ok(inputs)
}

/// Merge multiple discovered repositories into one columnar snapshot under `out`.
pub fn merge_repositories(repos: &[PathBuf], out: &Path) -> Result<MergeReport> {
    merge_repositories_with_remap(repos, out, |_, _, _, _| Ok(()))
}

/// Supply each input snapshot's exact UUID mapping to a procedural archive merger.
pub fn merge_repositories_with_remap(
    repos: &[PathBuf],
    out: &Path,
    mut on_input: impl FnMut(&Path, &str, &str, &FxHashMap<Uuid, Uuid>) -> Result<()>,
) -> Result<MergeReport> {
    if repos.is_empty() {
        return Err(Error::GraphError(
            "rgctl merge requires at least one repository path".into(),
        ));
    }

    let mut repo_names = Vec::with_capacity(repos.len());
    let mut merged_nodes = Vec::new();
    let mut merged_edges = Vec::new();
    let mut node_repo: FxHashMap<Uuid, usize> = FxHashMap::default();
    let mut route_canonical: FxHashMap<String, Uuid> = FxHashMap::default();
    let mut seen_edges: FxHashSet<(Uuid, Uuid, EdgeType)> = FxHashSet::default();
    let mut parked_with_repo = Vec::new();

    for (repo_idx, (rgctl, repo_name)) in merge_inputs(repos)?.into_iter().enumerate() {
        let input = MmappedGraphSnapshot::open(&rgctl.join(SNAPSHOT_FILE))?.prepared()?;
        merged_nodes.reserve(input.nodes.len());
        node_repo.reserve(input.nodes.len());
        merged_edges.reserve(input.edges.len());
        seen_edges.reserve(input.edges.len());

        // IDs in edges and parked records belong to this input snapshot. Assign
        // their final merged IDs once, including canonical routes shared by inputs.
        let mut id_remap = FxHashMap::default();
        for node in input.nodes {
            let (old_id, node) = namespace_node(node, &repo_name);
            if is_route_node(&node) {
                let route_key = node.qualified_name.as_deref().unwrap_or(node.name.as_str());
                if let Some(&canon) = route_canonical.get(route_key) {
                    id_remap.insert(old_id, canon);
                    continue;
                }
                route_canonical.insert(route_key.to_owned(), node.id);
            }
            if node.id != old_id {
                id_remap.insert(old_id, node.id);
            }
            node_repo.insert(node.id, repo_idx);
            merged_nodes.push(node);
        }
        on_input(&rgctl, &repo_name, &input.content_digest, &id_remap)?;
        let remap = |id| id_remap.get(&id).copied().unwrap_or(id);
        for mut edge in input.edges {
            edge.from = remap(edge.from);
            edge.to = remap(edge.to);
            if seen_edges.insert((edge.from, edge.to, edge.edge_type)) {
                merged_edges.push(edge);
            }
        }
        let parked_path = rgctl.join(PARKED_RELATIONS_FILE);
        if parked_path.is_file() {
            for mut rec in load_parked_relations(&parked_path)? {
                rec.from_node_id = remap(rec.from_node_id);
                rec.stub_node_id = rec.stub_node_id.map(remap);
                parked_with_repo.push((repo_idx, rec));
            }
        }
        repo_names.push(repo_name);
    }
    let parked_relations_evaluated = parked_with_repo.len();

    let export_index = CrossRepoExportIndex::build(&merged_nodes, &node_repo, &repo_names);

    let mut cross_repo_edges_resolved = 0usize;
    let mut stubs_rewired = 0usize;
    let mut ambiguous_skipped = 0usize;
    let mut stubs_to_prune: FxHashSet<Uuid> = FxHashSet::default();
    let mut stub_remaining_degree: FxHashMap<Uuid, usize> = FxHashMap::default();
    let stub_ids: FxHashSet<Uuid> = merged_nodes
        .iter()
        .filter(|n| is_external_stub(n))
        .map(|n| n.id)
        .collect();

    // Count non-containment incoming edges for stubs in O(E).
    // (`Contains` from `<external>` File node is structural and must not prevent stub pruning.)
    for edge in &merged_edges {
        if !matches!(edge.edge_type, EdgeType::Contains | EdgeType::DefinedIn)
            && stub_ids.contains(&edge.to)
        {
            *stub_remaining_degree.entry(edge.to).or_default() += 1;
        }
    }

    let mut pending_go = Vec::new();
    // Batch `(from, stub)` edge drops so stub rewiring stays O(E) instead of O(|stubs| × E).
    let mut stub_edges_to_drop: FxHashSet<(Uuid, Uuid)> = FxHashSet::default();
    let mut resolved_stubs_seen: FxHashSet<Uuid> = FxHashSet::default();
    for (src_repo, mut rec) in parked_with_repo {
        let targets = match export_index.resolve_parked(&rec, src_repo) {
            ResolveOutcome::Resolved(target) => smallvec::smallvec![target],
            ResolveOutcome::GoBuildAlternatives(targets) => targets,
            ResolveOutcome::Ambiguous => {
                ambiguous_skipped += 1;
                continue;
            }
            ResolveOutcome::Unresolved => {
                if rec.from_file.ends_with(".go") {
                    // UUIDs were translated into this output snapshot's namespace.
                    rec.from_file = format!("{}/{}", repo_names[src_repo], rec.from_file);
                    pending_go.push(rec);
                }
                continue;
            }
        };
        let edge_type = relation_type_to_edge_type(rec.relation_type);
        if let Some(stub) = rec.stub_node_id {
            stub_edges_to_drop.insert((rec.from_node_id, stub));
            resolved_stubs_seen.insert(stub);
        }

        for target in targets {
            let edge = Edge::new(rec.from_node_id, target, edge_type)
                .with_property("cross_repo".into(), "true".into())
                .with_property("call_site_line".into(), rec.call_site_line.to_string());
            let key = (edge.from, edge.to, edge.edge_type);
            if seen_edges.insert(key) {
                merged_edges.push(edge);
                cross_repo_edges_resolved += 1;
            }
        }
    }

    if !stub_edges_to_drop.is_empty() {
        let mut rewired_pairs: FxHashSet<(Uuid, Uuid)> = FxHashSet::default();
        merged_edges.retain(|e| {
            let pair = (e.from, e.to);
            if stub_edges_to_drop.contains(&pair) {
                seen_edges.remove(&(e.from, e.to, e.edge_type));
                rewired_pairs.insert(pair);
                if let Some(deg) = stub_remaining_degree.get_mut(&e.to) {
                    *deg = deg.saturating_sub(1);
                }
                return false;
            }
            true
        });
        stubs_rewired = rewired_pairs.len();
        for stub in resolved_stubs_seen {
            if stub_remaining_degree.get(&stub).copied().unwrap_or(0) == 0 {
                stubs_to_prune.insert(stub);
            }
        }
    }

    if !stubs_to_prune.is_empty() {
        merged_nodes.retain(|n| !stubs_to_prune.contains(&n.id));
        merged_edges
            .retain(|e| !stubs_to_prune.contains(&e.from) && !stubs_to_prune.contains(&e.to));
        let remaining_stubs = merged_nodes.iter().any(is_external_stub);
        if !remaining_stubs {
            merged_nodes.retain(|n| {
                !(n.node_type == NodeType::File
                    && (n.file_path.as_deref() == Some("<external>")
                        || n.name.as_str() == "<external>"))
            });
        }
    }

    // Drop merge-resolution indexes before composing Go method sets or populating MemoryBackend.
    drop(export_index);
    drop(node_repo);
    drop(route_canonical);
    drop(stub_ids);
    drop(stub_remaining_degree);
    drop(stubs_to_prune);

    if repos.len() > 1 {
        crate::GraphBuilder::compose_go_method_sets(
            &merged_nodes,
            &mut merged_edges,
            &mut seen_edges,
        );
    }
    drop(seen_edges);
    let mut backend = MemoryBackend::new();
    backend.insert_nodes_batch(merged_nodes)?;
    backend.insert_edges_batch(merged_edges)?;

    let out_rgctl = artifact_dir(out);
    std::fs::create_dir_all(&out_rgctl)?;
    let out_snap = out_rgctl.join(SNAPSHOT_FILE);
    write_columnar_from_backend(&backend, &out_snap)?;
    let parked_path = out_rgctl.join(PARKED_RELATIONS_FILE);
    if !pending_go.is_empty() || parked_path.exists() {
        // Refresh the output sidecar even when the last outstanding import resolved.
        crate::parked_relations::save_parked_relations(&parked_path, &pending_go)?;
    }

    let total_nodes = backend.all_nodes()?.len();
    let total_edges = backend.all_edges()?.len();

    Ok(MergeReport {
        repos_merged: repos.len(),
        total_nodes,
        total_edges,
        parked_relations_evaluated,
        cross_repo_edges_resolved,
        stubs_rewired,
        ambiguous_skipped,
    })
}

#[cfg(test)]
#[path = "tests/merge_tests.rs"]
mod tests;
