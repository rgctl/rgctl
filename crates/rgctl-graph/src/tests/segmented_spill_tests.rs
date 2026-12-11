use super::*;
use crate::schema::EdgeType;
use crate::write_columnar_from_nodes_edges;
use tempfile::TempDir;

#[test]
fn spill_compile_digest_matches_vec_path() {
    let a = Node::new(NodeType::Function, "a");
    let b = Node::new(NodeType::Function, "b");
    let a_id = a.id;
    let b_id = b.id;
    let e1 = Edge::new(a_id, b_id, EdgeType::Calls);
    let e2 = Edge::new(b_id, a_id, EdgeType::Calls);

    let tmp = TempDir::new().unwrap();
    let mut spill = SegmentedSpill::create(tmp.path().join("spill")).unwrap();
    // Append out of order to exercise sort.
    spill.append_node(&b).unwrap();
    spill.append_node(&a).unwrap();
    spill.append_edge(&e2).unwrap();
    spill.append_edge(&e1).unwrap();
    let finished = spill.finish().unwrap();

    let path_spill = tmp.path().join("from_spill.bin");
    let path_vecs = tmp.path().join("from_vecs.bin");
    let d_spill = write_columnar_from_spill(finished, &path_spill).unwrap();
    let d_vecs = write_columnar_from_nodes_edges(vec![a, b], vec![e1, e2], &path_vecs).unwrap();
    assert_eq!(d_spill, d_vecs);
}

#[test]
fn garbage_ascii_length_prefix_is_error_not_abort() {
    // 4051096950100079460 == little-endian ASCII "d3be6c88" (hex digest fragment).
    let mut bytes = vec![0u8; NODE_KEY_LEN];
    bytes.extend_from_slice(b"d3be6c88");
    let err = read_one_record(&mut bytes.as_slice(), NODE_KEY_LEN).unwrap_err();
    let msg = err.to_string();
    assert!(
        msg.contains("corrupt length prefix") || msg.contains("exceeds"),
        "{msg}"
    );
}

#[test]
fn truncated_spill_reports_record_index() {
    let mut bytes = vec![0u8; NODE_KEY_LEN];
    bytes.extend_from_slice(&8u64.to_le_bytes());
    bytes.extend_from_slice(&[1, 2, 3]); // short blob
    let err = read_one_record_at(&mut bytes.as_slice(), NODE_KEY_LEN, "node", 0, 1).unwrap_err();
    let msg = err.to_string();
    assert!(msg.contains("truncated"), "{msg}");
}

#[test]
fn arena_chunked_spill_matches_vec_digest_with_duplicates_and_dangling_edges() {
    let mut nodes = Vec::new();
    for i in 0..320usize {
        let n = Node::new(NodeType::Function, format!("fn_{i}"))
            .with_file_path(format!("src/f_{}.rs", i % 16));
        nodes.push(n);
    }
    let mut edges = Vec::new();
    for i in 0..nodes.len() {
        let next = (i + 7) % nodes.len();
        edges.push(Edge::new(nodes[i].id, nodes[next].id, EdgeType::Calls));
    }
    let dangling = Edge::new(nodes[0].id, Uuid::new_v4(), EdgeType::Calls);

    let tmp = TempDir::new().unwrap();
    let mut spill = SegmentedSpill::create(tmp.path().join("spill")).unwrap();
    // Append in reverse + duplicates to exercise arena sort, parallel chunk decode, and dedup.
    for n in nodes.iter().rev() {
        spill.append_node(n).unwrap();
    }
    spill.append_node(&nodes[0]).unwrap();
    for e in edges.iter().rev() {
        spill.append_edge(e).unwrap();
    }
    spill.append_edge(&edges[0]).unwrap();
    spill.append_edge(&dangling).unwrap();
    let finished = spill.finish().unwrap();

    let path_spill = tmp.path().join("from_spill.bin");
    let path_vecs = tmp.path().join("from_vecs.bin");
    let d_spill = write_columnar_from_spill(finished, &path_spill).unwrap();
    let d_vecs = write_columnar_from_nodes_edges(nodes, edges, &path_vecs).unwrap();
    assert_eq!(d_spill, d_vecs);
}

/// An edge property must survive a spill, and must not move the digest.
///
/// Before the fix the spill wrote only the topology-only canonical edge,
/// so this asserted `None`: `call_site_line` -- and every other edge
/// property -- vanished on any graph large enough to spill.
#[test]
fn spill_preserves_call_site_line_without_changing_digest() {
    use crate::SnapshotNodeStore;

    let dir = TempDir::new().unwrap();
    let caller = Node::new(NodeType::Function, "caller");
    let callee = Node::new(NodeType::Function, "callee");

    let plain = Edge::new(caller.id, callee.id, EdgeType::Calls);
    let annotated = Edge::new(caller.id, callee.id, EdgeType::Calls)
        .with_property("call_site_line".into(), "4242".into());

    let write = |edge: &Edge, name: &str| -> String {
        let mut spill = SegmentedSpill::create(dir.path().join(name)).unwrap();
        spill.append_node(&caller).unwrap();
        spill.append_node(&callee).unwrap();
        spill.append_edge(edge).unwrap();
        write_columnar_from_spill(
            spill.finish().unwrap(),
            &dir.path().join(format!("{name}.bin")),
        )
        .unwrap()
    };

    let plain_digest = write(&plain, "plain");
    let annotated_digest = write(&annotated, "annotated");

    // The content digest is topology-only, so a property must not move it.
    assert_eq!(
        plain_digest, annotated_digest,
        "edge properties must not change the content digest"
    );

    let store = SnapshotNodeStore::open(&dir.path().join("annotated.bin")).unwrap();
    let edges = store.prepared().unwrap().edges;
    assert_eq!(edges.len(), 1);
    assert_eq!(
        edges[0]
            .properties
            .get("call_site_line")
            .map(String::as_str),
        Some("4242"),
        "call_site_line must survive the spill round-trip"
    );
}

// ---- pad-in-key spill: determinism, dedup, and parity ------------------

fn fn_node(id: u128, name: &str) -> Node {
    let mut n = Node::new(NodeType::Function, name);
    n.id = Uuid::from_u128(id);
    n
}

fn call(from: &Node, to: &Node, line: Option<&str>) -> Edge {
    let e = Edge::new(from.id, to.id, EdgeType::Calls);
    match line {
        Some(l) => e.with_property("call_site_line".into(), l.into()),
        None => e,
    }
}

/// Spill `nodes` + `edges` in the given order, compile, and read the snapshot back
/// through the typed API. Returns `(digest, [(from, to, call_site_line)])` sorted.
fn spill_roundtrip(
    dir: &Path,
    name: &str,
    nodes: &[Node],
    edges: &[Edge],
) -> (String, Vec<(Uuid, Uuid, Option<String>)>) {
    use crate::SnapshotNodeStore;
    let mut spill = SegmentedSpill::create(dir.join(name)).unwrap();
    for n in nodes {
        spill.append_node(n).unwrap();
    }
    for e in edges {
        spill.append_edge(e).unwrap();
    }
    let out = dir.join(format!("{name}.bin"));
    let digest = write_columnar_from_spill(spill.finish().unwrap(), &out).unwrap();
    let store = SnapshotNodeStore::open(&out).unwrap();
    assert_eq!(store.content_digest().unwrap(), digest);
    let mut got: Vec<_> = store
        .prepared()
        .unwrap()
        .edges
        .into_iter()
        .map(|e| (e.from, e.to, e.properties.get("call_site_line").cloned()))
        .collect();
    got.sort();
    (digest, got)
}

/// P11: duplicate `(caller, callee, Calls)` edges with different lines must yield one
/// edge, the same digest, and the same surviving `call_site_line` regardless of
/// insertion order. A pad-less duplicate must never shadow a real line.
#[test]
fn spill_duplicate_calls_pick_same_line_in_any_order() {
    let dir = TempDir::new().unwrap();
    let caller = fn_node(1, "caller");
    let callee = fn_node(2, "callee");
    let nodes = [caller.clone(), callee.clone()];
    let topology_digest = spill_roundtrip(
        dir.path(),
        "topology",
        &nodes,
        &[call(&caller, &callee, None)],
    )
    .0;

    // (first, second, expected survivor). The survivor is the smallest non-zero
    // line (the first call site). 10 vs 256 pins numeric, not byte, order: the pad
    // is little-endian, so 256 = [0x00, 0x01] sorts before 10 = [0x0a, 0x00].
    let cases: [(Option<&str>, Option<&str>, Option<&str>); 5] = [
        (Some("10"), Some("50"), Some("10")),
        (None, Some("42"), Some("42")),
        (Some("10"), Some("256"), Some("10")),
        (Some("7"), Some("7"), Some("7")),
        (None, None, None),
    ];
    for (i, (a, b, want)) in cases.into_iter().enumerate() {
        let fwd = spill_roundtrip(
            dir.path(),
            &format!("fwd{i}"),
            &nodes,
            &[call(&caller, &callee, a), call(&caller, &callee, b)],
        );
        let rev = spill_roundtrip(
            dir.path(),
            &format!("rev{i}"),
            &nodes,
            &[call(&caller, &callee, b), call(&caller, &callee, a)],
        );
        assert_eq!(fwd, rev, "case {i}: insertion order must not matter");
        assert_eq!(
            fwd.0, topology_digest,
            "case {i}: lines must not move digest"
        );
        assert_eq!(
            fwd.1,
            vec![(caller.id, callee.id, want.map(str::to_string))],
            "case {i}: one deduplicated edge with the expected line"
        );
    }
}

/// The spill, in-memory backend, and prepared writers must agree on topology digest
/// and on which duplicate's line survives.
#[test]
fn spill_matches_in_memory_writers_for_duplicate_calls() {
    use crate::SnapshotNodeStore;
    use crate::backend::{GraphBackend, MemoryBackend};
    use crate::snapshot::PreparedGraphSnapshot;

    let dir = TempDir::new().unwrap();
    let a = fn_node(1, "a");
    let b = fn_node(2, "b");
    let c = fn_node(3, "c");
    let nodes = vec![a.clone(), b.clone(), c.clone()];
    let edges = vec![
        call(&a, &b, None),
        call(&a, &b, Some("42")),
        call(&a, &c, Some("10")),
        call(&a, &c, Some("256")),
        call(&b, &c, Some("70000")), // clamps to u16::MAX
    ];
    let (spill_digest, spill_edges) = spill_roundtrip(dir.path(), "spill", &nodes, &edges);

    let read = |path: &Path| {
        let store = SnapshotNodeStore::open(path).unwrap();
        let digest = store.content_digest().unwrap().to_string();
        let mut got: Vec<_> = store
            .prepared()
            .unwrap()
            .edges
            .into_iter()
            .map(|e| (e.from, e.to, e.properties.get("call_site_line").cloned()))
            .collect();
        got.sort();
        (digest, got)
    };

    let vecs_path = dir.path().join("vecs.bin");
    let mut rev = edges.clone();
    rev.reverse();
    write_columnar_from_nodes_edges(nodes.clone(), rev, &vecs_path).unwrap();

    let mut backend = MemoryBackend::new();
    for n in &nodes {
        backend.insert_node(n.clone()).unwrap();
    }
    for e in &edges {
        backend.insert_edge(e.clone()).unwrap();
    }
    let backend_path = dir.path().join("backend.bin");
    crate::write_columnar_from_backend(&backend, &backend_path).unwrap();
    let prepared_path = dir.path().join("prepared.bin");
    PreparedGraphSnapshot::from_backend(&backend)
        .unwrap()
        .write_columnar_to_path(&prepared_path)
        .unwrap();

    let expected = vec![
        (a.id, b.id, Some("42".to_string())),
        (a.id, c.id, Some("10".to_string())),
        (b.id, c.id, Some(u16::MAX.to_string())),
    ];
    assert_eq!(spill_edges, expected);
    for path in [&vecs_path, &backend_path] {
        assert_eq!(
            read(path),
            (spill_digest.clone(), expected.clone()),
            "{path:?} must match the spill"
        );
    }
    // `PreparedGraphSnapshot` carries its own (whole-graph bincode) digest, so only
    // the surviving edges are comparable there.
    assert_eq!(
        read(&prepared_path).1,
        expected,
        "prepared writer must match"
    );
}

/// A duplicate group whose endpoint is missing is dropped whole; its pads must not
/// leak into the previously emitted (unrelated) edge.
#[test]
fn spill_dangling_duplicate_group_does_not_touch_previous_edge() {
    let dir = TempDir::new().unwrap();
    let a = fn_node(1, "a");
    let b = fn_node(2, "b");
    let missing = fn_node(3, "missing"); // never appended as a node
    // Key order: (a, b) < (a, missing), so the dangling group follows the kept edge.
    let (_, got) = spill_roundtrip(
        dir.path(),
        "dangling",
        &[a.clone(), b.clone()],
        &[
            call(&a, &b, None),
            call(&a, &missing, None),
            call(&a, &missing, Some("42")),
        ],
    );
    assert_eq!(got, vec![(a.id, b.id, None)]);
}

/// Incremental compaction reads spills via `materialize_sorted_graph`; it must
/// restore pad properties from the key (the blob is topology-only).
#[test]
fn materialize_sorted_graph_restores_pad_properties() {
    let dir = TempDir::new().unwrap();
    let a = fn_node(1, "a");
    let b = fn_node(2, "b");
    let mut spill = SegmentedSpill::create(dir.path().join("m")).unwrap();
    spill.append_node(&a).unwrap();
    spill.append_node(&b).unwrap();
    spill.append_edge(&call(&a, &b, Some("42"))).unwrap();
    spill
        .append_edge(
            &Edge::new(a.id, b.id, EdgeType::CoChangesWith)
                .with_property("cochange_count".into(), "3".into())
                .with_property("jaccard".into(), "0.5000".into())
                .with_property("cross_repo".into(), "true".into()),
        )
        .unwrap();
    // Properties without a pad column are not carried (same as the snapshot).
    spill
        .append_edge(
            &Edge::new(b.id, a.id, EdgeType::Calls).with_property("callee".into(), "a".into()),
        )
        .unwrap();
    let finished = spill.finish().unwrap();
    let (_, edges) = materialize_sorted_graph(&finished).unwrap();
    let find = |from: Uuid, ty: EdgeType| {
        edges
            .iter()
            .find(|e| e.from == from && e.edge_type == ty)
            .unwrap()
    };
    assert_eq!(
        find(a.id, EdgeType::Calls).get_property("call_site_line"),
        Some("42")
    );
    let co = find(a.id, EdgeType::CoChangesWith);
    assert_eq!(co.get_property("cochange_count"), Some("3"));
    assert_eq!(co.get_property("jaccard"), Some("0.5000"));
    assert_eq!(co.get_property("cross_repo"), Some("true"));
    assert!(find(b.id, EdgeType::Calls).properties.is_empty());
}

/// The duplicate-pad merge is field by field and order-independent: earliest
/// non-zero line, `cross_repo` if any, larger co-change pair. Checked over every
/// permutation so no sort order can change the survivor.
#[test]
fn merge_edge_pads_is_fieldwise_and_order_independent() {
    let pad = |count: u16, jaccard: u16, cross: bool, line: u16| {
        let mut p = [0u8; 7];
        p[0..2].copy_from_slice(&count.to_le_bytes());
        p[2..4].copy_from_slice(&jaccard.to_le_bytes());
        p[4] = u8::from(cross);
        p[5..7].copy_from_slice(&line.to_le_bytes());
        p
    };
    let pads = [
        [0u8; 7],
        pad(0, 0, false, 256),
        pad(0, 0, true, 0),
        pad(3, 5_000, false, 10),
        pad(300, 100, false, 0),
    ];
    let expected = pad(300, 100, true, 10);
    let mut idx: Vec<usize> = (0..pads.len()).collect();
    // Heap's algorithm over all 120 permutations.
    fn permute(k: usize, idx: &mut Vec<usize>, out: &mut Vec<Vec<usize>>) {
        if k == 1 {
            out.push(idx.clone());
            return;
        }
        for i in 0..k {
            permute(k - 1, idx, out);
            let j = if k % 2 == 0 { i } else { 0 };
            idx.swap(j, k - 1);
        }
    }
    let mut perms = Vec::new();
    permute(idx.len(), &mut idx, &mut perms);
    assert_eq!(perms.len(), 120);
    for perm in perms {
        let merged = perm
            .iter()
            .fold([0u8; 7], |acc, &i| merge_edge_pads(acc, pads[i]));
        assert_eq!(merged, expected, "order {perm:?}");
    }
    // A zero pad never shadows real metadata, and merging with zero is identity.
    assert_eq!(merge_edge_pads(pads[3], [0u8; 7]), pads[3]);
    assert_eq!(merge_edge_pads([0u8; 7], pads[3]), pads[3]);
}

/// `call_site_line_pad` is the builder's allocation-free shortcut; it must encode
/// exactly what `encode_edge_pad` does for the equivalent property.
#[test]
fn call_site_line_pad_matches_encode_edge_pad() {
    let (a, b) = (Uuid::from_u128(1), Uuid::from_u128(2));
    for line in [0usize, 1, 10, 255, 256, 4242, 65_535, 65_536, 1 << 40] {
        let edge = Edge::new(a, b, EdgeType::Calls)
            .with_property("call_site_line".into(), line.to_string());
        let expected = if line > u32::MAX as usize {
            // `encode_edge_pad` parses `u32`; out-of-range strings encode no line,
            // while the builder clamps the numeric line. Both are valid; pin both.
            assert_eq!(encode_edge_pad(&edge), [0u8; 7]);
            let mut p = [0u8; 7];
            p[5..7].copy_from_slice(&u16::MAX.to_le_bytes());
            p
        } else {
            encode_edge_pad(&edge)
        };
        assert_eq!(call_site_line_pad(line), expected, "line {line}");
    }
}

/// P11 across the multi-run external merge: duplicates with different pads split
/// over many sort runs must produce byte-identical output to a single in-RAM sort.
#[test]
fn multi_run_edge_sort_is_byte_identical_to_single_run() {
    let dir = TempDir::new().unwrap();
    let pairs = 4_000u128;
    let mut spill = SegmentedSpill::create(dir.path().join("runs")).unwrap();
    // Interleave so each group's duplicates land in different runs.
    for pass in 0..3u128 {
        for i in (0..pairs).rev() {
            let from = Uuid::from_u128(i * 2 + 1);
            let to = Uuid::from_u128(i * 2 + 2);
            let pad = match pass {
                0 => [0u8; 7],
                1 => call_site_line_pad(((i * 7) % 65_000) as usize + 1),
                _ => call_site_line_pad(((i * 13) % 65_000) as usize + 1),
            };
            spill
                .append_edge_with_pad(from, to, EdgeType::Calls, pad)
                .unwrap();
        }
    }
    let finished = spill.finish().unwrap();
    let count = finished.edge_count();
    assert!(count >= 10_000, "must take the multi-run path");
    let input = finished.dir().join("edges.seg");
    let single = dir.path().join("single.seg");
    let multi = dir.path().join("multi.seg");
    external_sort_records(&input, &single, EDGE_KEY_LEN, usize::MAX, count).unwrap();
    // ~64 KiB runs => dozens of runs through the k-way merge.
    external_sort_records(&input, &multi, EDGE_KEY_LEN, 64 * 1024, count).unwrap();
    let run_files = fs::read_dir(dir.path())
        .unwrap()
        .filter(|e| {
            e.as_ref()
                .unwrap()
                .file_name()
                .to_string_lossy()
                .starts_with("multi-")
        })
        .count();
    assert_eq!(run_files, 0, "run files are cleaned up after merge");
    assert_eq!(fs::read(&single).unwrap(), fs::read(&multi).unwrap());
}

fn read_one_record<R: Read>(reader: &mut R, key_len: usize) -> Result<SpillRecord> {
    read_record_or_eof(reader, key_len)?.ok_or_else(|| {
        Error::IoError(std::io::Error::new(
            ErrorKind::UnexpectedEof,
            "spill: unexpected end of records",
        ))
    })
}
