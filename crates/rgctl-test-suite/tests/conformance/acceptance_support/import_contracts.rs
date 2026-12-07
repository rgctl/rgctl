//! Shared import acceptance checks use native source facts and the real find path.
use super::*;

pub(super) fn call_facts_in_span<'a>(
    graph: &'a AcceptanceGraph,
    file: &str,
    start: usize,
    end: usize,
) -> Vec<&'a rgctl_plugin_api::Relation> {
    graph
        .extractions
        .iter()
        .filter(|extraction| extraction.path.ends_with(file))
        .flat_map(|extraction| {
            extraction.relations.iter().filter(move |relation| {
                relation.relation_type == rgctl_plugin_api::RelationType::Calls
                    && native_call_span(extraction, relation)
                        .is_some_and(|(a, b)| start <= a && a < b && b <= end)
            })
        })
        .collect()
}

/// Both queries must return the same source binding through the public find engine.
/// Merely carrying an original spelling in unused metadata does not satisfy this.
pub(super) fn assert_import_binding_search(
    nodes: &[Node],
    edges: &[Edge],
    binding: &Node,
    alias: &str,
    original: &str,
) {
    let temporary = tempfile::tempdir().expect("import query snapshot directory");
    let path = temporary.path().join("imports.bin");
    rgctl_graph::write_columnar_from_nodes_edges(nodes.to_vec(), edges.to_vec(), &path)
        .expect("write actual acceptance graph");
    let store = rgctl_graph::SnapshotNodeStore::open(&path).expect("open import graph");
    let query = rgctl_graph::StructuredQuery::new(&store);
    let filters = rgctl_graph::QueryFilters {
        exact: true,
        ..Default::default()
    };
    for spelling in [alias, original] {
        let result = query
            .find(Some(spelling), &filters)
            .expect("find import spelling");
        assert!(
            result
                .entities
                .iter()
                .any(|row| row.id == binding.id.to_string()),
            "{spelling:?} must find actual binding {}: {result:?}",
            binding.id
        );
    }
}

pub(super) fn assert_import_binding_use(edges: &[Edge], caller: &Node, binding: &Node) {
    assert!(
        edges.iter().any(|edge| edge.edge_type == EdgeType::Uses
            && edge.from == caller.id
            && edge.to == binding.id),
        "expected import binding usage {} -> {}",
        caller.id,
        binding.id
    );
    assert!(
        !edges
            .iter()
            .any(|edge| edge.edge_type == EdgeType::Calls && edge.to == binding.id),
        "import bindings are not callable declaration nodes"
    );
}
