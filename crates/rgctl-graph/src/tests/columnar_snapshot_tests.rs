use super::*;
use crate::backend::GraphBackend;
use crate::schema::{EdgeType, NodeType};
use crate::snapshot::PreparedGraphSnapshot;
use tempfile::TempDir;

#[test]
fn columnar_round_trip_and_open_without_full_materialize() {
    let mut backend = crate::backend::MemoryBackend::new();
    let n = Node::new(NodeType::Function, "main").with_file_path("main.rs");
    let id = n.id;
    backend.insert_node(n).unwrap();
    backend
        .insert_edge(Edge::new(id, id, EdgeType::Calls))
        .unwrap();

    let prepared = PreparedGraphSnapshot::from_backend(&backend).unwrap();
    let tmp = TempDir::new().unwrap();
    let path = tmp.path().join("graph.snapshot.bin");
    prepared.write_columnar_to_path(&path).unwrap();

    let file = std::fs::File::open(&path).unwrap();
    // SAFETY: test file is read-only; mapping covers the written snapshot bytes only.
    let mmap = Arc::new(unsafe { Mmap::map(&file).unwrap() });
    let col = ColumnarGraphMmap::open(mmap).unwrap();
    assert_eq!(col.node_count(), 1);
    assert_eq!(col.edge_count(), 1);
    assert_eq!(col.content_digest(), prepared.content_digest);
    assert!(col.name_index().unwrap().contains_key("main"));
    assert_eq!(col.find_nodes_by_name("main").unwrap().len(), 1);

    let loaded = col.to_prepared().unwrap();
    assert_eq!(loaded.nodes[0].name, "main");
}

#[test]
fn columnar_name_index_lookup_without_prepared() {
    let mut backend = crate::backend::MemoryBackend::new();
    let n = Node::new(NodeType::Function, "lookup_me");
    backend.insert_node(n).unwrap();
    let prepared = PreparedGraphSnapshot::from_backend(&backend).unwrap();
    let tmp = TempDir::new().unwrap();
    let path = tmp.path().join("graph.snapshot.bin");
    prepared.write_columnar_to_path(&path).unwrap();

    let file = std::fs::File::open(&path).unwrap();
    // SAFETY: test file is read-only; mapping covers the written snapshot bytes only.
    let mmap = Arc::new(unsafe { Mmap::map(&file).unwrap() });
    let col = ColumnarGraphMmap::open(mmap).unwrap();
    assert_eq!(col.find_nodes_by_name("lookup_me").unwrap().len(), 1);
    assert!(!col.name_index().unwrap().is_empty());
}

#[test]
fn write_columnar_from_backend_stable_digest_no_prepared_clone() {
    let mut backend = crate::backend::MemoryBackend::new();
    let a = Node::new(NodeType::Function, "a");
    let b = Node::new(NodeType::Function, "b");
    let a_id = a.id;
    let b_id = b.id;
    backend.insert_node(a).unwrap();
    backend.insert_node(b).unwrap();
    backend
        .insert_edge(Edge::new(a_id, b_id, EdgeType::Calls))
        .unwrap();

    let tmp = TempDir::new().unwrap();
    let path1 = tmp.path().join("g1.bin");
    let path2 = tmp.path().join("g2.bin");
    let d1 = write_columnar_from_backend(&backend, &path1).unwrap();
    let d2 = write_columnar_from_backend(&backend, &path2).unwrap();
    assert_eq!(d1, d2);
    assert_eq!(d1.len(), 64); // blake3 hex

    let file = std::fs::File::open(&path1).unwrap();
    // SAFETY: test file is read-only; mapping covers the written snapshot bytes only.
    let mmap = Arc::new(unsafe { Mmap::map(&file).unwrap() });
    let col = ColumnarGraphMmap::open(mmap).unwrap();
    assert_eq!(col.content_digest(), d1);
    assert_eq!(col.node_count(), 2);
    assert_eq!(col.edge_count(), 1);
}

#[test]
fn write_columnar_from_nodes_edges_matches_backend_digest() {
    let a = Node::new(NodeType::Function, "a");
    let b = Node::new(NodeType::Function, "b");
    let a_id = a.id;
    let b_id = b.id;
    let edge = Edge::new(a_id, b_id, EdgeType::Calls);

    let mut backend = crate::backend::MemoryBackend::new();
    backend.insert_node(a.clone()).unwrap();
    backend.insert_node(b.clone()).unwrap();
    backend.insert_edge(edge.clone()).unwrap();

    let tmp = TempDir::new().unwrap();
    let path_backend = tmp.path().join("backend.bin");
    let path_vecs = tmp.path().join("vecs.bin");
    let d_backend = write_columnar_from_backend(&backend, &path_backend).unwrap();
    let d_vecs = write_columnar_from_nodes_edges(vec![b, a], vec![edge], &path_vecs).unwrap();
    assert_eq!(d_backend, d_vecs);

    let open = |path: &std::path::Path| {
        let file = std::fs::File::open(path).unwrap();
        // SAFETY: test file is read-only; mapping covers the written snapshot bytes only.
        let mmap = Arc::new(unsafe { Mmap::map(&file).unwrap() });
        ColumnarGraphMmap::open(mmap).unwrap()
    };
    let col_b = open(&path_backend);
    let col_v = open(&path_vecs);
    assert_eq!(col_b.node_count(), col_v.node_count());
    assert_eq!(col_b.edge_count(), col_v.edge_count());
    assert_eq!(col_b.content_digest(), col_v.content_digest());
}

#[test]
fn edge_properties_do_not_affect_columnar_digest() {
    let a = Node::new(NodeType::Function, "a");
    let b = Node::new(NodeType::Function, "b");
    let a_id = a.id;
    let b_id = b.id;
    let plain = Edge::new(a_id, b_id, EdgeType::Calls);
    let rich =
        Edge::new(a_id, b_id, EdgeType::Calls).with_property("call_site_line".into(), "42".into());

    let tmp = TempDir::new().unwrap();
    let d_plain = write_columnar_from_nodes_edges(
        vec![a.clone(), b.clone()],
        vec![plain],
        &tmp.path().join("p.bin"),
    )
    .unwrap();
    let d_rich =
        write_columnar_from_nodes_edges(vec![a, b], vec![rich], &tmp.path().join("r.bin")).unwrap();
    assert_eq!(d_plain, d_rich);
}

#[test]
fn rematerialize_round_trip_matches_header_digest() {
    let a = Node::new(NodeType::Function, "a")
        .with_file_path("a.rs")
        .with_qualified_name("mod::a");
    let b = Node::new(NodeType::Function, "b").with_file_path("b.rs");
    let a_id = a.id;
    let b_id = b.id;
    let e1 =
        Edge::new(a_id, b_id, EdgeType::Calls).with_property("call_site_line".into(), "10".into());
    let e2 = Edge::new(b_id, a_id, EdgeType::Calls);

    let tmp = TempDir::new().unwrap();
    let path = tmp.path().join("g.bin");
    let written = write_columnar_from_nodes_edges(vec![a, b], vec![e1, e2], &path).unwrap();

    let file = std::fs::File::open(&path).unwrap();
    // SAFETY: test file is read-only; mapping covers the written snapshot bytes only.
    let mmap = Arc::new(unsafe { Mmap::map(&file).unwrap() });
    let col = ColumnarGraphMmap::open(mmap).unwrap();

    let mut nodes: Vec<Node> = (0..col.node_count())
        .map(|i| col.materialize_node_at(i).unwrap())
        .collect();
    nodes.sort_by_key(|n| n.id);

    let mut hasher = blake3::Hasher::new();
    for node in &nodes {
        hasher.update(&bincode::serialize(node).unwrap());
    }

    let mut edges: Vec<Edge> = Vec::new();
    col.for_each_edge(|from, to, edge_type| {
        edges.push(Edge::new(from, to, edge_type));
        Ok(())
    })
    .unwrap();
    edges.sort_by(|a, b| {
        (a.from, a.to, edge_type_to_u8(a.edge_type)).cmp(&(
            b.from,
            b.to,
            edge_type_to_u8(b.edge_type),
        ))
    });
    for edge in &edges {
        hasher.update(&bincode::serialize(&edge.for_columnar_digest()).unwrap());
    }

    let recomputed = hasher.finalize().to_hex().to_string();
    assert_eq!(recomputed, written);
    assert_eq!(recomputed, col.content_digest());
}

#[test]
fn annotation_and_permits_columnar_round_trip() {
    use crate::csr::edge_type_to_u8;
    use memmap2::Mmap;
    use std::sync::Arc;
    use tempfile::TempDir;

    let ann = Node::new(NodeType::Annotation, "AddOnStartup").with_file_path("AddOnStartup.java");
    let method = Node::new(NodeType::Function, "bar").with_file_path("Foo.java");
    let sealed = Node::new(NodeType::Class, "Shape").with_file_path("Shape.java");
    let circle = Node::new(NodeType::Class, "Circle").with_file_path("Circle.java");
    let ann_id = ann.id;
    let method_id = method.id;
    let sealed_id = sealed.id;
    let circle_id = circle.id;
    let annotated = Edge::new(method_id, ann_id, EdgeType::AnnotatedWith);
    let permits = Edge::new(sealed_id, circle_id, EdgeType::Permits);

    let tmp = TempDir::new().unwrap();
    let path = tmp.path().join("ann.bin");
    write_columnar_from_nodes_edges(
        vec![ann, method, sealed, circle],
        vec![annotated, permits],
        &path,
    )
    .unwrap();

    let file = std::fs::File::open(&path).unwrap();
    // SAFETY: test file is read-only; mapping covers the written snapshot bytes only.
    let mmap = Arc::new(unsafe { Mmap::map(&file).unwrap() });
    let col = ColumnarGraphMmap::open(mmap).unwrap();
    let types: Vec<_> = (0..col.node_count())
        .map(|i| col.materialize_node_at(i).unwrap().node_type)
        .collect();
    assert!(types.contains(&NodeType::Annotation));

    let mut edges = Vec::new();
    col.for_each_edge(|_f, _t, et| {
        edges.push(et);
        Ok(())
    })
    .unwrap();
    assert!(edges.contains(&EdgeType::AnnotatedWith));
    assert!(edges.contains(&EdgeType::Permits));
    assert_eq!(edge_type_to_u8(EdgeType::AnnotatedWith), 28);
    assert_eq!(edge_type_to_u8(EdgeType::Permits), 29);
    assert_eq!(edge_type_to_u8(EdgeType::ExposesRoute), 32);
    assert_eq!(edge_type_to_u8(EdgeType::Injects), 33);
    assert_eq!(edge_type_to_u8(EdgeType::CoChangesWith), 47);
    assert_eq!(node_type_to_u16(NodeType::Annotation), 35);
    assert_eq!(node_type_to_u16(NodeType::PuppetNode), 38);
    assert!(node_type_from_u16(36).is_err());
    assert!(node_type_from_u16(37).is_err());
    assert!(edge_type_from_u8(30).is_err());
    assert_eq!(edge_type_to_u8(EdgeType::Overrides), 31);
}

#[test]
#[ignore = "manual: timing comparison for columnar open vs hydrate"]
fn columnar_open_vs_hydrate_timing() {
    let mut backend = crate::backend::MemoryBackend::new();
    for i in 0..1000 {
        backend
            .insert_node(Node::new(NodeType::Function, format!("fn{i}")))
            .unwrap();
    }
    let prepared = PreparedGraphSnapshot::from_backend(&backend).unwrap();
    let tmp = TempDir::new().unwrap();
    let path = tmp.path().join("graph.snapshot.bin");
    prepared.write_columnar_to_path(&path).unwrap();

    let open_start = std::time::Instant::now();
    let file = std::fs::File::open(&path).unwrap();
    // SAFETY: test file is read-only; mapping covers the written snapshot bytes only.
    let mmap = Arc::new(unsafe { Mmap::map(&file).unwrap() });
    let col = ColumnarGraphMmap::open(mmap).unwrap();
    let open_elapsed = open_start.elapsed();

    let hydrate_start = std::time::Instant::now();
    let _backend = col.to_prepared().unwrap().hydrate_backend().unwrap();
    let hydrate_elapsed = hydrate_start.elapsed();

    eprintln!(
        "columnar open: {:?}, full hydrate: {:?} (nodes={})",
        open_elapsed,
        hydrate_elapsed,
        col.node_count()
    );
    assert!(open_elapsed <= hydrate_elapsed);
}

#[test]
fn string_pool_deduplicates_identical_strings() {
    let mut pool = StringPool::new();
    let a = pool.intern("src/main.rs");
    let b = pool.intern("src/main.rs");
    assert_eq!(a.off, b.off);
    assert_eq!(a.len, b.len);
    assert!(pool.bytes.len() < "src/main.rs".len() * 2);
}

#[test]
fn read_node_row_rejects_out_of_range() {
    let mmap = vec![0u8; 32];
    assert!(read_node_row(&mmap, 0, 0).is_err());
}

/// Pre-#93 writers emitted `HashMap` property pairs in arbitrary order.
/// Build a current-schema extension blob with reverse-lex key order (not
/// `BTreeMap` order) to stand in for those on-disk bytes.
fn legacy_unsorted_metric_extension_bytes() -> Vec<u8> {
    use serde::ser::SerializeMap;
    use serde::{Serialize, Serializer};

    struct UnsortedProps(&'static [(&'static str, &'static str)]);

    impl Serialize for UnsortedProps {
        fn serialize<S: Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
            let mut map = serializer.serialize_map(Some(self.0.len()))?;
            for &(k, v) in self.0 {
                map.serialize_entry(k, v)?;
            }
            map.end()
        }
    }

    #[derive(Serialize)]
    struct LegacyUnsortedExtension {
        qualified_name: Option<String>,
        return_type: Option<String>,
        code_hash: Option<String>,
        token_bloom: Option<[u64; 4]>,
        parameters: Vec<crate::schema::GraphParameter>,
        properties: UnsortedProps,
        labels: Vec<String>,
    }

    // Sorted order would be: cognitive, cyclomatic, loc, nesting_depth.
    // Emit the reverse so the blob cannot match a post-fix BTreeMap encode.
    let ext = LegacyUnsortedExtension {
        qualified_name: None,
        return_type: None,
        code_hash: None,
        token_bloom: None,
        parameters: Vec::new(),
        properties: UnsortedProps(&[
            ("nesting_depth", "4"),
            ("loc", "3"),
            ("cyclomatic", "1"),
            ("cognitive", "2"),
        ]),
        labels: Vec::new(),
    };
    bincode::serialize(&ext).expect("serialize legacy unsorted extension")
}

#[test]
fn legacy_unsorted_extension_properties_decode_and_materialize() {
    let legacy_bytes = legacy_unsorted_metric_extension_bytes();

    // Golden pin: reverse-lex metric properties on an otherwise-empty
    // NodeExtension (current schema with `token_bloom`). Stand-in for a
    // pre-#93 HashMap iteration order. Layout (bincode):
    //   4× Option::None (1 byte each) + empty parameters (u64 len 0)
    //   + map{nesting_depth,loc,cyclomatic,cognitive} + empty labels.
    const GOLDEN_HEX: &str = "00000000000000000000000004000000000000000d000000000000006e657374696e675f646570746801000000000000003403000000000000006c6f630100000000000000330a000000000000006379636c6f6d617469630100000000000000310900000000000000636f676e69746976650100000000000000320000000000000000";
    let golden: Vec<u8> = (0..GOLDEN_HEX.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&GOLDEN_HEX[i..i + 2], 16).expect("hex"))
        .collect();
    assert_eq!(
        legacy_bytes, golden,
        "legacy unsorted extension bytes drifted; update GOLDEN_HEX if intentional"
    );

    let decoded = decode_node_extension(&legacy_bytes, 2).expect("decode legacy extension");
    assert_eq!(
        decoded.properties.get("cyclomatic").map(String::as_str),
        Some("1")
    );
    assert_eq!(
        decoded.properties.get("cognitive").map(String::as_str),
        Some("2")
    );
    assert_eq!(decoded.properties.get("loc").map(String::as_str), Some("3"));
    assert_eq!(
        decoded.properties.get("nesting_depth").map(String::as_str),
        Some("4")
    );

    // Rewriting with BTreeMap yields sorted keys — different bytes, same props.
    let rewritten = bincode::serialize(&decoded).expect("re-serialize");
    assert_ne!(rewritten, legacy_bytes);
    let redecoded = decode_node_extension(&rewritten, 3).expect("decode rewritten");
    assert_eq!(
        redecoded.properties.to_hashmap(),
        decoded.properties.to_hashmap()
    );

    // Full path: inject legacy extension bytes into a columnar snapshot and materialize.
    let node = Node::new(NodeType::Function, "legacy_fn").with_file_path("legacy.rs");
    let node_bytes = bincode::serialize(&node).expect("node bytes");
    let mut hasher = blake3::Hasher::new();
    let mut strings = StringPool::new();
    let mut extensions_blob = Vec::new();
    let mut name_index = HashMap::new();
    let mut type_index = HashMap::new();
    let mut node_rows = Vec::new();
    append_node_columnar_prehashed(
        &node,
        &node_bytes,
        &mut hasher,
        &mut strings,
        &mut extensions_blob,
        &mut name_index,
        &mut type_index,
        &mut node_rows,
        Some(&legacy_bytes),
    )
    .expect("append with legacy extension");
    let digest = hasher.finalize().to_hex().to_string();

    let tmp = TempDir::new().unwrap();
    let path = tmp.path().join("legacy.bin");
    write_columnar_assembled(
        &path,
        &node_rows,
        &[],
        &strings,
        &extensions_blob,
        &name_index,
        &type_index,
        &digest,
    )
    .expect("write snapshot");
    let mut legacy_snapshot = std::fs::read(&path).unwrap();
    legacy_snapshot[4..8].copy_from_slice(&2_u32.to_le_bytes());
    std::fs::write(&path, legacy_snapshot).unwrap();

    let file = std::fs::File::open(&path).unwrap();
    // SAFETY: test file is read-only; mapping covers the written snapshot bytes only.
    let mmap = Arc::new(unsafe { Mmap::map(&file).unwrap() });
    let col = ColumnarGraphMmap::open(mmap).unwrap();
    let materialized = col.materialize_node_at(0).expect("materialize");
    assert_eq!(materialized.get_property("cyclomatic"), Some("1"));
    assert_eq!(materialized.get_property("cognitive"), Some("2"));
    assert_eq!(materialized.get_property("loc"), Some("3"));
    assert_eq!(materialized.get_property("nesting_depth"), Some("4"));
}

#[test]
fn write_columnar_stable_digest_with_multi_property_nodes() {
    let mk_nodes = || {
        (0..20)
            .map(|i| {
                Node::new(NodeType::Function, format!("fn_{i}"))
                    .with_file_path("src/lib.rs")
                    .with_property("cyclomatic".into(), (i % 5).to_string())
                    .with_property("cognitive".into(), (i % 3).to_string())
                    .with_property("loc".into(), (i * 10).to_string())
                    .with_property("nesting_depth".into(), "1".into())
            })
            .collect::<Vec<_>>()
    };

    let tmp = TempDir::new().unwrap();
    let p1 = tmp.path().join("s1.bin");
    let p2 = tmp.path().join("s2.bin");

    let d1 = write_columnar_from_nodes_edges(mk_nodes(), vec![], &p1).unwrap();
    let d2 = write_columnar_from_nodes_edges(mk_nodes(), vec![], &p2).unwrap();
    assert_eq!(
        d1, d2,
        "content_digest must match across runs for nodes with properties"
    );

    // Name/type indexes are still HashMaps on the wire, so full-file bytes
    // are not guaranteed identical — only the content digest is.
    let open = |path: &std::path::Path| {
        let file = std::fs::File::open(path).unwrap();
        // SAFETY: test file is read-only; mapping covers the written snapshot bytes only.
        let mmap = Arc::new(unsafe { Mmap::map(&file).unwrap() });
        ColumnarGraphMmap::open(mmap).unwrap()
    };
    let c1 = open(&p1);
    let c2 = open(&p2);
    assert_eq!(c1.node_count(), c2.node_count());
    for i in 0..c1.node_count() {
        let d_a = crate::stable_key::node_row_ref(&c1, i)
            .unwrap()
            .extension_digest;
        let d_b = crate::stable_key::node_row_ref(&c2, i)
            .unwrap()
            .extension_digest;
        assert_eq!(d_a, d_b, "extension_digest mismatch at node {i}");
    }
}

#[test]
fn write_columnar_backend_and_nodes_edges_match_with_properties() {
    let n = Node::new(NodeType::Function, "compute")
        .with_file_path("main.rs")
        .with_property("loc".into(), "50".into())
        .with_property("cyclomatic".into(), "4".into())
        .with_property("cognitive".into(), "2".into())
        .with_property("nesting_depth".into(), "1".into());

    let mut backend = crate::backend::MemoryBackend::new();
    backend.insert_node(n.clone()).unwrap();

    let tmp = TempDir::new().unwrap();
    let d_backend = write_columnar_from_backend(&backend, &tmp.path().join("backend.bin")).unwrap();
    let d_vecs =
        write_columnar_from_nodes_edges(vec![n], vec![], &tmp.path().join("vecs.bin")).unwrap();
    assert_eq!(
        d_backend, d_vecs,
        "Backend and Vecs ingest must produce matching digests with properties"
    );
}

#[test]
fn rematerialize_round_trip_stable_with_multi_property_nodes() {
    let a = Node::new(NodeType::Function, "a")
        .with_file_path("a.rs")
        .with_property("cyclomatic".into(), "3".into())
        .with_property("cognitive".into(), "2".into())
        .with_property("loc".into(), "40".into())
        .with_property("nesting_depth".into(), "1".into());
    let b = Node::new(NodeType::Function, "b")
        .with_file_path("b.rs")
        .with_property("cyclomatic".into(), "1".into())
        .with_property("cognitive".into(), "1".into())
        .with_property("loc".into(), "10".into())
        .with_property("nesting_depth".into(), "0".into());

    let tmp = TempDir::new().unwrap();
    let path = tmp.path().join("g.bin");
    let written = write_columnar_from_nodes_edges(vec![a, b], vec![], &path).unwrap();

    let file = std::fs::File::open(&path).unwrap();
    // SAFETY: test file is read-only; mapping covers the written snapshot bytes only.
    let mmap = Arc::new(unsafe { Mmap::map(&file).unwrap() });
    let col = ColumnarGraphMmap::open(mmap).unwrap();

    let mut nodes: Vec<Node> = (0..col.node_count())
        .map(|i| col.materialize_node_at(i).unwrap())
        .collect();
    nodes.sort_by_key(|n| n.id);

    let rewritten_path = tmp.path().join("g2.bin");
    let rewritten = write_columnar_from_nodes_edges(nodes, vec![], &rewritten_path).unwrap();
    assert_eq!(
        written, rewritten,
        "rematerialize + rewrite must preserve content_digest when properties are present"
    );
}

#[test]
fn deserialize_legacy_hashmap_extension_properties() {
    #[derive(Serialize)]
    struct LegacyNodeExtension {
        qualified_name: Option<String>,
        return_type: Option<String>,
        code_hash: Option<String>,
        token_bloom: Option<[u64; 4]>,
        parameters: Vec<crate::schema::GraphParameter>,
        properties: HashMap<String, String>,
        labels: Vec<String>,
    }

    let mut map = HashMap::new();
    map.insert("loc".into(), "42".into());
    map.insert("cyclomatic".into(), "3".into());

    let legacy = LegacyNodeExtension {
        qualified_name: None,
        return_type: None,
        code_hash: None,
        token_bloom: None,
        parameters: Vec::new(),
        properties: map,
        labels: Vec::new(),
    };
    let legacy_bytes = bincode::serialize(&legacy).unwrap();
    let ext = decode_node_extension(&legacy_bytes, 2).expect("must decode legacy map bytes");
    assert_eq!(ext.properties.get("loc").map(String::as_str), Some("42"));
    assert_eq!(
        ext.properties.get("cyclomatic").map(String::as_str),
        Some("3")
    );
}

#[test]
fn legacy_span_extension_preserves_spans_when_upgraded_with_identity_prefix() {
    let legacy = NodeExtensionV2WithSpans {
        qualified_name: Some("demo.Library.quote".into()),
        decl_byte_len: 80,
        name_span_overflow: (70_000, 5),
        name_token_len: 5,
        ..Default::default()
    };
    let bytes = bincode::serialize(&legacy).unwrap();
    let decoded = decode_node_extension(&bytes, 2).unwrap();
    assert_eq!(decoded.identity_discriminator, None);
    assert_eq!(decoded.qualified_name, legacy.qualified_name);
    assert_eq!(decoded.end_byte_for(Some(100)), Some(180));
    assert_eq!(decoded.overflow_opt(), Some((70_000, 5)));
    assert_eq!(decoded.token_len_opt(), Some(5));

    let mut upgraded = decoded;
    upgraded.identity_discriminator = Some("(int)".into());
    let bytes = bincode::serialize(&upgraded).unwrap();
    let mut offset = 0;
    assert_eq!(
        borrowed_optional_string(&bytes, &mut offset).unwrap(),
        Some("demo.Library.quote")
    );
    assert_eq!(
        borrowed_optional_string(&bytes, &mut offset).unwrap(),
        Some("(int)")
    );
    let decoded = decode_node_extension(&bytes, COLUMNAR_SNAPSHOT_VERSION).unwrap();
    assert_eq!(decoded.identity_discriminator.as_deref(), Some("(int)"));
    assert_eq!(
        decode_extension_span_tail(Some(&bytes), Some(100)),
        (Some(180), Some((70_000, 5)), Some(5))
    );
}

#[test]
fn decode_node_extension_handles_truncated_bytes_gracefully() {
    let corrupt_bytes = [0xFF, 0xFE, 0x00, 0x12];
    let result = decode_node_extension(&corrupt_bytes, 3);
    assert!(result.is_err(), "Must return Err on corrupt payload");
    let err = result.unwrap_err().to_string();
    assert!(
        err.contains("node extension") || err.to_lowercase().contains("serde"),
        "expected serde-style error, got: {err}"
    );
}

#[test]
fn decode_node_extension_handles_empty_slice_gracefully() {
    let result = decode_node_extension(&[], 3);
    assert!(result.is_err(), "empty slice must not panic");
}

#[test]
fn v3_compactor_append_preserves_digest_with_zero_cold_ext_decodes() {
    use crate::graph_compactor::{DeltaSegment, GraphCompactor};

    let mut rich = Node::new(NodeType::Function, "overload")
        .with_file_path("/repo/src/sub/service.java")
        .with_qualified_name("pkg.Service.overload")
        .with_identity_discriminator("(int,java.lang.String)")
        .with_location(10, 42)
        .with_byte_spans(Some(100), Some(450), None, Some(8), Some((70_000, 8)))
        .with_property("cyclomatic".into(), "5".into())
        .with_property("parameter_identity".into(), "(int,String)".into())
        .with_label("method".into());
    rich.signature = Some(SharedStr::from("void overload(int x, String s)"));
    rich.return_type = Some(SharedStr::from("void"));
    rich.code_hash = Some(SharedStr::from("deadbeefcafe"));
    rich.token_bloom = Some([1, 2, 3, 4]);
    rich.parameters = vec![
        GraphParameter {
            name: "x".into(),
            param_type: Some("int".into()),
            default_value: None,
        },
        GraphParameter {
            name: "s".into(),
            param_type: Some("String".into()),
            default_value: Some("\"hi\"".into()),
        },
    ];
    let plain = Node::new(NodeType::File, "/repo/src/sub/service.java");

    let tmp = TempDir::new().unwrap();
    let base_path = tmp.path().join("base.bin");
    let expected_digest =
        write_columnar_from_nodes_edges(vec![rich, plain], vec![], &base_path).unwrap();

    let file = std::fs::File::open(&base_path).unwrap();
    // SAFETY: test file is read-only; mapping covers the written snapshot bytes only.
    let mmap = Arc::new(unsafe { Mmap::map(&file).unwrap() });
    let base = ColumnarGraphMmap::open(mmap).unwrap();

    assert!(
        split_v3_extension_slices(base.extension_bytes_at(0).unwrap().unwrap()).is_some(),
        "v3 extension must take zero-decode fast slice path"
    );
    let out_path = tmp.path().join("compacted.bin");
    let scratch_dir = tmp.path().join("scratch");
    let stats = GraphCompactor::new(&base, DeltaSegment::default())
        .compact_to_path(&out_path, &scratch_dir)
        .unwrap();
    assert_eq!(stats.content_digest, expected_digest);

    // Also verify repo-relative multi-segment invalidation drops `/repo/src/sub/service.java`.
    let mut delta = DeltaSegment::new();
    delta.invalidate_file("src/sub/service.java");
    let out2 = tmp.path().join("compacted2.bin");
    let stats2 = GraphCompactor::new(&base, delta)
        .compact_to_path(&out2, &scratch_dir)
        .unwrap();
    assert_eq!(stats2.nodes_dropped, 2);
    assert_eq!(stats2.nodes_kept, 0);
}

#[test]
fn v4_legacy_edge_row_snapshot_still_readable() {
    let mut a = Node::new(NodeType::Function, "alpha").with_file_path("a.rs");
    let mut b = Node::new(NodeType::Function, "beta").with_file_path("b.rs");
    if a.id > b.id {
        std::mem::swap(&mut a.id, &mut b.id);
    }
    let edge =
        Edge::new(a.id, b.id, EdgeType::Calls).with_property("call_site_line".into(), "77".into());

    let mut hasher = blake3::Hasher::new();
    let mut strings = StringPool::new();
    let mut extensions_blob = Vec::new();
    let mut name_index = HashMap::new();
    let mut type_index = HashMap::new();
    let mut node_rows = Vec::new();
    let mut scratch = Vec::new();
    for node in [&a, &b] {
        append_node_columnar(
            node,
            &mut hasher,
            &mut strings,
            &mut extensions_blob,
            &mut name_index,
            &mut type_index,
            &mut node_rows,
            &mut scratch,
        )
        .unwrap();
    }
    hasher.update(&edge_digest_bytes(&edge).unwrap());
    let digest = hasher.finalize().to_hex().to_string();

    let edge_row = EdgeRow {
        from: *edge.from.as_bytes(),
        to: *edge.to.as_bytes(),
        edge_type: edge_type_to_u8(edge.edge_type),
        _pad: encode_edge_pad(&edge),
    };
    let name_index_bytes = bincode::serialize(&name_index).unwrap();
    let type_index_bytes = bincode::serialize(&type_index).unwrap();
    let offset_nodes =
        HEADER_SIZE as u64 + 8 + name_index_bytes.len() as u64 + 8 + type_index_bytes.len() as u64;
    let offset_edges = offset_nodes + (node_rows.len() * NODE_ROW_SIZE) as u64;
    let offset_strings = offset_edges + EDGE_ROW_SIZE as u64;
    let offset_strings_len = strings.bytes.len() as u64;
    let offset_extensions = offset_strings + offset_strings_len;

    let mut digest_bytes = [0u8; 64];
    digest_bytes[..digest.len()].copy_from_slice(digest.as_bytes());

    let mut raw = Vec::new();
    raw.extend_from_slice(&SNAPSHOT_MAGIC);
    raw.extend_from_slice(&4u32.to_le_bytes());
    raw.extend_from_slice(&crate::schema::GRAPH_SCHEMA_VERSION.to_le_bytes());
    raw.extend_from_slice(&2u64.to_le_bytes());
    raw.extend_from_slice(&1u64.to_le_bytes());
    raw.extend_from_slice(&digest_bytes);
    raw.extend_from_slice(&offset_nodes.to_le_bytes());
    raw.extend_from_slice(&offset_edges.to_le_bytes());
    raw.extend_from_slice(&offset_strings.to_le_bytes());
    raw.extend_from_slice(&offset_strings_len.to_le_bytes());
    raw.extend_from_slice(&[0u8; 4]);
    raw.extend_from_slice(&offset_extensions.to_le_bytes());
    raw.extend_from_slice(&(name_index_bytes.len() as u64).to_le_bytes());
    raw.extend_from_slice(&name_index_bytes);
    raw.extend_from_slice(&(type_index_bytes.len() as u64).to_le_bytes());
    raw.extend_from_slice(&type_index_bytes);
    for r in &node_rows {
        raw.extend_from_slice(&encode_node_row(r));
    }
    raw.extend_from_slice(&encode_edge_row(&edge_row));
    raw.extend_from_slice(&strings.bytes);
    raw.extend_from_slice(&extensions_blob);

    let tmp = TempDir::new().unwrap();
    let path = tmp.path().join("v4.bin");
    std::fs::write(&path, raw).unwrap();

    let file = std::fs::File::open(&path).unwrap();
    // SAFETY: test file is read-only.
    let mmap = Arc::new(unsafe { Mmap::map(&file).unwrap() });
    let col = ColumnarGraphMmap::open(mmap).unwrap();
    assert_eq!(col.format_version(), 4);
    assert!(col.csr().is_none());
    assert_eq!(col.edge_at(0).unwrap(), (a.id, b.id, EdgeType::Calls));
    let prepared = col.to_prepared().unwrap();
    assert_eq!(
        prepared.edges[0]
            .properties
            .get("call_site_line")
            .map(String::as_str),
        Some("77")
    );
}

#[test]
fn v5_csr_zero_copy_and_sparse_pad_round_trip() {
    let a = Node::new(NodeType::Function, "alpha").with_file_path("a.rs");
    let b = Node::new(NodeType::Function, "beta").with_file_path("b.rs");
    let f = Node::new(NodeType::File, "a.rs").with_file_path("a.rs");
    let call =
        Edge::new(a.id, b.id, EdgeType::Calls).with_property("call_site_line".into(), "42".into());
    let cochange = Edge::new(f.id, a.id, EdgeType::CoChangesWith)
        .with_property("cochange_count".into(), "7".into())
        .with_property("jaccard".into(), "0.2500".into());

    let tmp = TempDir::new().unwrap();
    let path = tmp.path().join("v5.bin");
    write_columnar_from_nodes_edges(
        vec![a.clone(), b.clone(), f.clone()],
        vec![call, cochange],
        &path,
    )
    .unwrap();

    let file = std::fs::File::open(&path).unwrap();
    // SAFETY: test file is read-only.
    let mmap = Arc::new(unsafe { Mmap::map(&file).unwrap() });
    let col = ColumnarGraphMmap::open(mmap).unwrap();
    assert_eq!(col.format_version(), 5);
    let csr = col.csr().expect("v5 snapshot must expose zero-copy CSR");
    let a_idx = col.find_node_index(a.id).unwrap() as u32;
    let b_idx = col.find_node_index(b.id).unwrap() as u32;
    assert_eq!(csr.out_neighbors_of_type(a_idx, EdgeType::Calls), &[b_idx]);
    assert_eq!(csr.in_neighbors_of_type(b_idx, EdgeType::Calls), &[a_idx]);

    let prepared = col.to_prepared().unwrap();
    let restored_call = prepared
        .edges
        .iter()
        .find(|e| e.edge_type == EdgeType::Calls)
        .unwrap();
    assert_eq!(
        restored_call
            .properties
            .get("call_site_line")
            .map(String::as_str),
        Some("42")
    );
    let restored_cc = prepared
        .edges
        .iter()
        .find(|e| e.edge_type == EdgeType::CoChangesWith)
        .unwrap();
    assert_eq!(
        restored_cc
            .properties
            .get("cochange_count")
            .map(String::as_str),
        Some("7")
    );
    assert_eq!(
        restored_cc.properties.get("jaccard").map(String::as_str),
        Some("0.2500")
    );
}

fn encode_edge_row(row: &EdgeRow) -> [u8; EDGE_ROW_SIZE] {
    let mut buf = [0u8; EDGE_ROW_SIZE];
    buf[0..16].copy_from_slice(&row.from);
    buf[16..32].copy_from_slice(&row.to);
    buf[32] = row.edge_type;
    buf[33..40].copy_from_slice(&row._pad);
    buf
}

#[allow(clippy::too_many_arguments)]
fn write_columnar_assembled(
    path: &Path,
    node_rows: &[NodeRow],
    edge_rows: &[EdgeRow],
    strings: &StringPool,
    extensions_blob: &[u8],
    name_index: &HashMap<String, Vec<Uuid>>,
    type_index: &HashMap<NodeType, Vec<Uuid>>,
    content_digest: &str,
) -> Result<()> {
    let mut indexed_edges = Vec::with_capacity(edge_rows.len());
    let mut cached_from: Option<([u8; 16], u32)> = None;
    for row in edge_rows {
        let src = match cached_from {
            Some((prev, idx)) if prev == row.from => idx,
            _ => {
                let Some(idx) = find_node_row_index(node_rows, &row.from) else {
                    continue;
                };
                cached_from = Some((row.from, idx));
                idx
            }
        };
        let Some(dst) = find_node_row_index(node_rows, &row.to) else {
            continue;
        };
        indexed_edges.push((src, dst, row.edge_type, row._pad));
    }
    let (csr, sparse_pads) =
        CodeGraphCsr::from_indexed_edges_with_pads(node_rows.len(), &indexed_edges);
    write_columnar_assembled_csr(
        path,
        node_rows,
        &csr,
        &sparse_pads,
        strings,
        extensions_blob,
        name_index,
        type_index,
        content_digest,
    )
}

#[test]
fn count_nodes_by_type_masks_visibility_and_declaration_bits() {
    let mut b = MemoryBackend::new();
    let mut pub_fn = Node::new(NodeType::Function, "pub_fn").with_file_path("src/a.rs");
    pub_fn.visibility = rgctl_plugin_api::SymbolVisibility::Public;
    let mut priv_decl = Node::new(NodeType::Function, "priv_decl").with_file_path("src/a.rs");
    priv_decl.visibility = rgctl_plugin_api::SymbolVisibility::Private;
    priv_decl
        .properties
        .insert("callable_role".into(), "declaration".into());
    let plain_fn = Node::new(NodeType::Function, "plain_fn").with_file_path("src/a.rs");
    b.insert_node(pub_fn).unwrap();
    b.insert_node(priv_decl).unwrap();
    b.insert_node(plain_fn).unwrap();

    let tmp = TempDir::new().unwrap();
    let snap_path = tmp.path().join("graph.snapshot.bin");
    write_columnar_from_backend(&b, &snap_path).unwrap();

    // Streaming atomic write must not leave sibling temp files behind.
    let entries: Vec<_> = std::fs::read_dir(tmp.path())
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(entries, vec!["graph.snapshot.bin"]);

    let store = crate::snapshot::SnapshotNodeStore::open(&snap_path).unwrap();
    assert_eq!(store.count_nodes_by_type(NodeType::Function).unwrap(), 3);
}

#[test]
fn cst_archive_over_u16_max_anchors_keeps_string_table_intact() {
    let tmp = TempDir::new().unwrap();
    let archive_path = tmp.path().join("cst.archive.bin");
    let mut writer = crate::cst_archive::CstArchiveWriter::new();
    let oversized_anchors: Vec<(u32, u32)> = (0..70_000u32).map(|i| (i, i)).collect();
    writer.push_file(crate::cst_archive::CstFileColumns {
        file_path: "src/huge.rs".into(),
        lang_id: 1,
        flags: 0,
        bp_bits: vec![0b10],
        bp_bit_len: 2,
        kind_ids: vec![1],
        rel_delta_and_width: vec![1],
        graph_anchors: oversized_anchors,
    });
    writer.write_to_path(&archive_path).unwrap();

    let reader = crate::cst_archive::CstArchiveReader::open(&archive_path).unwrap();
    assert_eq!(reader.file_count(), 1);
    assert_eq!(reader.file_path_at(0).unwrap(), "src/huge.rs");
    assert_eq!(reader.find_file("src/huge.rs").unwrap(), Some(0));
    // Verify high-bit usize index does not truncate via `idx as u32` to 0.
    let huge_idx = (1usize << 32) | 0;
    assert!(reader.dir_entry(huge_idx).is_err());
}

#[test]
fn memory_backend_overwrite_reindexes_and_concurrent_read_mutate_never_deadlocks() {
    use crate::backend::GraphBackend;
    use std::thread;

    let mut b = MemoryBackend::new();
    let id = Uuid::new_v4();
    let mut v1 = Node::new(NodeType::Function, "old_name").with_file_path("src/a.rs");
    v1.id = id;
    v1.labels.push("v1".into());
    b.insert_node(v1).unwrap();

    // Overwrite same UUID via insert_node -> old secondary indexes must be removed.
    let mut v2 = Node::new(NodeType::Function, "new_name").with_file_path("src/a.rs");
    v2.id = id;
    v2.labels.push("v2".into());
    b.insert_node(v2).unwrap();
    assert!(b.find_nodes_by_name("old_name").unwrap().is_empty());
    assert_eq!(b.find_nodes_by_name("new_name").unwrap().len(), 1);
    assert!(b.find_nodes_by_label("v1").unwrap().is_empty());
    assert_eq!(b.find_nodes_by_label("v2").unwrap().len(), 1);

    // Overwrite same UUID via insert_nodes_batch -> old name removed, no duplicates.
    let mut v3 = Node::new(NodeType::Function, "batch_name").with_file_path("src/a.rs");
    v3.id = id;
    b.insert_nodes_batch(vec![v3]).unwrap();
    assert!(b.find_nodes_by_name("new_name").unwrap().is_empty());
    assert_eq!(b.find_nodes_by_name("batch_name").unwrap().len(), 1);
    assert_eq!(b.find_nodes_by_type(NodeType::Function).unwrap().len(), 1);

    // Concurrent read + mutate stress test verifying zero AB-BA deadlocks.
    let reader = b.clone();
    let edge_reader = b.clone();
    let mut writer = b.clone();
    let t_read = thread::spawn(move || {
        for _ in 0..200 {
            let _ = reader.find_nodes_by_name("worker");
            let _ = reader.find_nodes_by_type(NodeType::Function);
            let _ = reader.find_nodes_by_label("hot");
            let _ = reader.find_nodes_by_property("k", "v");
        }
    });
    let t_edge = thread::spawn(move || {
        for _ in 0..200 {
            let _ = edge_reader.find_edges_by_type(EdgeType::Calls);
        }
    });
    let t_write = thread::spawn(move || {
        for i in 0..50 {
            let mut n = Node::new(NodeType::Function, "worker").with_file_path("src/churn.rs");
            n.labels.push("hot".into());
            n.properties.insert("k".into(), "v".into());
            let nid = n.id;
            writer.insert_node(n).unwrap();
            writer
                .insert_edges_batch(vec![Edge::new(id, nid, EdgeType::Calls)])
                .unwrap();
            if i % 5 == 0 {
                let _ = writer.remove_nodes_for_file("src/churn.rs").unwrap();
            }
        }
    });
    t_read.join().unwrap();
    t_edge.join().unwrap();
    t_write.join().unwrap();
}
