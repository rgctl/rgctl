//! Shared helpers for the consolidated `rgctl-test-suite` workspace crate.
//!
//! Provides:
//! - [`repo_root`] — absolute path to the repository root (independent of crate manifest dir).
//! - [`extract_graph`] — fast in-process multi-file extraction + `GraphBuilder` population.
//! - [`render_canonical_graph`] — deterministic, UUID-free canonical graph renderer designed
//!   for `expect-test` (`expect!` / `expect_file!`, updated with `UPDATE_EXPECT=1 cargo test`).

pub use expect_test::{Expect, expect, expect_file};

pub mod analysis_helpers;
pub mod graph_audit;

use rgctl_extraction::{Extractor, GraphBuilder};
use rgctl_graph::schema::{Edge, EdgeType, Node, NodeType};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use uuid::Uuid;

/// Absolute path to the workspace repository root.
pub fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("crates/rgctl-test-suite must live two levels below repo root")
        .to_path_buf()
}

/// Shared default [`rgctl_registry::LanguageRegistry`] initialized once per test binary.
pub fn shared_registry() -> &'static Arc<rgctl_registry::LanguageRegistry> {
    static REGISTRY: OnceLock<Arc<rgctl_registry::LanguageRegistry>> = OnceLock::new();
    REGISTRY.get_or_init(|| Arc::new(rgctl_languages::default_registry()))
}

/// Shared [`Extractor`] anchored at `/repo` for deterministic in-process fixture extraction.
pub fn shared_extractor() -> &'static Extractor {
    static EXTRACTOR: OnceLock<Extractor> = OnceLock::new();
    EXTRACTOR.get_or_init(|| Extractor::new(Arc::clone(shared_registry())).with_repo_root("/repo"))
}

/// Extract and populate an in-process `(nodes, edges)` graph from virtual `(rel_path, source)` files.
pub fn extract_graph(files: &[(&str, &str)]) -> (Vec<Node>, Vec<Edge>) {
    let extractor = shared_extractor();
    let extractions: Vec<_> = files
        .iter()
        .map(|(file, source)| {
            let path = Path::new("/repo").join(file);
            extractor
                .extract_file_with_source(&path, source.as_bytes().to_vec())
                .unwrap_or_else(|err| panic!("{file}: extraction failed: {err}"))
        })
        .collect();
    let mut builder = GraphBuilder::new();
    builder.set_materialize_fields(true);
    extractor
        .populate_graph(&extractions, &mut builder)
        .expect("populate graph");
    builder.into_graph()
}

fn canonical_node_label(node: &Node) -> String {
    let name = node
        .qualified_name
        .as_deref()
        .filter(|q| !q.is_empty())
        .unwrap_or(node.name.as_str());
    format!("{:?}:{}", node.node_type, name)
}

fn normalize_display_path(raw: &str) -> &str {
    raw.strip_prefix("/repo/")
        .or_else(|| raw.strip_prefix("/repo\\"))
        .unwrap_or(raw)
}

/// Render a deterministic, sorted, UUID-free summary of graph nodes and edges for `expect-test`.
///
/// Filters out `NodeType::File` boilerplate and `EdgeType::DefinedIn` / `EdgeType::Contains`
/// unless explicitly included via [`render_canonical_graph_filtered`].
pub fn render_canonical_graph(nodes: &[Node], edges: &[Edge]) -> String {
    render_canonical_graph_filtered(
        nodes,
        edges,
        |n| n.node_type != NodeType::File,
        |e| !matches!(e.edge_type, EdgeType::DefinedIn | EdgeType::Contains),
    )
}

/// Render a deterministic, sorted, UUID-free summary of graph nodes and edges with custom predicates.
pub fn render_canonical_graph_filtered(
    nodes: &[Node],
    edges: &[Edge],
    keep_node: impl Fn(&Node) -> bool,
    keep_edge: impl Fn(&Edge) -> bool,
) -> String {
    let mut label_counts: HashMap<String, usize> = HashMap::with_capacity(nodes.len());
    for n in nodes {
        *label_counts.entry(canonical_node_label(n)).or_default() += 1;
    }
    let labels: HashMap<Uuid, String> = nodes
        .iter()
        .map(|n| {
            let base = canonical_node_label(n);
            let disambiguated = if label_counts.get(&base).copied().unwrap_or(0) > 1 {
                match (n.file_path.as_deref(), n.start_line) {
                    (Some(path), Some(line)) => {
                        format!("{base}[{}:{line}]", normalize_display_path(path))
                    }
                    (None, Some(line)) => format!("{base}[:{line}]"),
                    _ => base,
                }
            } else {
                base
            };
            (n.id, disambiguated)
        })
        .collect();

    let mut node_lines: Vec<String> = nodes
        .iter()
        .filter(|n| keep_node(n))
        .map(|n| {
            let label = &labels[&n.id];
            match (n.file_path.as_deref(), n.start_line) {
                (Some(path), Some(line)) => {
                    format!("NODE {label} @ {}:{line}", normalize_display_path(path))
                }
                (Some(path), None) => format!("NODE {label} @ {}", normalize_display_path(path)),
                _ => format!("NODE {label}"),
            }
        })
        .collect();
    node_lines.sort();

    let mut edge_lines: Vec<String> = edges
        .iter()
        .filter(|e| keep_edge(e))
        .map(|e| {
            let from = labels
                .get(&e.from)
                .map(String::as_str)
                .unwrap_or("<missing>");
            let to = labels.get(&e.to).map(String::as_str).unwrap_or("<missing>");
            format!("EDGE {:?} {from} -> {to}", e.edge_type)
        })
        .collect();
    edge_lines.sort();

    let mut out = String::new();
    for line in node_lines {
        out.push_str(&line);
        out.push('\n');
    }
    for line in edge_lines {
        out.push_str(&line);
        out.push('\n');
    }
    out
}

/// Locate an up-to-date `rgctl` CLI binary for conformance tests that verify CLI persistence.
///
/// Respects `CARGO_BIN_EXE_rgctl` when set by Cargo/CI; otherwise invokes `cargo build --bin rgctl`
/// once per test process so local source edits never silently run against a stale binary.
pub fn rgctl_bin() -> PathBuf {
    static BIN: OnceLock<PathBuf> = OnceLock::new();
    BIN.get_or_init(|| {
        if let Some(p) = std::env::var_os("CARGO_BIN_EXE_rgctl") {
            let pb = PathBuf::from(p);
            if pb.is_file() {
                return pb;
            }
        }
        let target_dir = std::env::var_os("CARGO_TARGET_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| repo_root().join("target"));
        let exe = if cfg!(windows) { "rgctl.exe" } else { "rgctl" };
        let debug_bin = target_dir.join("debug").join(exe);
        let status = std::process::Command::new("cargo")
            .args(["build", "--bin", "rgctl"])
            .current_dir(repo_root())
            .status()
            .expect("spawn cargo build --bin rgctl");
        assert!(status.success(), "cargo build --bin rgctl failed");
        assert!(
            debug_bin.is_file(),
            "expected built rgctl binary at {}",
            debug_bin.display()
        );
        debug_bin
    })
    .clone()
}
