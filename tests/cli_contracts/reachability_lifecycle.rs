//! White-box checks for graph and procedural archive preservation.
#[path = "../support/go_reachability_lifecycle.rs"]
mod go;
use rgctl_lang_go::reachability::GoReachability;
#[path = "../support/reachability_snapshots.rs"]
mod snapshot_tests;

use rgctl_graph::schema::{EdgeType, Node, NodeType};
use rgctl_graph::{SNAPSHOT_FILE, SnapshotNodeStore, assert_graph_invariants};
use rgctl_pipeline::{PipelineConfig, ProcessingPipeline};
use rgctl_registry::LanguageRegistry;
use std::collections::{BTreeSet, HashMap};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::Arc;
use tempfile::TempDir;
use uuid::Uuid;

#[derive(Debug, PartialEq, Eq)]
enum Assessment {
    Candidate,
    ExcludedUnderPremises,
    Unknown,
}

#[derive(Default)]
struct SnapshotProjection {
    nodes: BTreeSet<String>,
    edges: BTreeSet<(String, String)>,
}

impl SnapshotProjection {
    fn reachable(&self, root: &str) -> BTreeSet<String> {
        let mut seen = BTreeSet::new();
        let mut pending = vec![root.to_owned()];
        while let Some(body) = pending.pop() {
            if seen.insert(body.clone()) {
                pending.extend(
                    self.edges
                        .iter()
                        .filter(|(from, _)| from == &body)
                        .map(|(_, to)| to.clone()),
                );
            }
        }
        seen
    }

    fn assess(&self, from: &str, to: &str, complete: bool) -> Assessment {
        self.assess_roots(&[from], to, complete)
    }

    fn assess_roots(&self, roots: &[&str], target: &str, complete: bool) -> Assessment {
        if !self.nodes.contains(target) {
            return Assessment::Unknown;
        }
        if roots
            .iter()
            .any(|&root| self.nodes.contains(root) && self.reachable(root).contains(target))
        {
            return Assessment::Candidate;
        }
        if complete && roots.iter().all(|&root| self.nodes.contains(root)) {
            Assessment::ExcludedUnderPremises
        } else {
            Assessment::Unknown
        }
    }
}

struct View {
    nodes: HashMap<Uuid, Node>,
    edges: Vec<(Uuid, Uuid, EdgeType)>,
    candidates: SnapshotProjection,
    combined: Option<GoReachability>,
    symbolic: rgctl_graph::structural_membership::SymbolicMembership,
}

impl View {
    fn load(path: &Path) -> Self {
        let store = SnapshotNodeStore::open(path).expect("open real fixture snapshot");
        let col = store.mmap().columnar().expect("columnar fixture snapshot");
        assert_graph_invariants(col).expect("structural invariants before semantic audit");
        let mut nodes = HashMap::new();
        let mut candidates = SnapshotProjection::default();
        for index in 0..col.node_count() {
            let node = col
                .materialize_node_at(index)
                .expect("materialize fixture node");
            candidates.nodes.insert(node.id.to_string());
            nodes.insert(node.id, node);
        }
        let mut edges = Vec::new();
        for index in 0..col.edge_count() {
            let (from, to, kind) = col.edge_at(index).expect("fixture edge");
            edges.push((from, to, kind));
            match kind {
                EdgeType::Calls => {
                    candidates.edges.insert((from.to_string(), to.to_string()));
                }
                EdgeType::Overrides => {
                    candidates.edges.insert((to.to_string(), from.to_string()));
                }
                _ => {}
            }
        }
        Self {
            nodes,
            edges,
            candidates,
            combined: None,
            symbolic: rgctl_graph::structural_membership::SymbolicMembership::build(&store)
                .unwrap(),
        }
    }

    // Fixture names are unique; ambiguous or absent identities remain unknown.
    // This only selects endpoints. It never manufactures a graph relationship.
    fn endpoint(&self, logical: &str, callable: bool) -> Option<Uuid> {
        let mut matching = self.nodes.values().filter(|node| {
            if (node.node_type == NodeType::Function) != callable {
                return false;
            }
            let qualified = node.qualified_name.as_deref().unwrap_or(node.name.as_str());
            let qualified = qualified.replace("::", ".").replace('#', ".");
            qualified == logical || qualified.ends_with(&format!(".{logical}"))
        });
        let found = matching.next()?.id;
        matching.next().is_none().then_some(found)
    }

    fn implements(&self, concrete: &str, interface: &str) -> bool {
        self.endpoint(concrete, false)
            .zip(self.endpoint(interface, false))
            .is_some_and(|(from, to)| {
                self.edges.contains(&(from, to, EdgeType::Implements))
                    || self.symbolic.contains(from, to)
            })
    }
}

fn command_output(command: &mut Command) -> Output {
    let output = command
        .output()
        .unwrap_or_else(|error| panic!("{command:?}: {error}"));
    assert!(
        output.status.success(),
        "{command:?}: {}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    output
}

fn configured_pipeline(threads: usize, cache: bool) -> ProcessingPipeline {
    let mut registry = LanguageRegistry::new();
    rgctl_lang_go::register(&mut registry);
    let registry = Arc::new(registry);
    ProcessingPipeline::with_config(
        registry,
        PipelineConfig {
            show_progress: false,
            thread_count: Some(threads),
            facts_cache: cache,
            ..PipelineConfig::default()
        },
    )
}

fn copy_fixture(directory: &str) -> TempDir {
    let repo = TempDir::new().expect("fixture repository");
    let source = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/runtime_reachability/go/review_lifecycle")
        .join(directory);
    for entry in walkdir::WalkDir::new(&source).min_depth(1) {
        let entry = entry.expect("fixture source entry");
        let to = repo
            .path()
            .join(entry.path().strip_prefix(&source).unwrap());
        if entry.file_type().is_dir() {
            fs::create_dir(to).unwrap();
        } else {
            fs::copy(entry.path(), to).expect("copy fixture");
        }
    }
    repo
}

#[test]
fn stale_and_missing_archives_do_not_prove_runtime_paths() {
    let repo = TempDir::new().unwrap();
    let root = repo.path();
    let file = root.join("lib.rs");
    let source = "fn leaf() {}\npub fn entry() { leaf(); }\n";
    fs::write(&file, source).unwrap();

    let discover = || {
        command_output(
            Command::new(env!("CARGO_BIN_EXE_rgctl"))
                .current_dir(root)
                .args(["discover", ".", "-l", "rust", "--with-cfg"]),
        );
    };
    discover();

    let view = View::load(&root.join(".rgctl").join(rgctl_graph::SNAPSHOT_FILE));
    let from = view.endpoint("entry", true).unwrap().to_string();
    let to = view.endpoint("leaf", true).unwrap().to_string();
    let check_pair = |expected: &str| {
        let args = ["cpg", "reachability", "--from", &from, "--to", &to];
        let human = command_output(
            Command::new(env!("CARGO_BIN_EXE_rgctl"))
                .current_dir(root)
                .args(args),
        );
        assert_eq!(String::from_utf8(human.stdout).unwrap().trim(), expected);
        let json = command_output(
            Command::new(env!("CARGO_BIN_EXE_rgctl"))
                .current_dir(root)
                .args(["-f", "json"])
                .args(args),
        );
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&json.stdout).unwrap(),
            serde_json::json!({
                "schema_version": 1, "from": from, "to": to, "assessment": expected,
            })
        );
    };
    check_pair("candidate");

    let archive_path = rgctl_analysis::CfgPdgArchive::default_path(root);
    let old_archive = fs::read(&archive_path).unwrap();
    fs::write(&file, format!("{source}pub fn added() {{}}\n")).unwrap();
    discover();
    check_pair("candidate");

    fs::write(&archive_path, old_archive).unwrap();
    let archive = rgctl_analysis::CfgPdgArchiveMmap::open(&archive_path).unwrap();
    let snapshot = SnapshotNodeStore::open_from_repo(root).unwrap();
    assert_ne!(
        archive.graph_digest(),
        Some(snapshot.content_digest().unwrap())
    );

    check_pair("unknown");
    let at = source.rfind("leaf()").unwrap();
    let json = command_output(
        Command::new(env!("CARGO_BIN_EXE_rgctl"))
            .current_dir(root)
            .args([
                "-f",
                "json",
                "cpg",
                "reachability",
                "--from",
                &from,
                "--at",
                &at.to_string(),
            ]),
    );
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&json.stdout).unwrap(),
        serde_json::json!({
            "schema_version": 1, "from": from, "at": at, "available": false, "targets": [],
        })
    );
    fs::remove_file(&archive_path).unwrap();
    check_pair("unknown");
}

fn fixture_snapshot(root: &Path, files: &[PathBuf]) -> (View, String) {
    fs::create_dir_all(root.join(".rgctl")).expect("fixture artifacts");
    let snapshot = root.join(".rgctl").join(SNAPSHOT_FILE);
    let (stats, digest) = configured_pipeline(1, false)
        .process_files_to_snapshot(root, files, &snapshot, None)
        .expect("extract real Go fixture snapshot");
    assert_eq!(stats.files_failed, 0, "fixture extraction failures");
    let mut view = View::load(&snapshot);
    let mut archive = rgctl_analysis::CfgPdgArchive {
        graph_digest: Some(digest.clone()),
        ..Default::default()
    };
    for file in files {
        let source = fs::read(file).unwrap();
        let parsed = rgctl_analysis::ParsedSourceFile::parse("go", &source).unwrap();
        for node in view.nodes.values().filter(|n| {
            n.node_type == NodeType::Function
                && n.file_path
                    .as_deref()
                    .is_some_and(|p| file.ends_with(p) || Path::new(p) == file)
        }) {
            let (Some(start), Some(end)) = (node.start_byte, node.end_byte) else {
                continue;
            };
            let Ok(cfg) = parsed.build_cfg_for_byte_range(
                "go",
                &source,
                &node.name,
                start as usize,
                end as usize,
            ) else {
                continue;
            };
            let pdg = rgctl_analysis::pdg::ProgramDependenceGraph::build(&cfg, &source).unwrap();
            archive.insert(rgctl_analysis::CfgPdgRecord {
                function_id: node.id,
                code_hash: node.code_hash.as_deref().unwrap_or_default().to_owned(),
                function_name: node.name.to_string(),
                file_path: node.file_path.as_deref().map(str::to_owned),
                cfg: Arc::new(cfg),
                pdg: Arc::new(pdg),
            });
        }
    }
    let path = rgctl_analysis::CfgPdgArchive::default_path(root);
    archive.write_to_path(&path).unwrap();
    let mmap = rgctl_analysis::CfgPdgArchiveMmap::open(&path).unwrap();
    view.combined = Some(
        GoReachability::from_snapshot(&SnapshotNodeStore::open(&snapshot).unwrap(), &mmap).unwrap(),
    );
    (view, digest)
}
