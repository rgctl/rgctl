//! Globally pooled C include references, distinct from physical declarations.
use super::*;
use std::sync::LazyLock;

static INCLUDE_REFERENCE_NAMESPACE: LazyLock<Uuid> = LazyLock::new(|| {
    Uuid::new_v5(
        &rgctl_graph::stable_key::NAMESPACE_RGCTL,
        b"c-include-reference",
    )
});

/// Preserve the existing include-pool equivalence: one normalized include name
/// across translation units, rather than one declaration per occurrence.
pub(super) fn pool_key(symbol: &Symbol) -> Option<&str> {
    (symbol.symbol_type == SymbolType::Import
        && symbol.metadata.get("kind").and_then(|value| value.as_str()) == Some("include"))
    .then_some(symbol.name.as_str())
}

fn reference_id(key: &str) -> Uuid {
    Uuid::new_v5(&INCLUDE_REFERENCE_NAMESPACE, key.as_bytes())
}

/// Called by the same canonical builder used by extraction workers and fallback.
/// Native Symbols retain their physical occurrence locations; the pooled graph
/// reference cannot inherit an arbitrary first-arriving source anchor.
pub(super) fn canonicalize_reference(symbol: &Symbol, node: &mut Node) {
    let Some(key) = pool_key(symbol) else { return };
    node.id = reference_id(key);
    node.node_type = NodeType::Import;
    if node.name.as_str() != key {
        node.name = key.into();
    }
    node.qualified_name = None;
    node.signature = None;
    node.return_type = None;
    node.parameters.clear();
    node.labels.clear();
    node.visibility = rgctl_plugin_api::SymbolVisibility::Unknown;
    // These properties describe the pooled C-preprocessor reference family,
    // rather than whichever native C/C++ occurrence happened to arrive first.
    // In particular, declaration discriminators and source metadata cannot
    // become canonical identity or snapshot provenance for this reference.
    node.properties.retain(|name, value| {
        (name == "kind" && value.as_str() == "include")
            || (name == "language" && value.as_str() == "c")
    });
    if !node.properties.contains_key("kind") {
        node.properties.insert("kind".into(), "include".into());
    }
    if !node.properties.contains_key("language") {
        node.properties.insert("language".into(), "c".into());
    }
    node.file_path = None;
    node.start_line = None;
    node.end_line = None;
    node.start_byte = None;
    node.end_byte = None;
    node.name_rel_offset = None;
    node.name_token_len = None;
    node.name_span_overflow = None;
    node.code_hash = None;
    node.token_bloom = None;
}

impl GraphBuilder {
    pub(super) fn add_pooled_include_reference(
        &mut self,
        symbol: &Symbol,
        file_id: Uuid,
        prep: Option<&SymbolPass1Prep>,
        encoded_arena: Option<&[u8]>,
    ) -> Uuid {
        let key = pool_key(symbol).expect("include reference");
        // This is only an internal lookup partition, never a physical node path.
        let partition = self.intern_file("c_include");
        if let Some(id) = self.get_symbol_id(partition, key, NodeType::Import) {
            self.index_source_import_binding(symbol, id);
            self.add_edge(file_id, id, EdgeType::Uses);
            return id;
        }
        let id = reference_id(key);
        let encoded = prep.zip(encoded_arena).and_then(|(prep, arena)| {
            if prep.node_id != Some(id) {
                return None;
            }
            let (offset, length) = prep.encoded_node_range?;
            let start = offset as usize;
            let end = start.checked_add(length as usize)?;
            arena.get(start..end)
        });
        if let (Some(spill), Some(bytes)) = (self.spill.as_mut(), encoded) {
            // The worker serialized the same canonical fileless reference. Do
            // not use the declaration helper that records a source line span.
            self.node_types.insert(id, NodeType::Import);
            if let Err(error) = spill.append_node_preencoded(id, bytes) {
                self.spill_error = Some(error.to_string());
            } else {
                self.spilled_nodes += 1;
            }
        } else {
            let node = build_node_from_symbol(symbol, None, None, None, prep, None);
            // A shared reference has no exclusive source-file ownership in the
            // file tracker. Its source endpoints are the Uses relations below.
            self.node_types.insert(id, NodeType::Import);
            if let Some(spill) = self.spill.as_mut() {
                if let Err(error) = spill.append_node(&node) {
                    self.spill_error = Some(error.to_string());
                } else {
                    self.spilled_nodes += 1;
                }
            } else {
                if !self.node_index_by_id.is_empty() {
                    self.node_index_by_id.insert(id, self.nodes.len());
                }
                self.nodes.push(node);
            }
        }
        self.index_symbol_resolution_parts(key, key, None, id, false, false, false);
        self.symbol_index
            .insert((partition, key.into(), NodeType::Import), id);
        self.index_source_import_binding(symbol, id);
        self.add_edge(file_id, id, EdgeType::Uses);
        id
    }
}
