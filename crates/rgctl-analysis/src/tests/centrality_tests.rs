use super::*;
use rgctl_graph::backend::GraphBackend;
use rgctl_graph::schema::{Edge, Node};

#[test]
fn test_pagerank_behavioral_filter() {
    let mut backend = MemoryBackend::new();
    let main = Node::new(NodeType::Function, "main".to_string());
    let helper = Node::new(NodeType::Function, "helper".to_string());
    let leaf = Node::new(NodeType::Function, "leaf".to_string());
    let id_main = main.id;
    let id_helper = helper.id;
    let id_leaf = leaf.id;
    backend.insert_node(main).unwrap();
    backend.insert_node(helper).unwrap();
    backend.insert_node(leaf).unwrap();
    backend
        .insert_edge(Edge::new(id_main, id_helper, EdgeType::Calls))
        .unwrap();
    backend
        .insert_edge(Edge::new(id_helper, id_leaf, EdgeType::Calls))
        .unwrap();
    backend
        .insert_edge(Edge::new(id_leaf, id_helper, EdgeType::Calls))
        .unwrap();

    let report = CentralityAnalyzer::new().analyze(&backend).unwrap();
    assert!(report.scores[&id_main].pagerank > 0.0);
}

#[test]
fn test_harmonic_rewards_reachability() {
    let mut backend = MemoryBackend::new();
    let hub = Node::new(NodeType::Function, "hub".to_string());
    let leaf = Node::new(NodeType::Function, "leaf".to_string());
    let id_hub = hub.id;
    let id_leaf = leaf.id;
    backend.insert_node(hub).unwrap();
    backend.insert_node(leaf).unwrap();
    backend
        .insert_edge(Edge::new(id_hub, id_leaf, EdgeType::Calls))
        .unwrap();

    let view = PetGraphView::from_backend(&backend).unwrap();
    let scores = HarmonicCentrality::compute(&view, &[EdgeType::Calls], 500);
    assert!(scores.get(&id_hub).copied().unwrap_or(0.0) > 0.0);
    assert_eq!(scores.get(&id_leaf).copied().unwrap_or(0.0), 0.0);
}

#[test]
fn test_with_harmonic_false_skips_hyperball() {
    let mut backend = MemoryBackend::new();
    let hub = Node::new(NodeType::Function, "hub".to_string());
    let leaf = Node::new(NodeType::Function, "leaf".to_string());
    let id_hub = hub.id;
    backend.insert_node(hub).unwrap();
    backend.insert_node(leaf.clone()).unwrap();
    backend
        .insert_edge(Edge::new(id_hub, leaf.id, EdgeType::Calls))
        .unwrap();

    let view = PetGraphView::from_backend(&backend).unwrap();
    let report = CentralityAnalyzer::new()
        .with_harmonic(false)
        .analyze_with_view(&view)
        .unwrap();

    assert_eq!(
        report.approx_stats.harmonic_mode,
        Some(crate::centrality_approx::HarmonicMode::Skipped)
    );
    assert_eq!(report.approx_stats.harmonic_ms, 0);
    assert!(
        report.scores.values().all(|s| s.harmonic == 0.0),
        "harmonic must stay zero when disabled"
    );
    assert!(
        report.scores.values().any(|s| s.pagerank > 0.0),
        "PageRank must still run"
    );
}

#[test]
fn test_with_harmonic_false_columnar_leaves_zeros() {
    let mut backend = MemoryBackend::new();
    let hub = Node::new(NodeType::Function, "hub".to_string());
    let leaf = Node::new(NodeType::Function, "leaf".to_string());
    let id_hub = hub.id;
    let id_leaf = leaf.id;
    backend.insert_node(hub).unwrap();
    backend.insert_node(leaf).unwrap();
    backend
        .insert_edge(Edge::new(id_hub, id_leaf, EdgeType::Calls))
        .unwrap();

    let view = PetGraphView::from_backend(&backend).unwrap();
    let mut results = crate::results::AnalysisResults::new(vec![id_hub, id_leaf]);
    let summary = CentralityAnalyzer::new()
        .with_harmonic(false)
        .analyze_columnar(&view, &mut results)
        .unwrap();

    assert_eq!(
        summary.approx_stats.harmonic_mode,
        Some(crate::centrality_approx::HarmonicMode::Skipped)
    );
    let table = results.centrality.as_ref().unwrap();
    assert!(table.harmonic.iter().all(|&h| h == 0.0));
    assert!(table.pagerank.iter().any(|&p| p > 0.0));
}

#[test]
fn test_with_harmonic_true_exact_nonzero() {
    let mut backend = MemoryBackend::new();
    let hub = Node::new(NodeType::Function, "hub".to_string());
    let leaf = Node::new(NodeType::Function, "leaf".to_string());
    let id_hub = hub.id;
    backend.insert_node(hub).unwrap();
    backend.insert_node(leaf.clone()).unwrap();
    backend
        .insert_edge(Edge::new(id_hub, leaf.id, EdgeType::Calls))
        .unwrap();

    let view = PetGraphView::from_backend(&backend).unwrap();
    let report = CentralityAnalyzer::new()
        .with_harmonic(true)
        .analyze_with_view(&view)
        .unwrap();

    assert_eq!(
        report.approx_stats.harmonic_mode,
        Some(crate::centrality_approx::HarmonicMode::Exact)
    );
    assert!(
        report.scores[&id_hub].harmonic > 0.0,
        "hub must have positive out-harmonic when enabled"
    );
}

#[test]
fn test_with_harmonic_false_skips_even_when_hyperball_would_run() {
    // Force HyperBall path (n > exact_limit) then disable harmonic.
    let mut backend = MemoryBackend::new();
    let nodes: Vec<_> = (0..8)
        .map(|i| {
            let n = Node::new(NodeType::Function, format!("n{i}"));
            backend.insert_node(n.clone()).unwrap();
            n
        })
        .collect();
    for w in nodes.windows(2) {
        backend
            .insert_edge(Edge::new(w[0].id, w[1].id, EdgeType::Calls))
            .unwrap();
    }

    let view = PetGraphView::from_backend(&backend).unwrap();
    let on = CentralityAnalyzer::new()
        .with_exact_limit(2)
        .with_harmonic(true)
        .analyze_with_view(&view)
        .unwrap();
    assert!(
        matches!(
            on.approx_stats.harmonic_mode,
            Some(crate::centrality_approx::HarmonicMode::HyperBall { .. })
        ),
        "sanity: HyperBall path active when harmonic on"
    );

    let off = CentralityAnalyzer::new()
        .with_exact_limit(2)
        .with_harmonic(false)
        .analyze_with_view(&view)
        .unwrap();
    assert_eq!(
        off.approx_stats.harmonic_mode,
        Some(crate::centrality_approx::HarmonicMode::Skipped)
    );
    assert_eq!(off.approx_stats.harmonic_ms, 0);
    assert!(off.scores.values().all(|s| s.harmonic == 0.0));
}

#[test]
fn test_module_isolated_from_contains_edges() {
    let mut backend = MemoryBackend::new();
    let module = Node::new(NodeType::Module, "mod");
    let func = Node::new(NodeType::Function, "f");
    let id_mod = module.id;
    let id_func = func.id;
    backend.insert_node(module).unwrap();
    backend.insert_node(func).unwrap();
    backend
        .insert_edge(Edge::new(id_mod, id_func, EdgeType::Contains))
        .unwrap();

    let view = PetGraphView::from_backend(&backend).unwrap();
    let (scores, _) = FastPageRank::new(20, 0.85).compute(&view, &[EdgeType::Calls]);
    assert_eq!(scores.get(&id_mod).copied().unwrap_or(0.0), 0.0);
}

#[test]
fn test_adaptive_pagerank_gating() {
    let (iters, tol) = adaptive_pagerank_config(100, 20, PAGERANK_TOLERANCE);
    assert_eq!(iters, 20);
    assert_eq!(tol, PAGERANK_TOLERANCE);

    let (iters, tol) = adaptive_pagerank_config(600_000, 20, PAGERANK_TOLERANCE);
    assert_eq!(iters, LARGE_GRAPH_PAGERANK_ITERATIONS);
    assert_eq!(tol, LARGE_GRAPH_PAGERANK_TOLERANCE);
}

#[test]
fn test_analyze_columnar_matches_report() {
    let mut backend = MemoryBackend::new();
    let main = Node::new(NodeType::Function, "main".to_string());
    let helper = Node::new(NodeType::Function, "helper".to_string());
    let id_main = main.id;
    let id_helper = helper.id;
    backend.insert_node(main).unwrap();
    backend.insert_node(helper).unwrap();
    backend
        .insert_edge(Edge::new(id_main, id_helper, EdgeType::Calls))
        .unwrap();

    let view = PetGraphView::from_backend(&backend).unwrap();
    let mut results = crate::results::AnalysisResults::new(vec![id_main, id_helper]);

    let summary = CentralityAnalyzer::new()
        .analyze_columnar(&view, &mut results)
        .unwrap();
    let report = CentralityAnalyzer::new().analyze_with_view(&view).unwrap();

    assert!(summary.top_pagerank[0].1 > 0.0);
    assert_eq!(summary.top_pagerank[0].0, report.top_pagerank[0].0);

    let table = results.centrality.as_ref().unwrap();
    let main_id = results.get_compact_id(id_main).unwrap() as usize;
    let helper_id = results.get_compact_id(id_helper).unwrap() as usize;
    assert!((f64::from(table.pagerank[main_id]) - report.scores[&id_main].pagerank).abs() < 1e-5);
    assert!(
        (f64::from(table.pagerank[helper_id]) - report.scores[&id_helper].pagerank).abs() < 1e-5
    );
}

#[test]
fn test_pagerank_convergence_on_cycle() {
    let mut backend = MemoryBackend::new();
    let nodes: Vec<_> = (0..4)
        .map(|i| {
            let n = Node::new(NodeType::Function, format!("n{i}"));
            backend.insert_node(n.clone()).unwrap();
            n
        })
        .collect();
    for w in nodes.windows(2) {
        backend
            .insert_edge(Edge::new(w[0].id, w[1].id, EdgeType::Calls))
            .unwrap();
    }
    backend
        .insert_edge(Edge::new(nodes[3].id, nodes[0].id, EdgeType::Calls))
        .unwrap();
    backend
        .insert_edge(Edge::new(nodes[2].id, nodes[3].id, EdgeType::Calls))
        .unwrap();

    let view = PetGraphView::from_backend(&backend).unwrap();
    let index = FlatGraphIndex::from_view(&view, &[EdgeType::Calls]);
    let (_, stats) = FastPageRank::new(100, 0.85).compute_flat(&index);
    assert!(stats.converged);
    assert!(stats.max_delta < PAGERANK_TOLERANCE);
}

#[test]
fn node_role_classifies_tests_and_intrinsics() {
    assert_eq!(
        classify_node_role("login", Some("src/auth.rs"), false),
        NodeRole::Production
    );
    assert_eq!(
        classify_node_role("helper", Some("tests/auth_test.rs"), false),
        NodeRole::Test
    );
    assert_eq!(
        classify_node_role("foo", Some("pkg/foo.test.ts"), false),
        NodeRole::Test
    );
    assert_eq!(
        classify_node_role("assert", Some("src/lib.rs"), true),
        NodeRole::ExternalIntrinsic
    );
    assert_eq!(
        classify_node_role("println!", None, false),
        NodeRole::ExternalIntrinsic
    );
    assert_eq!(
        classify_node_role("foo::tests::case_a", Some("src/lib.rs"), false),
        NodeRole::Test
    );
}

#[test]
fn filter_scores_excludes_tests_by_default() {
    let prod = Uuid::from_u128(1);
    let test = Uuid::from_u128(2);
    let intrinsic = Uuid::from_u128(3);
    let mut scores = HashMap::new();
    scores.insert(prod, 0.5);
    scores.insert(test, 0.9);
    scores.insert(intrinsic, 0.8);
    let role = |id: Uuid| match id.as_u128() {
        1 => NodeRole::Production,
        2 => NodeRole::Test,
        _ => NodeRole::ExternalIntrinsic,
    };
    let filtered = filter_scores_by_role(&scores, false, role);
    assert_eq!(filtered, vec![(prod, 0.5)]);
    let with_tests = filter_scores_by_role(&scores, true, role);
    assert_eq!(with_tests, vec![(test, 0.9), (prod, 0.5)]);
    assert!(
        !with_tests.iter().any(|(id, _)| *id == intrinsic),
        "ExternalIntrinsic must stay excluded when include_tests=true"
    );
}

#[test]
fn pull_pagerank_view_single_type_matches_flat_and_parallel() {
    let mut backend = MemoryBackend::new();
    let mut ids = Vec::with_capacity(120);
    for i in 0..120 {
        let n = Node::new(NodeType::Function, format!("fn_{i}"));
        ids.push(n.id);
        backend.insert_node(n).unwrap();
    }
    for i in 0..119 {
        backend
            .insert_edge(Edge::new(ids[i], ids[(i * 7 + 3) % 120], EdgeType::Calls))
            .unwrap();
        backend
            .insert_edge(Edge::new(ids[i], ids[(i + 1) % 120], EdgeType::Contains))
            .unwrap();
    }
    let view = PetGraphView::from_backend(&backend).unwrap();
    let index = FlatGraphIndex::from_view(&view, &[EdgeType::Calls]);
    let pr = FastPageRank::new(25, 0.85);
    let (flat_ranks, flat_stats) = pr.compute_flat(&index);
    let (direct_ranks, direct_stats) = pr.compute_view_single_type(&view, EdgeType::Calls);
    assert_eq!(flat_stats.iterations_run, direct_stats.iterations_run);
    for (a, b) in flat_ranks.iter().zip(direct_ranks.iter()) {
        assert!((a - b).abs() < 1e-12, "{a} != {b}");
    }
}

#[test]
fn beamer_direction_optimizing_harmonic_matches_reference_bfs() {
    let mut backend = MemoryBackend::new();
    let n = 128usize;
    let mut ids = Vec::with_capacity(n);
    for i in 0..n {
        let node = Node::new(NodeType::Function, format!("f_{i}"));
        ids.push(node.id);
        backend.insert_node(node).unwrap();
    }
    // Dense fan-out hub graph (n >= 64, >1000 edges) so frontier_edges exceeds threshold.
    for i in 0..n {
        for step in 1..=12 {
            let dst = (i * 5 + step) % n;
            if dst != i {
                backend
                    .insert_edge(Edge::new(ids[i], ids[dst], EdgeType::Calls))
                    .unwrap();
            }
        }
    }
    let view = PetGraphView::from_backend(&backend).unwrap();
    let got = HarmonicCentrality::compute(&view, &[EdgeType::Calls], 500);

    let index = FlatGraphIndex::from_view(&view, &[EdgeType::Calls]);
    let out_adj = index.build_out_csr();
    let norm = 1.0 / (n as f64 - 1.0);
    for s in 0..n {
        let mut visited = vec![false; n];
        let mut q = std::collections::VecDeque::from([(s, 0u32)]);
        visited[s] = true;
        let mut sum = 0.0;
        while let Some((u, d)) = q.pop_front() {
            if d > 0 {
                sum += 1.0 / f64::from(d);
            }
            for &w in out_adj.neighbors(u) {
                let w = w as usize;
                if !visited[w] {
                    visited[w] = true;
                    q.push_back((w, d + 1));
                }
            }
        }
        let uuid = view.get_uuid(NodeIndex::new(s)).unwrap();
        let want = sum * norm;
        let actual = got[&uuid];
        assert!(
            (actual - want).abs() < 1e-12,
            "source {s}: actual={actual} want={want}"
        );
    }
}
