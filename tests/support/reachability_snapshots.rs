//! Finite checks of the graph lemmas. The expected relations come from the
//! test inputs, independently of the edge projection and traversal under test.
use super::{Assessment, View, configured_pipeline};
use rgctl_graph::schema::{Edge, EdgeType, Node, NodeType};
use rgctl_graph::{
    DeltaSegment, SNAPSHOT_FILE, compact_snapshot_file, edge_type_from_u8,
    write_columnar_from_nodes_edges,
};
use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use tempfile::TempDir;

fn body(name: &str, file: &str) -> Node {
    Node::new(NodeType::Function, name).with_file_path(file)
}

fn edge(from: &Node, to: &Node, kind: EdgeType) -> Edge {
    Edge::new(from.id, to.id, kind)
}

fn save(path: &Path, nodes: &[Node], edges: Vec<Edge>) -> View {
    write_columnar_from_nodes_edges(nodes.to_vec(), edges, path).unwrap();
    View::load(path)
}

fn id(view: &View, name: &str) -> String {
    view.endpoint(name, true)
        .unwrap_or_else(|| panic!("missing or ambiguous body {name}"))
        .to_string()
}

// Three labeled bodies give nine possible directed steps, including self-calls.
fn bit(from: usize, to: usize) -> u16 {
    1 << (3 * from + to)
}

fn closure(mut steps: u16) -> u16 {
    for node in 0..3 {
        steps |= bit(node, node);
    }
    for via in 0..3 {
        for from in 0..3 {
            for to in 0..3 {
                if steps & bit(from, via) != 0 && steps & bit(via, to) != 0 {
                    steps |= bit(from, to);
                }
            }
        }
    }
    steps
}

#[test]
fn every_three_body_snapshot_and_starting_set_satisfies_the_graph_implication() {
    let tmp = TempDir::new().unwrap();
    let path = tmp.path().join(SNAPSHOT_FILE);
    let nodes = [
        body("X", "app"),
        body("helper", "app"),
        body("Y", "dependency"),
    ];
    let ids = nodes.each_ref().map(|node| node.id.to_string());
    let closures: Vec<_> = (0..512).map(closure).collect();
    for candidates in 0u16..512 {
        let mut edges = Vec::new();
        for from in 0..3 {
            for to in 0..3 {
                if candidates & bit(from, to) != 0 {
                    edges.push(edge(&nodes[from], &nodes[to], EdgeType::Calls));
                }
            }
        }
        let view = save(&path, &nodes, edges);
        let mut stored_paths = 0;
        for root_mask in 0..8 {
            let roots: Vec<_> = (0..3).filter(|root| root_mask & (1 << root) != 0).collect();
            let root_ids: Vec<_> = roots.iter().map(|&root| ids[root].as_str()).collect();
            for (target, target_id) in ids.iter().enumerate() {
                let reached = roots
                    .iter()
                    .any(|&root| closures[candidates as usize] & bit(root, target) != 0);
                let answer = view.candidates.assess_roots(&root_ids, target_id, true);
                assert_eq!(
                    answer,
                    if reached {
                        Assessment::Candidate
                    } else {
                        Assessment::ExcludedUnderPremises
                    },
                    "graph={candidates} roots={root_mask} target={target}"
                );
                if answer == Assessment::Candidate && roots.len() == 1 {
                    stored_paths |= bit(roots[0], target);
                }
            }
        }
        // Test T1 for every concrete step relation whose individual steps have
        // candidate paths (L1), including paths represented by multiple steps.
        for (steps, &runtime_paths) in closures.iter().enumerate() {
            if steps as u16 & !stored_paths == 0 {
                assert_eq!(
                    runtime_paths & !stored_paths,
                    0,
                    "L2/T1 graph={candidates} steps={steps}"
                );
            }
        }
    }
}

#[test]
fn persisted_edge_kinds_have_only_the_declared_directions() {
    let tmp = TempDir::new().unwrap();
    let path = tmp.path().join(SNAPSHOT_FILE);
    for kind in (0..=u8::MAX).filter_map(|code| edge_type_from_u8(code).ok()) {
        let nodes = match kind {
            EdgeType::Implements | EdgeType::Extends | EdgeType::Permits => [
                Node::new(NodeType::Struct, "source"),
                Node::new(NodeType::Interface, "target"),
            ],
            _ => [body("source", "app"), body("target", "dependency")],
        };
        let view = save(&path, &nodes, vec![edge(&nodes[0], &nodes[1], kind)]);
        let [source, target] = nodes.each_ref().map(|node| node.id.to_string());
        let expected = match kind {
            EdgeType::Calls => BTreeSet::from([(source, target)]),
            EdgeType::Overrides => BTreeSet::from([(target, source)]),
            _ => BTreeSet::new(),
        };
        assert_eq!(view.candidates.edges, expected, "{kind:?}");
    }
}

#[test]
fn compaction_and_build_union_preserve_each_admitted_path() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path();
    let nodes = [
        body("X", "app"),
        body("contract", "common"),
        body("Y", "dep"),
    ];
    // Build A: X calls a contract. Build B: its implementation Y overrides it.
    // Both builds contain all three identities. Only their union can join X to Y.
    let a_edge = edge(&nodes[0], &nodes[1], EdgeType::Calls);
    let b_edge = edge(&nodes[2], &nodes[1], EdgeType::Overrides);
    let a = save(&root.join("a"), &nodes, vec![a_edge]);
    let b = save(&root.join("b"), &nodes, vec![b_edge.clone()]);
    let delta = DeltaSegment {
        new_edges: vec![b_edge],
        ..Default::default()
    };
    compact_snapshot_file(&root.join("a"), delta, &root.join("union"), root).unwrap();
    let union = View::load(&root.join("union"));
    for node in &nodes {
        let source = node.id.to_string();
        let result = union.candidates.reachable(&source);
        for build in [&a, &b] {
            assert!(build.candidates.reachable(&source).is_subset(&result));
        }
    }
    let [x, _, y] = nodes.each_ref().map(|node| node.id.to_string());
    assert!(!a.candidates.reachable(&x).contains(&y));
    assert!(!b.candidates.reachable(&x).contains(&y));
    assert!(union.candidates.reachable(&x).contains(&y));

    // Edit the caller in a new revision. Compare the compacted graph with an
    // independent full snapshot of the expected revision, including isolation.
    let changed = body("X2", "app");
    let mut edit = DeltaSegment::new();
    edit.invalidate_file("app");
    edit.new_nodes.push(changed.clone());
    edit.new_edges
        .push(edge(&changed, &nodes[2], EdgeType::Calls));
    compact_snapshot_file(&root.join("union"), edit, &root.join("edited"), root).unwrap();
    let edited = View::load(&root.join("edited"));
    let fresh = save(
        &root.join("fresh"),
        &[changed.clone(), nodes[1].clone(), nodes[2].clone()],
        vec![
            edge(&changed, &nodes[2], EdgeType::Calls),
            edge(&nodes[2], &nodes[1], EdgeType::Overrides),
        ],
    );
    assert_eq!(edited.candidates.nodes, fresh.candidates.nodes);
    assert_eq!(edited.candidates.edges, fresh.candidates.edges);
    assert_eq!(edited.candidates.assess(&x, &y, true), Assessment::Unknown);
}

fn snapshot_path(root: &Path) -> PathBuf {
    let dir = root.join(".rgctl");
    fs::create_dir_all(&dir).unwrap();
    dir.join(SNAPSHOT_FILE)
}

#[test]
fn merge_preserves_paths_after_body_identity_remapping() {
    let tmp = TempDir::new().unwrap();
    let mut repos = Vec::new();
    for (repo, entry) in [("app", "Start"), ("dep", "Run")] {
        let root = tmp.path().join(repo);
        let nodes = [
            body(entry, "src.go"),
            body("method", "src.go"),
            body("target", "src.go"),
        ];
        save(
            &snapshot_path(&root),
            &nodes,
            vec![
                edge(&nodes[0], &nodes[1], EdgeType::Calls),
                edge(&nodes[2], &nodes[1], EdgeType::Overrides),
            ],
        );
        repos.push(root);
    }
    let merged = tmp.path().join("merged");
    rgctl_extraction::merge::merge_repositories(&repos, &merged).unwrap();
    let view = View::load(&snapshot_path(&merged));
    assert!(
        view.endpoint("target", true).is_none(),
        "two distinct target bodies"
    );
    for (repo, entry) in [("app", "Start"), ("dep", "Run")] {
        let scoped = |name: &str| {
            let matching: Vec<_> = view
                .nodes
                .values()
                .filter(|node| {
                    node.name.as_str() == name
                        && node.file_path.as_deref() == Some(&format!("{repo}/src.go"))
                })
                .collect();
            assert_eq!(matching.len(), 1);
            matching[0].id.to_string()
        };
        let root = scoped(entry);
        let reached = view.candidates.reachable(&root);
        for required in [scoped("method"), scoped("target")] {
            assert!(
                reached.contains(&required),
                "merged {repo}/{entry} loses path to {required}; reachable IDs {reached:?}"
            );
        }
    }
}

#[test]
fn merge_keeps_colliding_parked_callers_and_nested_source_paths_distinct() {
    use rgctl_extraction::parked_relations::{
        PARKED_RELATIONS_FILE, ParkedRelationRecord, save_parked_relations,
    };
    use rgctl_plugin_api::RelationType;
    let tmp = TempDir::new().unwrap();
    let mut inputs = Vec::new();
    // Same basename and stable IDs across the inputs. Each parked call must
    // resolve to an export of the other repository from the correct caller.
    for (parent, export, remote) in [("a", "A", "B"), ("b", "B", "A")] {
        let root = tmp.path().join(parent).join("lib");
        let path = snapshot_path(&root);
        let caller = body("Entry", "src.go");
        let nested = body("Entry", "lib/src.go");
        let target = body(export, "exports.go");
        let route = Node::new(NodeType::Module, "route")
            .with_file_path("routes.go")
            .with_qualified_name("route::GET /item");
        let stub =
            body("pending", "<external>").with_property("is_external_stub".into(), "true".into());
        let call = ParkedRelationRecord {
            binding: rgctl_plugin_api::DeferredBinding::Hints,
            from_node_id: caller.id,
            from_qualified_name: "Entry".into(),
            from_file: "src.go".into(),
            to_name: remote.into(),
            to_qualified_hint: Some(remote.into()),
            to_type_hint: None,
            import_module_hint: None,
            relation_type: RelationType::Calls,
            call_site_line: 1,
            stub_node_id: Some(stub.id),
        };
        let edges = vec![
            edge(&caller, &stub, EdgeType::Calls),
            edge(&nested, &target, EdgeType::Calls),
            edge(&nested, &route, EdgeType::ExposesRoute),
        ];
        save(&path, &[caller, nested, target, route, stub], edges);
        save_parked_relations(&root.join(".rgctl").join(PARKED_RELATIONS_FILE), &[call]).unwrap();
        inputs.push(root);
    }
    let out = tmp.path().join("merged");
    let report = rgctl_extraction::merge::merge_repositories(&inputs, &out).unwrap();
    assert_eq!(report.stubs_rewired, 2);
    let view = View::load(&snapshot_path(&out));
    let routes: Vec<_> = view
        .nodes
        .values()
        .filter(|n| n.qualified_name.as_deref() == Some("route::GET /item"))
        .collect();
    assert_eq!(routes.len(), 1);
    for (ns, local, remote) in [("lib", "A", "B"), ("lib-2", "B", "A")] {
        for (file, callee) in [("src.go", remote), ("lib/src.go", local)] {
            let expected_path = format!("{ns}/{file}");
            let caller = view
                .nodes
                .values()
                .find(|n| {
                    n.file_path.as_deref() == Some(&expected_path) && n.name.as_str() == "Entry"
                })
                .unwrap();
            let targets = view.candidates.reachable(&caller.id.to_string());
            assert_eq!(
                targets,
                BTreeSet::from([caller.id.to_string(), id(&view, callee)])
            );
            if file == "lib/src.go" {
                assert!(
                    view.edges
                        .contains(&(caller.id, routes[0].id, EdgeType::ExposesRoute))
                );
            }
        }
    }
}

#[test]
fn application_roots_and_dependency_targets_in_extracted_snapshots() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path();
    fs::create_dir(root.join("dep")).unwrap();
    fs::write(root.join("go.mod"), "module example.org/p\n\ngo 1.22\n").unwrap();
    let app = root.join("main.go");
    let dep = root.join("dep/dep.go");
    fs::write(&app, "package main\nimport \"example.org/p/dep\"\nfunc main() { dep.Used() }\nfunc Helper() { dep.Optional() }\nfunc ViaHelper() { Helper() }\n").unwrap();
    fs::write(
        &dep,
        "package dep\nfunc Used() {}\nfunc Optional() {}\nfunc Isolated() {}\n",
    )
    .unwrap();
    let snap = snapshot_path(root);
    let pipeline = configured_pipeline(1, false);
    let (stats, _) = pipeline
        .process_files_to_snapshot(root, std::slice::from_ref(&app), &snap, None)
        .unwrap();
    assert_eq!((stats.files_processed, stats.files_failed), (1, 0));
    let partial = View::load(&snap);
    for name in ["Used", "Optional", "Isolated"] {
        assert!(
            partial.endpoint(name, true).is_none(),
            "out-of-inventory dependency {name}"
        );
    }

    let (stats, _) = pipeline
        .process_files_to_snapshot(root, &[app.clone(), dep.clone()], &snap, None)
        .unwrap();
    assert_eq!((stats.files_processed, stats.files_failed), (2, 0));
    let view = View::load(&snap);
    let names = [
        "main",
        "Helper",
        "ViaHelper",
        "Used",
        "Optional",
        "Isolated",
    ];
    let ids = names.map(|name| id(&view, name));
    // Every source body and every call in these two small files is accounted for.
    // Name the three direct obligations before evaluating any exclusions.
    for (from, to) in [(0, 3), (1, 4), (2, 1)] {
        assert!(
            view.candidates.reachable(&ids[from]).contains(&ids[to]),
            "missing {} -> {}",
            names[from],
            names[to]
        );
    }
    // For each selection of application roots compare all dependency targets
    // against the independent call inventory. Extra candidate paths are allowed.
    for mask in 0..8 {
        let roots: Vec<_> = (0..3)
            .filter(|r| mask & (1 << r) != 0)
            .map(|r| ids[r].as_str())
            .collect();
        for (target, required) in [(3, mask & 1 != 0), (4, mask & 6 != 0), (5, false)] {
            let answer = view.candidates.assess_roots(&roots, &ids[target], true);
            if required {
                assert_eq!(
                    answer,
                    Assessment::Candidate,
                    "root mask {mask}, target {}",
                    names[target]
                );
            } else {
                assert_ne!(answer, Assessment::Unknown);
            }
        }
    }
    assert_eq!(
        view.candidates
            .assess_roots(&[&ids[0], "missing-root"], &ids[5], true),
        Assessment::Unknown
    );
    assert_eq!(
        view.candidates
            .assess_roots(&["missing-root", &ids[2]], &ids[4], false),
        Assessment::Candidate
    );
}

#[test]
fn source_edit_spill_cache_reload_and_failed_inventory() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path();
    let src = root.join("source.go");
    let snap = snapshot_path(root);
    let pipeline = configured_pipeline(2, true);
    for target in ["First", "Second"] {
        let source = format!(
            "package fixture\nfunc Invoke() {{ {target}() }}\nfunc First() {{}}\nfunc Second() {{}}\n"
        );
        fs::write(&src, &source).unwrap();
        let expected_hash = blake3::hash(source.as_bytes()).to_hex().to_string();
        let (stats, digest) = pipeline
            .process_files_to_snapshot(root, std::slice::from_ref(&src), &snap, None)
            .unwrap();
        assert_eq!((stats.files_processed, stats.files_failed), (1, 0));
        assert_eq!(
            stats.file_hashes.get(src.to_str().unwrap()),
            Some(&expected_hash)
        );
        assert!(!rgctl_extraction::FactsCache::load(root).is_empty());
        let built = View::load(&snap);
        let caller = id(&built, "Invoke");
        let callee = id(&built, target);
        assert_eq!(
            built.candidates.assess(&caller, &callee, false),
            Assessment::Candidate
        );

        let (_, warm_digest) = pipeline
            .process_files_to_snapshot(root, std::slice::from_ref(&src), &snap, None)
            .unwrap();
        assert_eq!(digest, warm_digest);
        let warm = View::load(&snap);
        let (memory, stats) = configured_pipeline(1, false)
            .process_repository(root)
            .unwrap();
        assert_eq!((stats.files_processed, stats.files_failed), (1, 0));
        let independently_built = save(
            &root.join("memory.bin"),
            &memory.backend().all_nodes().unwrap(),
            memory.backend().all_edges().unwrap(),
        );
        assert_eq!(warm.candidates.nodes, independently_built.candidates.nodes);
        assert_eq!(warm.candidates.edges, independently_built.candidates.edges);
    }
    let (stats, _) = pipeline
        .process_files_to_snapshot(root, &[src, root.join("missing.go")], &snap, None)
        .unwrap();
    assert_eq!(
        (
            stats.files_discovered,
            stats.files_processed,
            stats.files_failed
        ),
        (2, 1, 1)
    );
    let partial = View::load(&snap);
    // Failure leaves S1 open, even for two bodies present in the snapshot.
    assert_eq!(
        partial
            .candidates
            .assess(&id(&partial, "First"), &id(&partial, "Second"), false),
        Assessment::Unknown
    );
}

#[test]
fn distinct_activations_of_one_body_can_create_a_candidate_only_chain() {
    let tmp = TempDir::new().unwrap();
    let nodes = [body("X", "app"), body("shared", "app"), body("Y", "dep")];
    // Concrete occurrences 1 and 2 have the same source body. The first is
    // invoked by X; only the second invokes Y. There is no occurrence path 0→3.
    let occurrences = [0, 1, 1, 2];
    let invocations = [(0, 1), (2, 3)];
    let mut edges = Vec::new();
    for (from, to) in invocations {
        edges.push(edge(
            &nodes[occurrences[from]],
            &nodes[occurrences[to]],
            EdgeType::Calls,
        ));
    }
    let view = save(&tmp.path().join(SNAPSHOT_FILE), &nodes, edges);
    for start in 0..4 {
        let mut actual = BTreeSet::from([start]);
        for (caller, callee) in invocations {
            if actual.contains(&caller) {
                actual.insert(callee);
            }
        }
        let graph_targets = view
            .candidates
            .reachable(&nodes[occurrences[start]].id.to_string());
        for reached in &actual {
            assert!(graph_targets.contains(&nodes[occurrences[*reached]].id.to_string()));
        }
        if start == 0 {
            assert!(!actual.contains(&3));
            assert!(graph_targets.contains(&nodes[2].id.to_string()));
        }
    }
}

#[test]
fn interface_paths_reload_with_unobserved_conformers() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path();
    let src = root.join("main.go");
    let fixture = super::copy_fixture("interface");
    fs::copy(fixture.path().join("main.go"), &src).unwrap();
    let snap = snapshot_path(root);
    configured_pipeline(1, false)
        .process_files_to_snapshot(root, &[src], &snap, None)
        .unwrap();
    let view = View::load(&snap);
    let entry = id(&view, "Invoke");
    let contract = id(&view, "Store.Save");
    assert!(
        view.candidates
            .edges
            .contains(&(entry.clone(), contract.clone()))
    );
    for implementer in ["SQLStore", "MemoryStore", "UnusedStore"] {
        let target = id(&view, &format!("{implementer}.Save"));
        assert!(view.implements(implementer, "Store"));
        assert!(
            view.candidates
                .edges
                .contains(&(contract.clone(), target.clone()))
        );
        assert_eq!(
            view.candidates.assess(&entry, &target, false),
            Assessment::Candidate
        );
    }
}

#[test]
fn incremental_update_preserves_paths_and_agrees_with_clean_extract() {
    use rgctl_incremental::{FileTracker, IncrementalUpdater};

    let tmp = TempDir::new().unwrap();
    let root = tmp.path();
    let app = root.join("app.go");
    let dep = root.join("dep.go");
    fs::write(&app, "package example\nfunc Entry() { Dispatcher() }\n").unwrap();
    fs::write(
        &dep,
        "package example\nfunc Dispatcher() { Old() }\nfunc Old() {}\n",
    )
    .unwrap();
    let snap = snapshot_path(root);
    let files = [app, dep.clone()];
    let pipeline = configured_pipeline(1, false);
    let (stats, _) = pipeline
        .process_files_to_snapshot(root, &files, &snap, None)
        .unwrap();
    let mut tracker = FileTracker::new(root);
    tracker
        .index_files_with_mapping(&files, stats.node_path_mapping, Some(&stats.file_hashes))
        .unwrap();
    tracker.save().unwrap();
    let base = View::load(&snap);
    assert!(
        base.candidates
            .reachable(&id(&base, "Entry"))
            .contains(&id(&base, "Old"))
    );
    fs::write(
        &dep,
        "package example\nfunc Dispatcher() { New() }\nfunc New() {}\n",
    )
    .unwrap();
    let mut registry = rgctl_registry::LanguageRegistry::new();
    rgctl_lang_go::register(&mut registry);
    let updater = IncrementalUpdater::new(std::sync::Arc::new(registry));
    let result = updater
        .update_repo_files(root, &["dep.go".to_owned()])
        .unwrap();
    assert!(result.files_affected() > 0);
    let updated = View::load(&snap);
    let fresh = root.join("fresh.snapshot");
    pipeline
        .process_files_to_snapshot(root, &files, &fresh, None)
        .unwrap();
    let fresh = View::load(&fresh);
    for view in [&updated, &fresh] {
        assert!(view.endpoint("Old", true).is_none());
        let from = id(view, "Entry");
        let target = id(view, "New");
        assert!(
            view.candidates.reachable(&from).contains(&target),
            "updated caller must reach new implementation"
        );
    }
    assert_eq!(updated.candidates.edges, fresh.candidates.edges);
}

#[test]
fn incremental_imported_call_preserves_module_binding() {
    use rgctl_incremental::{ChangeSet, FileTracker, IncrementalUpdater};

    let tmp = TempDir::new().unwrap();
    let root = tmp.path();
    let app = root.join("app.go");
    let dep = root.join("dep/dep.go");
    fs::create_dir(root.join("dep")).unwrap();
    fs::write(
        root.join("go.mod"),
        "module example.org/update\n\ngo 1.22\n",
    )
    .unwrap();
    let app_source = |target: &str| {
        format!(
            "package app\nimport lib \"example.org/update/dep\"\nfunc Entry() {{ lib.{target}() }}\n"
        )
    };
    fs::write(&app, app_source("Old")).unwrap();
    fs::write(&dep, "package lib\nfunc Old() {}\nfunc New() {}\n").unwrap();
    let snap = snapshot_path(root);
    let files = [app.clone(), dep.clone()];
    let pipeline = configured_pipeline(1, false);
    let (stats, _) = pipeline
        .process_files_to_snapshot(root, &files, &snap, None)
        .unwrap();
    let mut tracker = FileTracker::new(root);
    tracker
        .index_files_with_mapping(&files, stats.node_path_mapping, Some(&stats.file_hashes))
        .unwrap();
    tracker.save().unwrap();
    let base = View::load(&snap);
    assert!(
        base.candidates
            .reachable(&id(&base, "Entry"))
            .contains(&id(&base, "Old"))
    );
    fs::write(&app, app_source("New")).unwrap();
    let mut registry = rgctl_registry::LanguageRegistry::new();
    rgctl_lang_go::register(&mut registry);
    let updater = IncrementalUpdater::new(std::sync::Arc::new(registry));
    let scratch = TempDir::new().unwrap();
    let other_root = scratch.path().join("checkout");
    fs::create_dir_all(other_root.join("dep")).unwrap();
    for relative in ["go.mod", "app.go", "dep/dep.go"] {
        fs::copy(root.join(relative), other_root.join(relative)).unwrap();
    }
    let synthesized_roots = [root, other_root.as_path()].map(|source_root| {
        let work_root = TempDir::new_in(scratch.path()).unwrap();
        let synthesized = work_root.path().join("synthesized.bin");
        updater
            .apply_change_set_to_snapshot(
                &snap,
                &synthesized,
                work_root.path(),
                source_root,
                ChangeSet {
                    changed: vec!["app.go".into()],
                    ..Default::default()
                },
            )
            .unwrap();
        View::load(&synthesized)
    });
    let result = updater
        .update_repo_files(root, &["app.go".to_owned()])
        .unwrap();
    assert!(result.files_affected() > 0);
    let updated = View::load(&snap);
    let fresh = root.join("fresh.snapshot");
    pipeline
        .process_files_to_snapshot(root, &files, &fresh, None)
        .unwrap();
    let fresh = View::load(&fresh);
    let outside = snapshot_path(scratch.path());
    pipeline
        .process_files_to_snapshot(root, &files, &outside, Some(scratch.path()))
        .unwrap();
    let alternate_store = View::load(&outside);
    for view in [&updated, &alternate_store, &fresh]
        .into_iter()
        .chain(synthesized_roots.iter())
    {
        let from = id(view, "Entry");
        let target = id(view, "New");
        assert!(
            view.candidates.reachable(&from).contains(&target),
            "updated caller must reach new implementation"
        );
    }
    for view in [&updated, &alternate_store]
        .into_iter()
        .chain(synthesized_roots.iter())
    {
        assert_eq!(view.candidates.nodes, fresh.candidates.nodes);
        assert_eq!(view.candidates.edges, fresh.candidates.edges);
    }
}

#[test]
fn platform_source_union_retains_both_build_specific_callers() {
    // The manifest admits Linux and Windows. Each uses shared.go and exactly
    // one platform file. The two Dispatch declarations have distinct identities.
    let tmp = TempDir::new().unwrap();
    let root = tmp.path();
    let shared = root.join("shared.go");
    fs::write(
        &shared,
        "package demo\nfunc LinuxTarget() {}\nfunc WindowsTarget() {}\n",
    )
    .unwrap();
    let snap = snapshot_path(root);
    let pipeline = configured_pipeline(1, false);
    let mut files = vec![shared.clone()];
    let mut required = Vec::new();
    for (platform, target) in [("linux", "LinuxTarget"), ("windows", "WindowsTarget")] {
        let file = root.join(format!("dispatch_{platform}.go"));
        fs::write(
            &file,
            format!("package demo\nfunc Dispatch() {{ {target}() }}\n"),
        )
        .unwrap();
        pipeline
            .process_files_to_snapshot(root, &[shared.clone(), file.clone()], &snap, None)
            .unwrap();
        let view = View::load(&snap);
        let from = id(&view, "Dispatch");
        let to = id(&view, target);
        assert!(view.candidates.reachable(&from).contains(&to));
        required.push((from, to));
        files.push(file);
    }
    pipeline
        .process_files_to_snapshot(root, &files, &snap, None)
        .unwrap();
    let union = View::load(&snap);
    assert!(
        union.endpoint("Dispatch", true).is_none(),
        "ambiguous unqualified lookup"
    );
    assert_ne!(required[0].0, required[1].0);
    for (from, to) in required {
        assert!(union.candidates.reachable(&from).contains(&to));
    }
}
