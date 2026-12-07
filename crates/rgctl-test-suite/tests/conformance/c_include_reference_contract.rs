//! C include references preserve complete provenance and deterministic identity.
use rgctl_extraction::{Extractor, FileExtraction, GraphBuilder};
use rgctl_graph::schema::{Edge, EdgeType, Node, NodeType};
use rgctl_plugin_api::SymbolType;
use std::{collections::BTreeSet, path::Path, sync::Arc};

#[derive(Clone, Copy, Debug)]
enum Mode {
    MemoryFallback,
    MemoryPrepared,
    SpillFallback,
    SpillPrepared,
}
const MODES: [Mode; 4] = [
    Mode::MemoryFallback,
    Mode::MemoryPrepared,
    Mode::SpillFallback,
    Mode::SpillPrepared,
];
const A: &str = "/include-contract/a.c";
const B: &str = "/include-contract/b.c";
const SINGLE: &str = "#include \"shared.h\"\n";
const DOUBLE: &str = "#include \"shared.h\"\n#include \"shared.h\"\n";

struct Built {
    nodes: Vec<Node>,
    edges: Vec<Edge>,
    digest: String,
}

fn native_facts(extractor: &Extractor, duplicate: bool) -> Vec<FileExtraction> {
    [(A, SINGLE), (B, if duplicate { DOUBLE } else { SINGLE })]
        .into_iter()
        .map(|(file, source)| {
            let facts = extractor
                .extract_file_with_source(Path::new(file), source.as_bytes().to_vec())
                .unwrap();
            let includes: Vec<_> = facts
                .symbols
                .iter()
                .filter(|s| s.symbol_type == SymbolType::Import)
                .collect();
            assert_eq!(includes.len(), if file == B && duplicate { 2 } else { 1 });
            for include in includes {
                assert_eq!(include.name, "shared.h");
                assert_eq!(include.location.file, file);
                let range =
                    include.start_byte.unwrap() as usize..include.end_byte.unwrap() as usize;
                assert!(source[range].starts_with(r#"#include "shared.h""#));
            }
            facts
        })
        .collect()
}

fn build(order: [usize; 2], duplicate: bool, mode: Mode) -> Built {
    let extractor = Extractor::new(Arc::new(rgctl_languages::default_registry()));
    let mut files = native_facts(&extractor, duplicate);
    let prepared = matches!(mode, Mode::MemoryPrepared | Mode::SpillPrepared);
    for file in &mut files {
        if prepared {
            assert_eq!(file.symbol_preps.len(), file.symbols.len());
            assert!(!file.encoded_nodes_arena.is_empty());
            assert!(
                file.symbol_preps
                    .iter()
                    .any(|prep| prep.encoded_node_range.is_some())
            );
        } else {
            // Public populate_pass1 then takes the normal non-precomputed path.
            file.symbol_preps.clear();
            file.encoded_nodes_arena.clear();
        }
    }
    let scratch = tempfile::tempdir().unwrap();
    let spill = matches!(mode, Mode::SpillFallback | Mode::SpillPrepared);
    let mut builder = if spill {
        GraphBuilder::with_spill(scratch.path().join("segments")).unwrap()
    } else {
        GraphBuilder::new()
    };
    let mut tails = Vec::new();
    for index in order {
        tails.push(
            extractor
                .populate_pass1(&mut files[index], &mut builder)
                .unwrap(),
        );
    }
    builder.build_resolution_indexes();
    extractor.populate_pass2(&tails, &mut builder).unwrap();
    let snapshot = scratch.path().join("graph.snapshot.bin");
    if spill {
        let finished = builder.finish_spill().unwrap();
        let (nodes, edges) =
            rgctl_graph::segmented_spill::materialize_sorted_graph(&finished).unwrap();
        let digest = rgctl_graph::write_columnar_from_spill(finished, &snapshot).unwrap();
        Built {
            nodes,
            edges,
            digest,
        }
    } else {
        let (nodes, edges) = builder.into_graph();
        let digest = rgctl_graph::columnar_snapshot::write_columnar_from_nodes_edges(
            nodes.clone(),
            edges.clone(),
            &snapshot,
        )
        .unwrap();
        Built {
            nodes,
            edges,
            digest,
        }
    }
}

fn pooled_import(graph: &Built) -> &Node {
    let imports: Vec<_> = graph
        .nodes
        .iter()
        .filter(|n| n.node_type == NodeType::Import)
        .collect();
    assert_eq!(
        imports.len(),
        1,
        "pool include references across files and occurrences"
    );
    assert_eq!(imports[0].name.as_str(), "shared.h");
    imports[0]
}

fn uses_sources(graph: &Built) -> BTreeSet<String> {
    let import = pooled_import(graph);
    graph
        .edges
        .iter()
        .filter(|edge| edge.edge_type == EdgeType::Uses && edge.to == import.id)
        .map(|edge| {
            let source = graph
                .nodes
                .iter()
                .find(|node| node.id == edge.from)
                .unwrap();
            assert_eq!(source.node_type, NodeType::File);
            source.file_path.as_deref().unwrap().to_owned()
        })
        .collect()
}

#[test]
fn every_including_file_has_uses_even_the_first_and_only_occurrence() {
    for mode in MODES {
        for order in [[0, 1], [1, 0]] {
            let graph = build(order, false, mode);
            assert_eq!(
                uses_sources(&graph),
                BTreeSet::from([A.to_owned(), B.to_owned()]),
                "{mode:?}/{order:?}"
            );
            assert_eq!(
                graph
                    .edges
                    .iter()
                    .filter(|edge| edge.edge_type == EdgeType::Uses)
                    .map(|edge| (edge.from, edge.to))
                    .collect::<BTreeSet<_>>()
                    .len(),
                2
            );
        }
    }
}

#[test]
fn repeated_include_keeps_one_reference_and_the_same_file_endpoint_set() {
    for mode in MODES {
        for order in [[0, 1], [1, 0]] {
            let single = build(order, false, mode);
            let repeated = build(order, true, mode);
            assert_eq!(pooled_import(&single).id, pooled_import(&repeated).id);
            assert_eq!(
                uses_sources(&single),
                BTreeSet::from([A.to_owned(), B.to_owned()])
            );
            assert_eq!(uses_sources(&single), uses_sources(&repeated));
            // Full digests are intentionally not compared: b.c source bytes/hash changed.
        }
    }
}

#[test]
fn pooled_reference_has_no_arbitrary_source_declaration_anchor() {
    for mode in MODES {
        for order in [[0, 1], [1, 0]] {
            let graph = build(order, true, mode);
            let import = pooled_import(&graph);
            assert!(
                import.file_path.is_none(),
                "global include reference is not declared in the first including file"
            );
            assert!(import.start_line.is_none() && import.end_line.is_none());
            assert!(import.start_byte.is_none() && import.end_byte.is_none());
            assert!(
                import.name_rel_offset.is_none()
                    && import.name_token_len.is_none()
                    && import.name_span_overflow.is_none()
            );
            assert!(
                !graph
                    .edges
                    .iter()
                    .any(|edge| edge.edge_type == EdgeType::DefinedIn && edge.from == import.id)
            );
            assert!(
                !graph
                    .edges
                    .iter()
                    .any(|edge| edge.edge_type == EdgeType::Contains && edge.to == import.id)
            );
            assert!(
                !graph
                    .nodes
                    .iter()
                    .any(|node| node.node_type == NodeType::File
                        && node
                            .file_path
                            .as_deref()
                            .is_some_and(|path| path.ends_with("shared.h"))),
                "unavailable included file is not an invented physical file node"
            );
        }
    }
}

#[test]
fn identity_provenance_and_snapshot_digest_ignore_commit_order_and_encoding_path() {
    let baseline = build([0, 1], true, Mode::MemoryFallback);
    let expected_import = serde_json::to_value(pooled_import(&baseline)).unwrap();
    for mode in MODES {
        for order in [[0, 1], [1, 0]] {
            let graph = build(order, true, mode);
            assert_eq!(
                serde_json::to_value(pooled_import(&graph)).unwrap(),
                expected_import,
                "import identity/provenance changed for {mode:?}/{order:?}"
            );
            assert_eq!(
                uses_sources(&graph),
                BTreeSet::from([A.to_owned(), B.to_owned()])
            );
            assert_eq!(
                graph.digest, baseline.digest,
                "same sources must produce same canonical snapshot: {mode:?}/{order:?}"
            );
        }
    }
}
