//! Unit tests for cross-checkout / detached-worktree `StableNodeKey` and `diff_snapshots` (#301).

use crate::backend::{GraphBackend, MemoryBackend};
use crate::schema::{Edge, EdgeType, Node, NodeType};
use crate::snapshot::SnapshotNodeStore;
use crate::snapshot_diff::{NodeDeltaKind, VecDiffSink, diff_snapshots};
use crate::stable_key::infer_pair_root_prefixes;
use crate::write_columnar_from_nodes_edges;
use std::path::Path;
use tempfile::TempDir;

fn build_snapshot(path: &Path, files: &[(&str, &[(&str, &str)])], calls: &[(&str, &str)]) {
    let mut backend = MemoryBackend::new();
    let mut fn_ids = std::collections::HashMap::new();
    for (file_path, fns) in files {
        let fnode = Node::new(NodeType::File, (*file_path).to_string()).with_file_path(*file_path);
        backend.insert_node(fnode).unwrap();
        for (name, body_hash) in *fns {
            let node = Node::new(NodeType::Function, (*name).to_string())
                .with_file_path(*file_path)
                .with_code_hash(*body_hash);
            let id = node.id;
            backend.insert_node(node).unwrap();
            fn_ids.insert(*name, id);
        }
    }
    for (from, to) in calls {
        backend
            .insert_edge(Edge::new(fn_ids[from], fn_ids[to], EdgeType::Calls))
            .unwrap();
    }
    write_columnar_from_nodes_edges(
        backend.all_nodes().unwrap(),
        backend.all_edges().unwrap(),
        path,
    )
    .unwrap();
}

#[test]
fn diff_snapshots_matches_symbols_across_worktree_roots() {
    let tmp = TempDir::new().unwrap();
    let base_path = tmp.path().join("base.bin");
    let head_path = tmp.path().join("head.bin");

    build_snapshot(
        &base_path,
        &[
            ("/tmp/wt-base/src/caller.py", &[("caller", "h_caller")]),
            (
                "/tmp/wt-base/src/client.py",
                &[("get_docker_client", "h_old"), ("old_leaf", "h_leaf")],
            ),
        ],
        &[
            ("caller", "get_docker_client"),
            ("get_docker_client", "old_leaf"),
        ],
    );
    build_snapshot(
        &head_path,
        &[
            ("/home/dev/aicage/src/caller.py", &[("caller", "h_caller")]),
            (
                "/home/dev/aicage/src/client.py",
                &[("get_docker_client", "h_new"), ("old_leaf", "h_leaf")],
            ),
        ],
        &[
            ("caller", "get_docker_client"),
            ("get_docker_client", "old_leaf"),
        ],
    );

    let base = SnapshotNodeStore::open(&base_path).unwrap();
    let head = SnapshotNodeStore::open(&head_path).unwrap();
    let (base_roots, head_roots) =
        infer_pair_root_prefixes(base.columnar().unwrap(), head.columnar().unwrap()).unwrap();
    assert_eq!(base_roots, vec!["/tmp/wt-base"]);
    assert_eq!(head_roots, vec!["/home/dev/aicage"]);

    let mut sink = VecDiffSink::default();
    let stats = diff_snapshots(&base, &head, &mut sink).unwrap();
    assert_eq!(
        stats.nodes_added, 0,
        "no false Added nodes across worktrees"
    );
    assert_eq!(
        stats.nodes_removed, 0,
        "no false Removed nodes across worktrees"
    );
    assert_eq!(
        stats.nodes_changed, 1,
        "only get_docker_client changed body hash"
    );
    assert_eq!(stats.edges_added, 0);
    assert_eq!(stats.edges_removed, 0);
    assert_eq!(sink.nodes.len(), 1);
    assert_eq!(sink.nodes[0].kind, NodeDeltaKind::Changed);
}

#[test]
fn diff_snapshots_handles_mixed_root_synth_head_snapshot() {
    let tmp = TempDir::new().unwrap();
    let base_path = tmp.path().join("base.bin");
    let head_path = tmp.path().join("head.bin");

    build_snapshot(
        &base_path,
        &[
            ("/tmp/wt-base/src/caller.py", &[("caller", "h_caller")]),
            (
                "/tmp/wt-base/src/client.py",
                &[("get_docker_client", "h_old")],
            ),
        ],
        &[("caller", "get_docker_client")],
    );
    // Simulate a legacy mixed-root synth-head where untouched caller kept `/tmp/wt-base`
    // while modified client has `/home/dev/aicage`.
    build_snapshot(
        &head_path,
        &[
            ("/tmp/wt-base/src/caller.py", &[("caller", "h_caller")]),
            (
                "/home/dev/aicage/src/client.py",
                &[("get_docker_client", "h_new")],
            ),
        ],
        &[("caller", "get_docker_client")],
    );

    let base = SnapshotNodeStore::open(&base_path).unwrap();
    let head = SnapshotNodeStore::open(&head_path).unwrap();
    let mut sink = VecDiffSink::default();
    let stats = diff_snapshots(&base, &head, &mut sink).unwrap();
    assert_eq!(stats.nodes_added, 0);
    assert_eq!(stats.nodes_removed, 0);
    assert_eq!(stats.nodes_changed, 1);
    assert_eq!(stats.edges_added, 0);
    assert_eq!(stats.edges_removed, 0);
}

#[test]
fn infer_pair_root_prefixes_ignores_moved_file_in_same_checkout() {
    let tmp = TempDir::new().unwrap();
    let base_path = tmp.path().join("base.bin");
    let head_path = tmp.path().join("head.bin");

    build_snapshot(
        &base_path,
        &[
            ("/home/dev/repo/src/keep.py", &[("keep", "h1")]),
            ("/home/dev/repo/old/moved.py", &[("moved_fn", "h2")]),
        ],
        &[],
    );
    build_snapshot(
        &head_path,
        &[
            ("/home/dev/repo/src/keep.py", &[("keep", "h1")]),
            ("/home/dev/repo/new/moved.py", &[("moved_fn", "h2")]),
        ],
        &[],
    );

    let base = SnapshotNodeStore::open(&base_path).unwrap();
    let head = SnapshotNodeStore::open(&head_path).unwrap();
    let (base_roots, head_roots) =
        infer_pair_root_prefixes(base.columnar().unwrap(), head.columnar().unwrap()).unwrap();
    assert!(
        base_roots.is_empty() && head_roots.is_empty(),
        "moved file within same checkout must not trigger root stripping: {base_roots:?} vs {head_roots:?}"
    );
}
