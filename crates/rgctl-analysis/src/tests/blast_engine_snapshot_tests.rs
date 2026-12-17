use super::*;
use tempfile::TempDir;

#[test]
fn read_graph_digest_without_full_deserialize() {
    let tmp = TempDir::new().unwrap();
    let path = tmp.path().join("blast_engine.snapshot.bin");
    let snap = BlastEngineSnapshot {
        graph_digest: "abc123digest".into(),
        scc_count: 2,
        dag_edges: vec![],
        incoming_offsets: Vec::new(),
        incoming_callers: Vec::new(),
        scc_members: vec![vec![], vec![]],
        scc_names: vec!["a".into(), "b".into()],
        node_to_scc: vec![],
        reachability_words: vec![],
        reachability_rows: vec![],
    };
    snap.write_to_path(&path).unwrap();
    assert_eq!(
        BlastEngineSnapshot::read_graph_digest(&path)
            .unwrap()
            .as_deref(),
        Some("abc123digest")
    );
    assert!(BlastEngineSnapshot::digest_matches(&path, "abc123digest").unwrap());
    assert!(!BlastEngineSnapshot::digest_matches(&path, "other").unwrap());
}

#[test]
fn compress_round_trip() {
    let words = vec![0b1010u64, 0u64, 1u64 << 63];
    let compressed = compress_words(&words).unwrap();
    let restored = decompress_words(&compressed, words.len()).unwrap();
    assert_eq!(words, restored);
}

#[test]
fn sparse_self_only_rows_omitted() {
    let scc_count = 4;
    let mut reachability: Vec<BitSet> = (0..scc_count)
        .map(|idx| {
            let mut bs = BitSet::new();
            bs.insert(idx);
            bs
        })
        .collect();
    reachability[2].insert(1);

    let mut rows = Vec::new();
    for (idx, bs) in reachability.iter().enumerate() {
        let words = bitset_to_words(bs, scc_count);
        if words_popcount(&words) <= 1 {
            continue;
        }
        rows.push(ReachabilityRow {
            scc_idx: idx as u32,
            compressed: compress_words(&words).unwrap(),
        });
    }
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].scc_idx, 2);

    let snap = BlastEngineSnapshot {
        graph_digest: "test".into(),
        scc_count,
        dag_edges: vec![],
        incoming_offsets: Vec::new(),
        incoming_callers: Vec::new(),
        scc_members: vec![vec![]; scc_count],
        scc_names: vec!["a".into(); scc_count],
        node_to_scc: vec![],
        reachability_words: vec![],
        reachability_rows: rows,
    };
    let store = ReachabilityStore::from_snapshot(&snap).unwrap();
    let loaded: Vec<BitSet> = (0..store.scc_count())
        .map(|idx| store.row_bitset(idx).unwrap())
        .collect();
    assert_eq!(loaded[2].contains(1), reachability[2].contains(1));
    assert_eq!(loaded[0].contains(0), true);
}

#[test]
fn on_demand_reachability_matches_eager_propagation() {
    let scc_count = 5;
    let dag_edges = vec![(0, 1), (1, 2), (2, 3), (1, 4)];
    let incoming = incoming_from_dag_edges(&dag_edges, scc_count);

    let mut eager: Vec<BitSet> = vec![BitSet::new(); scc_count];
    let mut dag: petgraph::graph::DiGraph<(), ()> = petgraph::graph::DiGraph::new();
    for _ in 0..scc_count {
        dag.add_node(());
    }
    for (from, to) in &dag_edges {
        dag.add_edge(
            petgraph::graph::NodeIndex::new(*from),
            petgraph::graph::NodeIndex::new(*to),
            (),
        );
    }
    let sorted = petgraph::algo::toposort(&dag, None).unwrap();
    for &scc_idx in sorted.iter() {
        let scc_id = scc_idx.index();
        let mut reach = BitSet::new();
        reach.insert(scc_id);
        for parent_idx in dag.neighbors_directed(scc_idx, petgraph::Direction::Incoming) {
            reach.union_with(&eager[parent_idx.index()]);
        }
        eager[scc_id] = reach;
    }

    let on_demand = ReachabilityStore::from_dag_on_demand(incoming, scc_count);
    for idx in 0..scc_count {
        let eager_row = &eager[idx];
        let lazy_row = on_demand.row_bitset(idx).unwrap();
        assert_eq!(
            eager_row.iter().collect::<Vec<_>>(),
            lazy_row.iter().collect::<Vec<_>>(),
            "row {idx}"
        );
    }
}

#[test]
fn lazy_store_defers_row_expand_until_query() {
    let scc_count = 4;
    let mut reachability: Vec<BitSet> = (0..scc_count)
        .map(|idx| {
            let mut bs = BitSet::new();
            bs.insert(idx);
            bs
        })
        .collect();
    reachability[2].insert(1);

    let mut rows = Vec::new();
    for (idx, bs) in reachability.iter().enumerate() {
        let words = bitset_to_words(bs, scc_count);
        if words_popcount(&words) <= 1 {
            continue;
        }
        rows.push(ReachabilityRow {
            scc_idx: idx as u32,
            compressed: compress_words(&words).unwrap(),
        });
    }

    let snap = BlastEngineSnapshot {
        graph_digest: "lazy".into(),
        scc_count,
        dag_edges: vec![],
        incoming_offsets: Vec::new(),
        incoming_callers: Vec::new(),
        scc_members: vec![vec![]; scc_count],
        scc_names: vec!["a".into(); scc_count],
        node_to_scc: vec![],
        reachability_words: vec![],
        reachability_rows: rows,
    };

    let store = ReachabilityStore::from_snapshot(&snap).unwrap();
    assert!(store.is_lazy());
    assert!(!store.is_on_demand());
    let row = store.row_bitset(2).unwrap();
    assert!(row.contains(1));
}

#[test]
fn snapshot_without_rows_uses_dag_on_demand() {
    let snap = BlastEngineSnapshot {
        graph_digest: "flat".into(),
        scc_count: 3,
        dag_edges: vec![(0, 1), (1, 2)],
        incoming_offsets: Vec::new(),
        incoming_callers: Vec::new(),
        scc_members: vec![vec![], vec![], vec![]],
        scc_names: vec!["a".into(), "b".into(), "c".into()],
        node_to_scc: vec![],
        reachability_words: vec![],
        reachability_rows: vec![],
    };

    let store = ReachabilityStore::from_snapshot(&snap).unwrap();
    assert!(store.is_on_demand());
    let row = store.row_bitset(2).unwrap();
    assert!(row.contains(2));
    assert!(row.contains(1));
    assert!(row.contains(0));
}
