use super::*;
use rgctl_graph::backend::GraphBackend;
use rgctl_graph::schema::{Edge, EdgeType, Node};

fn build_chain() -> MemoryBackend {
    let mut backend = MemoryBackend::new();

    // Build: a → b → c → d
    let a = Node::new(NodeType::Function, "a".to_string());
    let b = Node::new(NodeType::Function, "b".to_string());
    let c = Node::new(NodeType::Function, "c".to_string());
    let d = Node::new(NodeType::Function, "d".to_string());

    let id_a = a.id;
    let id_b = b.id;
    let id_c = c.id;
    let id_d = d.id;

    backend.insert_node(a).unwrap();
    backend.insert_node(b).unwrap();
    backend.insert_node(c).unwrap();
    backend.insert_node(d).unwrap();

    backend
        .insert_edge(Edge::new(id_a, id_b, EdgeType::Calls))
        .unwrap();
    backend
        .insert_edge(Edge::new(id_b, id_c, EdgeType::Calls))
        .unwrap();
    backend
        .insert_edge(Edge::new(id_c, id_d, EdgeType::Calls))
        .unwrap();

    backend
}

fn build_with_cycle() -> MemoryBackend {
    let mut backend = build_chain();
    let nodes = backend.all_nodes().unwrap();

    // Add cycle: d → b (creates SCC {b, c, d})
    let id_b = nodes.iter().find(|n| n.name == "b").unwrap().id;
    let id_d = nodes.iter().find(|n| n.name == "d").unwrap().id;

    backend
        .insert_edge(Edge::new(id_d, id_b, EdgeType::Calls))
        .unwrap();

    backend
}

#[test]
fn direct_callers_are_the_original_edges_inside_and_between_components() {
    let backend = build_with_cycle();
    let engine = BlastRadiusEngine::build(&backend).unwrap();
    let restored =
        BlastRadiusEngine::from_engine_snapshot(engine.to_engine_snapshot("graph".into())).unwrap();
    let nodes = backend.all_nodes().unwrap();
    let id = |s: &str| nodes.iter().find(|n| n.name == s).unwrap().id;
    for engine in [&engine, &restored] {
        let mut expected = vec![id("a"), id("d")];
        expected.sort_unstable();
        assert_eq!(engine.analyze(id("b")).unwrap().direct_caller_ids, expected);
        assert_eq!(
            engine.analyze(id("c")).unwrap().direct_caller_ids,
            [id("b")]
        );
    }
}

#[test]
fn test_scc_chain() {
    let backend = build_chain();
    let engine = BlastRadiusEngine::build(&backend).unwrap();

    // Chain has 4 SCCs (no cycles)
    assert_eq!(engine.scc_count, 4);
    assert_eq!(engine.dag.node_count(), 4);
    assert_eq!(engine.dag.edge_count(), 3);
}

#[test]
fn test_scc_with_cycle() {
    let backend = build_with_cycle();
    let engine = BlastRadiusEngine::build(&backend).unwrap();

    // Should collapse b, c, d into one SCC
    // Total: {a}, {b, c, d} = 2 SCCs
    assert_eq!(engine.scc_count, 2);

    // Find the large SCC
    let large_scc = engine
        .scc_members
        .iter()
        .find(|members| members.len() == 3)
        .expect("Should have SCC with 3 members");

    assert_eq!(large_scc.len(), 3);
}

#[test]
fn test_blast_radius_lookup() {
    let backend = build_chain();
    let engine = BlastRadiusEngine::build(&backend).unwrap();

    let nodes = backend.all_nodes().unwrap();
    let id_d = nodes.iter().find(|n| n.name == "d").unwrap().id;

    let result = engine.analyze(id_d).unwrap();

    // d is called by c, and transitively by a, b
    assert_eq!(result.direct_caller_ids.len(), 1); // c
    assert_eq!(result.impact_zone_ids.len(), 3); // a, b, c
    assert!(result.score > 0.0);
}

#[test]
fn build_from_view_matches_build() {
    use crate::graph_utils::PetGraphView;
    let backend = build_chain();
    let view = PetGraphView::from_backend(&backend).unwrap();
    let direct = BlastRadiusEngine::build(&backend).unwrap();
    let from_view = BlastRadiusEngine::build_from_view(&backend, &view).unwrap();
    let nodes = backend.all_nodes().unwrap();
    let id = nodes[0].id;
    assert_eq!(
        direct.analyze(id).unwrap().score,
        from_view.analyze(id).unwrap().score
    );
}

#[test]
fn test_engine_snapshot_round_trip() {
    use crate::blast_engine_snapshot::BlastEngineSnapshot;
    use std::path::Path;
    use tempfile::TempDir;

    let backend = build_with_cycle();
    let engine = BlastRadiusEngine::build(&backend).unwrap();
    let digest = "test-digest".to_string();
    let snap = engine.to_engine_snapshot(digest.clone());

    let tmp = TempDir::new().unwrap();
    let path = tmp.path().join(
        BlastEngineSnapshot::default_path(Path::new("."))
            .file_name()
            .unwrap(),
    );
    snap.write_to_path(&path).unwrap();

    let loaded = BlastEngineSnapshot::load_from_path(&path).unwrap();
    assert_eq!(loaded.graph_digest, digest);
    assert_eq!(loaded.scc_count, engine.scc_count);

    let restored = BlastRadiusEngine::from_engine_snapshot(loaded).unwrap();
    assert!(restored.reachability.is_lazy());
    let nodes = backend.all_nodes().unwrap();
    let id_a = nodes.iter().find(|n| n.name == "a").unwrap().id;
    let original = engine.analyze(id_a).unwrap();
    let roundtrip = restored.analyze(id_a).unwrap();
    assert_eq!(original.score, roundtrip.score);
    assert_eq!(
        original.impact_zone_ids.len(),
        roundtrip.impact_zone_ids.len()
    );
}

#[test]
fn test_reach_centrality() {
    let backend = build_chain();
    let engine = BlastRadiusEngine::build(&backend).unwrap();

    let centrality = engine.reach_centrality();

    // Each node should have a reach value
    assert_eq!(centrality.len(), 4);

    // Node 'd' (leaf) has highest reach (everyone reaches it)
    let nodes = backend.all_nodes().unwrap();
    let id_d = nodes.iter().find(|n| n.name == "d").unwrap().id;
    let reach_d = centrality[&id_d];

    assert!(reach_d >= 4); // Reaches at least itself and its SCC
}
