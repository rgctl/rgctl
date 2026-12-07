//! Default-import target proof must survive production persistence and updates.
use rgctl_extraction::{Extractor, GraphBuilder};
use rgctl_graph::schema::{Edge, EdgeType, Node, NodeType};
use std::collections::BTreeSet;
use std::path::Path;
use std::sync::{Arc, OnceLock};

struct AcceptanceGraph {
    nodes: Vec<Node>,
    edges: Vec<Edge>,
    #[allow(dead_code)]
    extractions: Vec<rgctl_extraction::FileExtraction>,
}

fn acceptance_registry() -> &'static Arc<rgctl_registry::LanguageRegistry> {
    static REGISTRY: OnceLock<Arc<rgctl_registry::LanguageRegistry>> = OnceLock::new();
    REGISTRY.get_or_init(|| Arc::new(rgctl_languages::default_registry()))
}

const WORKER: &str =
    "function left() { return 1; }\nfunction right() { return 2; }\nexport default left;\n";
const CONSUMER: &str =
    "import selected from './worker';\nexport function run() { return selected(); }\n";
const DECOY: &str = "export default function selected() { return 99; }\n";

fn files(extension: &str) -> Vec<(String, String)> {
    vec![
        (format!("worker.{extension}"), WORKER.into()),
        (format!("consumer.{extension}"), CONSUMER.into()),
        (format!("decoy.{extension}"), DECOY.into()),
    ]
}

fn declared<'a>(nodes: &'a [Node], file: &Path, source: &str, declaration: &str) -> &'a Node {
    assert_eq!(source.matches(declaration).count(), 1);
    let start = source.find(declaration).unwrap() as u32;
    let exact_file = file.canonicalize().unwrap_or_else(|_| file.to_path_buf());
    let found: Vec<_> = nodes
        .iter()
        .filter(|node| {
            node.node_type == NodeType::Function
                && node.file_path.as_deref().is_some_and(|path| {
                    let path = Path::new(path);
                    path.canonicalize().unwrap_or_else(|_| path.to_path_buf()) == exact_file
                })
                && node.start_byte == Some(start)
        })
        .collect();
    assert_eq!(
        found.len(),
        1,
        "exact declaration {file:?}:{declaration}: {nodes:#?}"
    );
    found[0]
}

fn contract(
    built: &AcceptanceGraph,
    root: &Path,
    extension: &str,
    worker: &str,
    consumer: &str,
    target: &str,
) -> [uuid::Uuid; 3] {
    let caller = declared(
        &built.nodes,
        &root.join(format!("consumer.{extension}")),
        consumer,
        "function run()",
    );
    let left = declared(
        &built.nodes,
        &root.join(format!("worker.{extension}")),
        worker,
        "function left()",
    );
    let right = declared(
        &built.nodes,
        &root.join(format!("worker.{extension}")),
        worker,
        "function right()",
    );
    let selected = if target == "left" { left } else { right };
    let actual: BTreeSet<_> = built
        .edges
        .iter()
        .filter(|edge| edge.edge_type == EdgeType::Calls && edge.from == caller.id)
        .map(|edge| edge.to)
        .collect();
    assert_eq!(
        actual,
        BTreeSet::from([selected.id]),
        "default target must exclude stale and decoy declarations"
    );
    assert!(
        !built
            .nodes
            .iter()
            .any(|node| node.file_path.as_deref() == Some("<external>")
                && matches!(node.name.as_str(), "left" | "right" | "selected")),
        "available default declarations must not become external stubs"
    );
    [caller.id, left.id, right.id]
}

fn memory(
    extractor: &Extractor,
    extractions: Vec<rgctl_extraction::FileExtraction>,
) -> AcceptanceGraph {
    let mut builder = GraphBuilder::new();
    builder.set_materialize_fields(true);
    extractor
        .populate_graph(&extractions, &mut builder)
        .unwrap();
    let (nodes, edges) = builder.into_graph();
    AcceptanceGraph {
        nodes,
        edges,
        extractions,
    }
}

fn read(path: &Path) -> AcceptanceGraph {
    let snapshot = rgctl_graph::CodeGraph::open_snapshot(path)
        .unwrap()
        .snapshot()
        .unwrap();
    AcceptanceGraph {
        nodes: snapshot.nodes,
        edges: snapshot.edges,
        extractions: Vec::new(),
    }
}

fn same_graph(left: &AcceptanceGraph, right: &AcceptanceGraph) {
    let nodes = |graph: &AcceptanceGraph| -> BTreeSet<_> {
        graph
            .nodes
            .iter()
            .map(|node| {
                (
                    node.id,
                    format!("{:?}", node.node_type),
                    node.qualified_name.as_deref(),
                    node.file_path.as_deref(),
                    node.start_byte,
                    node.end_byte,
                )
            })
            .map(|(id, kind, name, file, start, end)| {
                (
                    id,
                    kind,
                    name.map(str::to_owned),
                    file.map(str::to_owned),
                    start,
                    end,
                )
            })
            .collect()
    };
    let edges = |graph: &AcceptanceGraph| -> BTreeSet<_> {
        graph
            .edges
            .iter()
            .map(|edge| (edge.from, edge.to, format!("{:?}", edge.edge_type)))
            .collect()
    };
    assert_eq!(
        nodes(left),
        nodes(right),
        "exact persisted source inventory"
    );
    assert_eq!(edges(left), edges(right), "exact persisted topology");
}

#[test]
fn default_imports_survive_disk_facts_hits_parallel_stream_and_spill() {
    for extension in ["js", "ts"] {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().join("repo");
        std::fs::create_dir(&root).unwrap();
        let sources = files(extension);
        let paths: Vec<_> = sources
            .iter()
            .map(|(file, source)| {
                let path = root.join(file);
                std::fs::write(&path, source).unwrap();
                path
            })
            .collect();
        let cache = Arc::new(rgctl_extraction::FactsCache::new());
        let extractor = Extractor::new(Arc::clone(acceptance_registry()))
            .with_repo_root(root.to_str().unwrap())
            .with_facts_cache(Arc::clone(&cache));
        let extract = |extractor: &Extractor| -> Vec<_> {
            sources
                .iter()
                .map(|(file, source)| {
                    extractor
                        .extract_file_with_source(&root.join(file), source.as_bytes().to_vec())
                        .unwrap()
                })
                .collect()
        };
        let cold = memory(&extractor, extract(&extractor));
        assert_eq!(cache.miss_count(), 3);
        contract(&cold, &root, extension, WORKER, CONSUMER, "left");
        let cache_path = directory.path().join("facts.bin");
        cache.save_to_path(&cache_path).unwrap();
        let warm_cache =
            Arc::new(rgctl_extraction::FactsCache::load_from_path(&cache_path).unwrap());
        let warm_extractor = Extractor::new(Arc::clone(acceptance_registry()))
            .with_repo_root(root.to_str().unwrap())
            .with_facts_cache(Arc::clone(&warm_cache));
        let warm = memory(&warm_extractor, extract(&warm_extractor));
        assert_eq!(warm_cache.hit_count(), 3, "real disk facts-cache hits");
        same_graph(&cold, &warm);
        for threads in [1, 4] {
            let streaming_extractor = Extractor::new(Arc::clone(acceptance_registry()))
                .with_repo_root(root.to_str().unwrap());
            let mut builder =
                GraphBuilder::with_spill(directory.path().join(format!("spill-{threads}")))
                    .unwrap();
            builder.set_materialize_fields(true);
            let mut ordered = paths.clone();
            if threads > 1 {
                ordered.reverse();
            }
            let (_, tails, _) = rgctl_pipeline::stream::stream_into_graph(
                Some(threads),
                &streaming_extractor,
                Arc::clone(acceptance_registry()),
                &ordered,
                rgctl_pipeline::stream::DEFAULT_STREAM_CHANNEL_CAPACITY,
                &mut builder,
                || {},
            )
            .unwrap();
            builder.build_resolution_indexes();
            streaming_extractor
                .populate_pass2(&tails, &mut builder)
                .unwrap();
            let path = directory.path().join(format!("snapshot-{threads}.bin"));
            rgctl_graph::write_columnar_from_spill(builder.finish_spill().unwrap(), &path).unwrap();
            let persisted = read(&path);
            contract(&persisted, &root, extension, WORKER, CONSUMER, "left");
            same_graph(&cold, &persisted);
        }
    }
}

fn discover(root: &Path, extra: &[&str]) {
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_rgctl"))
        .current_dir(root)
        .args(["discover", "."])
        .args(extra)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "discover: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn incremental_default_retarget_removes_old_edge_without_changing_declaration_ids() {
    for extension in ["js", "ts"] {
        let directory = tempfile::tempdir().unwrap();
        for (file, source) in files(extension) {
            std::fs::write(directory.path().join(file), source).unwrap();
        }
        let snapshot = directory.path().join(".rgctl/graph.snapshot.bin");
        discover(directory.path(), &[]);
        let before = read(&snapshot);
        let ids = contract(
            &before,
            directory.path(),
            extension,
            WORKER,
            CONSUMER,
            "left",
        );
        let changed = WORKER.replace("export default left;", "export default right;");
        let worker_file = format!("worker.{extension}");
        std::fs::write(directory.path().join(&worker_file), &changed).unwrap();
        discover(directory.path(), &["--files", &worker_file]);
        let after = read(&snapshot);
        assert_eq!(
            contract(
                &after,
                directory.path(),
                extension,
                &changed,
                CONSUMER,
                "right"
            ),
            ids
        );
        // A fresh discovery of identical files must agree with the actual incremental result.
        std::fs::remove_dir_all(directory.path().join(".rgctl")).unwrap();
        discover(directory.path(), &[]);
        let rebuilt = read(&snapshot);
        contract(
            &rebuilt,
            directory.path(),
            extension,
            &changed,
            CONSUMER,
            "right",
        );
        same_graph(&after, &rebuilt);
    }
}

#[test]
fn default_import_declaration_ids_and_call_topology_survive_line_shifts() {
    for extension in ["js", "ts"] {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path();
        let extractor = Extractor::new(Arc::clone(acceptance_registry()))
            .with_repo_root(root.to_str().unwrap());
        let build = |prefix: &str| {
            let extractions = files(extension)
                .into_iter()
                .map(|(file, source)| {
                    extractor
                        .extract_file_with_source(
                            &root.join(file),
                            format!("{prefix}{source}").into_bytes(),
                        )
                        .unwrap()
                })
                .collect();
            memory(&extractor, extractions)
        };
        let before = build("");
        let ids = contract(&before, root, extension, WORKER, CONSUMER, "left");
        let prefix = "// Unicode trivia: café 😀\n\n";
        let shifted = build(prefix);
        assert_eq!(
            contract(
                &shifted,
                root,
                extension,
                &format!("{prefix}{WORKER}"),
                &format!("{prefix}{CONSUMER}"),
                "left"
            ),
            ids
        );
        let path = root.join("shifted.bin");
        rgctl_graph::write_columnar_from_nodes_edges(
            shifted.nodes.clone(),
            shifted.edges.clone(),
            &path,
        )
        .unwrap();
        same_graph(&shifted, &read(&path));
    }
}
