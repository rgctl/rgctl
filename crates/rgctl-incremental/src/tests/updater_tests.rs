use super::*;
use crate::facts_key_for;
use rgctl_graph::schema::NodeType;
use std::fs;
use tempfile::TempDir;

#[test]
fn resolve_symbol_rejects_ambiguous_bare_names() {
    let a = Node::new(NodeType::Function, "sibling_fn").with_file_path("a.rs");
    let b = Node::new(NodeType::Function, "sibling_fn").with_file_path("b.rs");
    let helper = Node::new(NodeType::Function, "helper").with_file_path("a.rs");
    let index = CompactRelationIndex::from_nodes_for_test(&[a.clone(), b, helper.clone()]);
    assert_eq!(
        index.resolve_symbol("sibling_fn", "a.rs", true, None),
        Some(a.id)
    );
    assert_eq!(index.resolve_symbol("sibling_fn", "c.rs", true, None), None);
    assert_eq!(
        index.resolve_symbol("helper", "missing.rs", true, None),
        Some(helper.id)
    );
}

#[test]
fn relation_rebuild_preserves_kinds_and_rejects_ambiguous_overloads() {
    let field = Node::new(NodeType::Variable, "value").with_file_path("box.js");
    let method = Node::new(NodeType::Function, "value").with_file_path("box.js");
    let index = CompactRelationIndex::from_nodes_for_test(&[field.clone(), method.clone()]);
    assert_eq!(
        index.resolve_symbol("value", "box.js", true, None),
        Some(method.id)
    );
    assert_eq!(index.resolve_symbol("value", "box.js", false, None), None);

    let overload = method.clone().with_identity_discriminator("(int)");
    let overloaded_index =
        CompactRelationIndex::from_nodes_for_test(&[field, method, overload.clone()]);
    assert_eq!(
        overloaded_index.resolve_symbol("value", "box.js", true, None),
        None
    );
    assert_eq!(
        overloaded_index.resolve_symbol("value", "box.js", true, Some("(int)")),
        Some(overload.id)
    );
}

#[test]
fn global_bucket_caps_thousands_of_duplicate_names_to_single_ambiguous_slot() {
    let mut nodes: Vec<Node> = (0..1_000)
        .map(|i| Node::new(NodeType::Function, "new").with_file_path(format!("f{i}.rs")))
        .collect();
    let distinct_overload = Node::new(NodeType::Function, "new")
        .with_file_path("overloaded.java")
        .with_identity_discriminator("(int)");
    let overload_id = distinct_overload.id;
    nodes.push(distinct_overload);

    let index = CompactRelationIndex::from_nodes_for_test(&nodes);
    let bucket = index.global.get("new").expect("new bucket");
    assert_eq!(
        bucket.len(),
        2,
        "1000 non-overloaded `new` callables + 1 `(int)` overload must compress to 2 slots"
    );
    assert_eq!(index.resolve_symbol("new", "caller.rs", true, None), None);
    assert_eq!(
        index.resolve_symbol("new", "caller.rs", true, Some("(int)")),
        Some(overload_id)
    );
}

#[test]
fn test_incremental_update() {
    let temp = TempDir::new().unwrap();
    let root = temp.path();
    let main = root.join("src/main.rs");
    fs::create_dir_all(main.parent().unwrap()).unwrap();
    fs::write(&main, "fn main() {}\n").unwrap();

    let pipeline = ProcessingPipeline::new(Arc::new(rgctl_languages::default_registry()));
    let (mut graph, _) = pipeline.process_repository(root).unwrap();
    let initial_count = graph.node_count();

    let mut tracker = FileTracker::new(root);
    let files = vec![main.clone()];
    tracker.index_files(&files, &graph).unwrap();
    tracker.save().unwrap();
    graph.save_to_repo(root).unwrap();
    graph.save_snapshot(root).unwrap();

    fs::write(&main, "fn main() { helper(); }\nfn helper() {}\n").unwrap();

    let updater = IncrementalUpdater::new(Arc::new(rgctl_languages::default_registry()));
    let result = updater.update(&mut graph, root).unwrap();

    assert!(result.files_changed >= 1 || result.nodes_added > 0);
    let delta = (graph.node_count() as i32 - initial_count as i32).unsigned_abs();
    assert!(delta < 10, "node count delta too large: {delta}");
}

#[test]
fn test_force_rebuild() {
    let temp = TempDir::new().unwrap();
    let root = temp.path();
    fs::write(root.join("lib.rs"), "fn alpha() {}\n").unwrap();

    let registry = Arc::new(rgctl_languages::default_registry());
    let pipeline = ProcessingPipeline::new(Arc::clone(&registry));
    let (mut graph, _) = pipeline.process_repository(root).unwrap();

    fs::write(root.join("lib.rs"), "fn beta() {}\n").unwrap();

    let updater = IncrementalUpdater::with_options(
        registry,
        UpdateOptions {
            force: true,
            show_progress: false,
            ..Default::default()
        },
    );
    let result = updater.update(&mut graph, root).unwrap();
    assert!(result.nodes_added > 0);

    let functions = graph.find_by_type(NodeType::Function).unwrap();
    assert!(functions.iter().any(|n| n.name == "beta"));
}

#[test]
fn callee_rename_cascades_to_caller_file() {
    let temp = TempDir::new().unwrap();
    let root = temp.path();
    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(
        root.join("src/main.rs"),
        "mod auth;\nfn main() { auth::login(); }\n",
    )
    .unwrap();
    fs::write(root.join("src/auth.rs"), "pub fn login() {}\n").unwrap();

    let registry = Arc::new(rgctl_languages::default_registry());
    let pipeline = ProcessingPipeline::new(Arc::clone(&registry));
    let (mut graph, _) = pipeline.process_repository(root).unwrap();

    let mut tracker = FileTracker::new(root);
    tracker
        .index_files(
            &[root.join("src/main.rs"), root.join("src/auth.rs")],
            &graph,
        )
        .unwrap();
    tracker.save().unwrap();
    graph.save_to_repo(root).unwrap();
    graph.save_snapshot(root).unwrap();

    fs::write(root.join("src/auth.rs"), "pub fn authenticate() {}\n").unwrap();
    fs::write(
        root.join("src/main.rs"),
        "mod auth;\nfn main() { auth::authenticate(); }\n",
    )
    .unwrap();

    let updater = IncrementalUpdater::with_options(
        registry,
        UpdateOptions {
            cascade_depth: 1,
            show_progress: false,
            ..Default::default()
        },
    );
    updater
        .update_files(&mut graph, root, &["src/auth.rs".into()])
        .unwrap();

    let functions = graph.find_by_type(NodeType::Function).unwrap();
    assert!(
        !functions.iter().any(|n| &*n.name == "login"),
        "renamed callee `login` must be dropped from src/auth.rs"
    );
    assert!(
        functions.iter().any(|n| &*n.name == "main"),
        "expected main after cascade; got {:?}",
        functions
            .iter()
            .map(|n| (&*n.name, n.file_path.clone()))
            .collect::<Vec<_>>()
    );
    let authenticate_id = functions
        .iter()
        .find(|n| &*n.name == "authenticate")
        .map(|n| n.id)
        .expect("authenticate");

    let main_id = functions
        .iter()
        .find(|n| &*n.name == "main")
        .map(|n| n.id)
        .expect("main");

    assert!(
        graph
            .backend()
            .has_edge(main_id, authenticate_id, EdgeType::Calls),
        "cascade should re-extract main.rs and rebuild main→authenticate"
    );
}

#[test]
fn facts_cache_warm_hit_skips_reparse() {
    let temp = TempDir::new().unwrap();
    let root = temp.path();
    fs::create_dir_all(root.join("src")).unwrap();
    let path = root.join("src/lib.rs");
    fs::write(&path, "pub fn alpha() {}\n").unwrap();
    let source = fs::read(&path).unwrap();

    let registry = Arc::new(rgctl_languages::default_registry());
    let facts = Arc::new(FactsCache::new());
    let extractor = Extractor::new(Arc::clone(&registry)).with_facts_cache(Arc::clone(&facts));

    let first = extractor
        .extract_file_with_source(&path, source.clone())
        .unwrap();
    assert_eq!(facts.miss_count(), 1);
    assert_eq!(facts.hit_count(), 0);
    assert!(!first.symbols.is_empty());

    facts.save(root).unwrap();
    assert!(FactsCache::path_for(root).is_file());

    let reloaded = Arc::new(FactsCache::load(root));
    let extractor2 = Extractor::new(Arc::clone(&registry)).with_facts_cache(Arc::clone(&reloaded));
    let second = extractor2.extract_file_with_source(&path, source).unwrap();
    assert_eq!(reloaded.hit_count(), 1);
    assert_eq!(reloaded.miss_count(), 0);
    assert_eq!(first.symbols.len(), second.symbols.len());
    assert_eq!(first.symbols[0].name, second.symbols[0].name);

    let plugin = registry.get_plugin_for_file(&path).unwrap();
    let key = facts_key_for(plugin.as_ref(), fs::read(&path).unwrap().as_slice());
    assert!(reloaded.get(&key).is_some());
}

#[test]
fn compact_leaves_prior_snapshot_when_tmp_orphan() {
    let temp = TempDir::new().unwrap();
    let root = temp.path();
    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(root.join("src/main.rs"), "fn main() {}\n").unwrap();

    let registry = Arc::new(rgctl_languages::default_registry());
    let pipeline = ProcessingPipeline::new(Arc::clone(&registry));
    let (graph, _) = pipeline.process_repository(root).unwrap();
    let mut tracker = FileTracker::new(root);
    tracker
        .index_files(&[root.join("src/main.rs")], &graph)
        .unwrap();
    tracker.save().unwrap();
    graph.save_to_repo(root).unwrap();
    graph.save_snapshot(root).unwrap();

    let snapshot = MmappedGraphSnapshot::default_path(root);
    let before = fs::read(&snapshot).unwrap();
    let nodes_before = graph.node_count();

    // Simulate crash mid-compact: orphan .tmp without replacing the live snapshot.
    let tmp = snapshot.with_extension("bin.tmp");
    fs::write(&tmp, b"truncated-compact").unwrap();
    assert_eq!(fs::read(&snapshot).unwrap(), before);
    assert_eq!(
        CodeGraph::open_snapshot(&snapshot).unwrap().node_count(),
        nodes_before,
        "live snapshot must remain readable after orphan tmp"
    );
    let _ = fs::remove_file(&tmp);
}

#[test]
fn single_file_edit_cleans_stale_call_edge() {
    let temp = TempDir::new().unwrap();
    let root = temp.path();
    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(
        root.join("src/main.rs"),
        "mod util;\nfn main() { util::old_helper(); }\n",
    )
    .unwrap();
    fs::write(root.join("src/util.rs"), "pub fn old_helper() {}\n").unwrap();

    let registry = Arc::new(rgctl_languages::default_registry());
    let pipeline = ProcessingPipeline::new(Arc::clone(&registry));
    let (mut graph, _) = pipeline.process_repository(root).unwrap();
    let mut tracker = FileTracker::new(root);
    tracker
        .index_files(
            &[root.join("src/main.rs"), root.join("src/util.rs")],
            &graph,
        )
        .unwrap();
    tracker.save().unwrap();
    graph.save_to_repo(root).unwrap();
    graph.save_snapshot(root).unwrap();

    let functions_before = graph.find_by_type(NodeType::Function).unwrap();
    let old_id = functions_before
        .iter()
        .find(|n| &*n.name == "old_helper")
        .map(|n| n.id)
        .expect("old_helper before edit");
    let main_id = functions_before
        .iter()
        .find(|n| &*n.name == "main")
        .map(|n| n.id)
        .expect("main");
    assert!(
        graph.backend().has_edge(main_id, old_id, EdgeType::Calls),
        "precondition: main→old_helper"
    );

    fs::write(root.join("src/util.rs"), "pub fn new_helper() {}\n").unwrap();
    fs::write(
        root.join("src/main.rs"),
        "mod util;\nfn main() { util::new_helper(); }\n",
    )
    .unwrap();

    let updater = IncrementalUpdater::with_options(
        Arc::clone(&registry),
        UpdateOptions {
            cascade_depth: 1,
            show_progress: false,
            ..Default::default()
        },
    );
    updater
        .update_files(
            &mut graph,
            root,
            &["src/util.rs".into(), "src/main.rs".into()],
        )
        .unwrap();

    let functions = graph.find_by_type(NodeType::Function).unwrap();
    assert!(
        functions.iter().any(|n| &*n.name == "new_helper"),
        "expected new_helper"
    );
    assert!(
        !functions.iter().any(|n| &*n.name == "old_helper"),
        "old_helper must be dropped on compact"
    );
    let main_id = functions.iter().find(|n| &*n.name == "main").unwrap().id;
    let new_id = functions
        .iter()
        .find(|n| &*n.name == "new_helper")
        .unwrap()
        .id;
    assert!(
        graph.backend().has_edge(main_id, new_id, EdgeType::Calls),
        "main→new_helper call edge required after edit"
    );
    assert!(
        !graph.backend().has_edge(main_id, old_id, EdgeType::Calls),
        "stale main→old_helper edge must be cleaned up"
    );
}

#[test]
fn compact_update_invalidates_digest_sidecars() {
    let temp = TempDir::new().unwrap();
    let root = temp.path();
    let main = root.join("src/main.rs");
    fs::create_dir_all(main.parent().unwrap()).unwrap();
    fs::write(&main, "fn main() {}\n").unwrap();

    let registry = Arc::new(rgctl_languages::default_registry());
    let pipeline = ProcessingPipeline::new(Arc::clone(&registry));
    let (mut graph, _) = pipeline.process_repository(root).unwrap();

    let mut tracker = FileTracker::new(root);
    tracker.index_files(&[main.clone()], &graph).unwrap();
    tracker.save().unwrap();
    graph.save_to_repo(root).unwrap();
    graph.save_snapshot(root).unwrap();

    let blast = BlastEngineSnapshot::default_path(root);
    let macro_idx = MacroCallIndex::default_path(root);
    let analysis = root.join(".rgctl").join("analysis_results.bin");
    fs::create_dir_all(blast.parent().unwrap()).unwrap();
    fs::write(&blast, b"stale").unwrap();
    fs::write(&macro_idx, b"stale").unwrap();
    fs::write(&analysis, b"stale").unwrap();

    fs::write(&main, "fn main() { helper(); }\nfn helper() {}\n").unwrap();
    let updater = IncrementalUpdater::new(registry);
    updater.update(&mut graph, root).unwrap();

    assert!(
        !blast.exists(),
        "blast sidecar should be removed after compact"
    );
    assert!(
        !macro_idx.exists(),
        "macro index should be removed after compact"
    );
    assert!(
        !analysis.exists(),
        "analysis_results should be removed after compact"
    );
}

impl CompactRelationIndex {
    fn from_nodes_for_test(nodes: &[Node]) -> Self {
        let mut tokens = FxHashSet::default();
        for n in nodes {
            tokens.insert(n.name.as_str());
            if let Some(qn) = n.qualified_name.as_deref() {
                tokens.insert(qn);
            }
        }
        let req = TailResolutionRequirements {
            tokens,
            has_empty_method_probe: true,
            need_inheritance: true,
            need_member_methods: true,
            need_param_identity: true,
        };
        let mut builder = CompactRelationIndexBuilder::new(Path::new(""), None, &req);
        for n in nodes {
            builder.observe_node(n, true);
        }
        builder.finish()
    }
}
