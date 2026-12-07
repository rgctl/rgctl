//! Pooled include liveness through production incremental update entry points.
//! Native source occurrences remain separate from the globally shared reference.
use rgctl_extraction::{Extractor, GraphBuilder};
use rgctl_graph::{
    code_graph::CodeGraph,
    csr::edge_type_to_u8,
    schema::{EdgeType, Node, NodeType},
};
use rgctl_incremental::{ChangeSet, IncrementalUpdater, UpdateOptions};
use rgctl_plugin_api::SymbolType;
use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
    process::Command,
    sync::Arc,
};
use tempfile::TempDir;
use uuid::Uuid;

#[derive(Clone, Copy, Debug)]
enum Route {
    Memory,
    Columnar,
    SnapshotDelta,
}

struct Fixture {
    _temp: TempDir,
    root: PathBuf,
    graph: CodeGraph,
    registry: Arc<rgctl_registry::LanguageRegistry>,
    includes: BTreeMap<String, usize>,
    foreign: Vec<Node>,
    pooled_id: Uuid,
}

fn external_import(name: &str, seed: &[u8]) -> Node {
    let mut node = Node::new(NodeType::Import, name)
        .with_property("kind".into(), "external_package".into())
        .with_property("language".into(), "python".into());
    node.id = Uuid::new_v5(&Uuid::NAMESPACE_DNS, seed);
    node
}

fn source(file: &str, includes: usize) -> String {
    format!(
        "{}int {}(void) {{ return 0; }}\n",
        "#include \"shared.h\"\n".repeat(includes),
        file.strip_suffix(".c").unwrap()
    )
}

fn native_graph(
    root: &Path,
    registry: &Arc<rgctl_registry::LanguageRegistry>,
    includes: &BTreeMap<String, usize>,
    order: &[&str],
    foreign: &[Node],
) -> CodeGraph {
    let extractor = Extractor::new(Arc::clone(registry));
    let mut builder = GraphBuilder::new();
    let mut tails = Vec::new();
    for file in order {
        let Some(count) = includes.get(*file) else {
            continue;
        };
        let path = root.join(file);
        let mut facts = extractor.extract_file(&path).unwrap();
        let occurrences: Vec<_> = facts
            .symbols
            .iter()
            .filter(|symbol| symbol.symbol_type == SymbolType::Import)
            .collect();
        assert_eq!(occurrences.len(), *count, "native includes in {file}");
        for (index, occurrence) in occurrences.iter().enumerate() {
            assert_eq!(occurrence.name, "shared.h");
            assert_eq!(occurrence.location.file, path.to_str().unwrap());
            assert_eq!(occurrence.location.start_line, index + 1);
            let range =
                occurrence.start_byte.unwrap() as usize..occurrence.end_byte.unwrap() as usize;
            assert_eq!(
                std::str::from_utf8(&facts.source[range]).unwrap().trim(),
                "#include \"shared.h\""
            );
        }
        tails.push(extractor.populate_pass1(&mut facts, &mut builder).unwrap());
    }
    builder.build_resolution_indexes();
    extractor.populate_pass2(&tails, &mut builder).unwrap();
    let (nodes, edges) = builder.into_graph();
    let mut graph = CodeGraph::new();
    graph.load(nodes, edges).unwrap();
    graph
        .backend_mut()
        .insert_nodes_batch(foreign.to_vec())
        .unwrap();
    graph
}

impl Fixture {
    fn new(order: &[&str], counts: &[(&str, usize)], same_name_foreign: bool) -> Self {
        let temp = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(temp.path()).unwrap();
        let registry = Arc::new(rgctl_languages::default_registry());
        let includes: BTreeMap<_, _> = counts
            .iter()
            .map(|(file, count)| ((*file).to_owned(), *count))
            .collect();
        for (file, count) in &includes {
            fs::write(root.join(file), source(file, *count)).unwrap();
        }
        let mut foreign = vec![external_import(
            "foreign.package",
            b"include-lifecycle-foreign",
        )];
        if same_name_foreign {
            foreign.push(external_import(
                "shared.h",
                b"include-lifecycle-same-name-foreign",
            ));
        }
        let graph = native_graph(&root, &registry, &includes, order, &foreign);
        // Production discover persists file tracking alongside the snapshot.
        // Explicit-path deletion relies on that initial set of known files.
        let mut tracker = rgctl_incremental::FileTracker::new(&root);
        let files: Vec<_> = includes.keys().map(|file| root.join(file)).collect();
        tracker.index_files(&files, &graph).unwrap();
        tracker.save().unwrap();
        let imports = graph.find_by_type(NodeType::Import).unwrap();
        let pooled: Vec<_> = imports
            .iter()
            .filter(|node| node.get_property("kind") == Some("include"))
            .collect();
        assert_eq!(pooled.len(), 1);
        let pooled_id = pooled[0].id;
        assert!(foreign.iter().all(|node| node.id != pooled_id));
        Self {
            _temp: temp,
            root,
            graph,
            registry,
            includes,
            foreign,
            pooled_id,
        }
    }

    fn snapshot_path(&self) -> PathBuf {
        self.root.join(".rgctl/graph.snapshot.bin")
    }

    fn update(&mut self, file: &str, count: Option<usize>, route: Route) {
        let changes = if let Some(count) = count {
            fs::write(self.root.join(file), source(file, count)).unwrap();
            self.includes.insert(file.to_owned(), count);
            ChangeSet {
                changed: vec![file.to_owned()],
                ..Default::default()
            }
        } else {
            fs::remove_file(self.root.join(file)).unwrap();
            self.includes.remove(file);
            ChangeSet {
                deleted: vec![file.to_owned()],
                ..Default::default()
            }
        };
        let updater = IncrementalUpdater::with_options(
            Arc::clone(&self.registry),
            UpdateOptions {
                cascade_depth: 0,
                thread_count: Some(1),
                ..Default::default()
            },
        );
        match route {
            Route::Memory => {
                // Public apply_change_set otherwise switches to columnar when a
                // prior query assertion saved the snapshot. Exercise memory on
                // every transition, including the final reference removal.
                if self.snapshot_path().exists() {
                    fs::remove_file(self.snapshot_path()).unwrap();
                }
                updater
                    .apply_change_set(&mut self.graph, &self.root, changes)
                    .unwrap();
            }
            Route::Columnar => {
                self.graph.save_snapshot(&self.root).unwrap();
                updater
                    .update_repo_files(&self.root, &[file.to_owned()])
                    .unwrap();
                self.graph = CodeGraph::open_snapshot(&self.snapshot_path()).unwrap();
            }
            Route::SnapshotDelta => {
                self.graph.save_snapshot(&self.root).unwrap();
                let scratch = tempfile::tempdir().unwrap();
                let output = scratch.path().join("updated.snapshot.bin");
                updater
                    .apply_change_set_to_snapshot(
                        &self.snapshot_path(),
                        &output,
                        &scratch.path().join("work"),
                        &self.root,
                        changes,
                    )
                    .unwrap();
                fs::copy(output, self.snapshot_path()).unwrap();
                self.graph = CodeGraph::open_snapshot(&self.snapshot_path()).unwrap();
            }
        }
    }

    fn json(&self, args: &[&str]) -> Value {
        let output = Command::new(env!("CARGO_BIN_EXE_rgctl"))
            .current_dir(&self.root)
            .args(args)
            .args(["-f", "json"])
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        serde_json::from_slice(&output.stdout).unwrap()
    }

    fn assert_state(&self) {
        let expected_users: BTreeSet<_> = self
            .includes
            .iter()
            .filter(|(_, count)| **count > 0)
            .map(|(file, _)| self.root.join(file).to_string_lossy().into_owned())
            .collect();
        let snapshot = self.graph.snapshot().unwrap();
        let pooled: Vec<_> = snapshot
            .nodes
            .iter()
            .filter(|node| node.get_property("kind") == Some("include"))
            .collect();
        assert_eq!(
            pooled.len(),
            usize::from(!expected_users.is_empty()),
            "pooled include must disappear exactly when its last source use disappears"
        );
        if let Some(reference) = pooled.first() {
            assert_eq!(
                reference.id, self.pooled_id,
                "surviving/re-added use changed identity"
            );
            assert_eq!(reference.name.as_str(), "shared.h");
            assert!(reference.file_path.is_none());
            assert!(reference.start_line.is_none() && reference.end_line.is_none());
            assert!(reference.start_byte.is_none() && reference.end_byte.is_none());
        }
        for foreign in &self.foreign {
            let actual = snapshot
                .nodes
                .iter()
                .find(|node| node.id == foreign.id)
                .unwrap();
            assert_eq!(
                serde_json::to_value(actual).unwrap(),
                serde_json::to_value(foreign).unwrap(),
                "unrelated fileless import was changed or garbage-collected"
            );
        }
        let actual_users: BTreeSet<_> = snapshot
            .edges
            .iter()
            .filter(|edge| edge.edge_type == EdgeType::Uses && edge.to == self.pooled_id)
            .map(|edge| {
                let node = snapshot
                    .nodes
                    .iter()
                    .find(|node| node.id == edge.from)
                    .unwrap();
                assert_eq!(node.node_type, NodeType::File);
                node.file_path.as_deref().unwrap().to_owned()
            })
            .collect();
        assert_eq!(
            actual_users, expected_users,
            "exact surviving source Uses endpoints"
        );
        let expected_files: BTreeSet<_> = self
            .includes
            .keys()
            .map(|file| self.root.join(file).to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            snapshot
                .nodes
                .iter()
                .filter(|node| node.node_type == NodeType::File)
                .map(|node| node.file_path.as_deref().unwrap().to_owned())
                .collect::<BTreeSet<_>>(),
            expected_files
        );
        assert_eq!(
            snapshot
                .nodes
                .iter()
                .filter(|node| node.node_type == NodeType::Function)
                .map(|node| node.name.as_str())
                .collect::<BTreeSet<_>>(),
            self.includes
                .keys()
                .map(|file| file.strip_suffix(".c").unwrap())
                .collect()
        );
        assert_eq!(
            snapshot.nodes.len(),
            self.includes.len() * 2 + self.foreign.len() + pooled.len(),
            "exact complete node inventory, including fileless foreign controls"
        );

        // Compare the complete typed graph to native extraction of the same
        // final source bytes at the same physical root, without changing disk.
        let order: Vec<_> = self.includes.keys().map(String::as_str).collect();
        let fresh = native_graph(
            &self.root,
            &self.registry,
            &self.includes,
            &order,
            &self.foreign,
        );
        let fresh = fresh.snapshot().unwrap();
        let inventory = |nodes: &[Node]| {
            nodes
                .iter()
                .map(|node| (node.id, serde_json::to_value(node).unwrap()))
                .collect::<BTreeMap<_, _>>()
        };
        assert_eq!(
            inventory(&snapshot.nodes),
            inventory(&fresh.nodes),
            "incremental node identity/provenance differs from fresh native extraction"
        );
        let topology = |edges: &[rgctl_graph::schema::Edge]| {
            edges
                .iter()
                .map(|edge| (edge.from, edge.to, edge_type_to_u8(edge.edge_type)))
                .collect::<BTreeSet<_>>()
        };
        assert_eq!(
            topology(&snapshot.edges),
            topology(&fresh.edges),
            "incremental topology differs from fresh native extraction"
        );

        self.graph.save_snapshot(&self.root).unwrap();
        let found = self.json(&["find", "shared.h", "--type", "import"]);
        let expected_ids: BTreeSet<_> = self
            .foreign
            .iter()
            .filter(|node| node.name.as_str() == "shared.h")
            .map(|node| node.id.to_string())
            .chain((!expected_users.is_empty()).then(|| self.pooled_id.to_string()))
            .collect();
        let entities = match found.get("entities") {
            Some(Value::Array(entities)) => entities.as_slice(),
            None if found["total"].as_u64() == Some(0) => &[],
            value => panic!("invalid find entities/total response: {value:?}; {found}"),
        };
        assert_eq!(
            entities
                .iter()
                .map(|node| node["id"].as_str().unwrap().to_owned())
                .collect::<BTreeSet<_>>(),
            expected_ids
        );
        assert_eq!(
            found["total"].as_u64().unwrap() as usize,
            expected_ids.len()
        );
        let inventory = self.json(&["inventory", "--by", "type"]);
        let imports = inventory["counts"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["key"] == "import")
            .unwrap();
        assert_eq!(
            imports["count"].as_u64().unwrap() as usize,
            self.foreign.len() + pooled.len()
        );
    }
}

fn changed_last(route: Route) {
    let mut fixture = Fixture::new(&["a.c"], &[("a.c", 2)], false);
    fixture.assert_state();
    fixture.update("a.c", Some(1), route);
    fixture.assert_state();
    fixture.update("a.c", Some(0), route);
    fixture.assert_state();
}

fn deleted_last(route: Route) {
    let mut fixture = Fixture::new(&["a.c"], &[("a.c", 1)], false);
    fixture.assert_state();
    fixture.update("a.c", None, route);
    fixture.assert_state();
}

fn shared_lifecycle(route: Route) {
    for order in [["a.c", "b.c"], ["b.c", "a.c"]] {
        let mut fixture = Fixture::new(&order, &[("a.c", 1), ("b.c", 2)], false);
        fixture.assert_state();
        fixture.update(order[0], Some(0), route);
        fixture.assert_state();
        fixture.update(order[1], Some(3), route);
        fixture.assert_state();
        fixture.update(order[0], Some(2), route);
        fixture.assert_state();
        fixture.update(order[1], None, route);
        fixture.assert_state();
        fixture.update(order[0], Some(0), route);
        fixture.assert_state();
    }
}

#[test]
fn memory_changed_last_occurrence_removes_reference_and_search_hit() {
    changed_last(Route::Memory);
}
#[test]
fn columnar_changed_last_occurrence_removes_reference_and_search_hit() {
    changed_last(Route::Columnar);
}
#[test]
fn memory_deleted_last_file_removes_reference_and_search_hit() {
    deleted_last(Route::Memory);
}
#[test]
fn columnar_deleted_last_file_removes_reference_and_search_hit() {
    deleted_last(Route::Columnar);
}
#[test]
fn memory_shared_reference_survives_users_duplicates_and_readdition_in_either_order() {
    shared_lifecycle(Route::Memory);
}
#[test]
fn columnar_shared_reference_survives_users_duplicates_and_readdition_in_either_order() {
    shared_lifecycle(Route::Columnar);
}
#[test]
fn snapshot_delta_collects_only_the_unused_include_not_same_name_foreign_import() {
    let mut fixture = Fixture::new(&["a.c", "b.c"], &[("a.c", 2), ("b.c", 1)], true);
    fixture.assert_state();
    fixture.update("a.c", Some(0), Route::SnapshotDelta);
    fixture.assert_state();
    fixture.update("b.c", None, Route::SnapshotDelta);
    fixture.assert_state();
}
