//! Query-time projection of explicitly declared methodless structural contracts.

use crate::SnapshotNodeStore;
use crate::schema::{EdgeType, NodeType};
use rgctl_error::Result;
use std::collections::{HashMap, HashSet};
use uuid::Uuid;

fn is_owner(kind: NodeType) -> bool {
    matches!(
        kind,
        NodeType::Struct | NodeType::Class | NodeType::TypeAlias
    )
}

/// A compact membership index. The snapshot stores contract facts and parent
/// relationships, so ingestion and storage never enumerate the matching pairs.
#[derive(Default)]
pub struct SymbolicMembership {
    pub(crate) owners: HashMap<Uuid, String>,
    pub(crate) contracts: HashMap<Uuid, String>,
}

impl SymbolicMembership {
    /// Index all symbolic contracts and matching owners in the snapshot.
    pub fn build(store: &SnapshotNodeStore) -> Result<Self> {
        Self::build_for(store, None, None)
    }

    pub(crate) fn build_for(
        store: &SnapshotNodeStore,
        owner: Option<Uuid>,
        contract: Option<Uuid>,
    ) -> Result<Self> {
        let mut result = Self::default();
        let mut pending = HashMap::new();
        let mut observe_contract = |id, language: &str, parents: u32, builtin| {
            pending.insert(id, (parents, language.to_owned(), builtin));
        };
        if let Some(col) = store.columnar() {
            if let Some(id) = contract {
                let Some(row) = col.find_node_index(id) else {
                    return Ok(result);
                };
                if !col.node_has_symbolic_contract_at(row)? {
                    return Ok(result);
                }
            }
            for row in 0..col.node_count() {
                if col.node_has_symbolic_contract_at(row)?
                    && let (Some(language), Some(parents)) = (
                        col.node_property_str(row, "language")?,
                        col.node_property_str(row, "structural_contract_parents")?
                            .and_then(|count| count.parse().ok()),
                    )
                {
                    observe_contract(
                        col.node_id_at(row)?,
                        &language,
                        parents,
                        col.node_property_starts_with(row, "is_builtin", "true")?,
                    );
                }
            }
        } else {
            store.for_each_node_seq(|node| {
                if node.node_type == NodeType::Interface
                    && let (Some(language), Some(parents)) = (
                        node.get_property("language"),
                        node.get_property("structural_contract_parents")
                            .and_then(|count| count.parse().ok()),
                    )
                {
                    observe_contract(
                        node.id,
                        language,
                        parents,
                        node.get_property("is_builtin") == Some("true"),
                    );
                }
            })?;
        }

        if pending.is_empty() || contract.is_some_and(|id| !pending.contains_key(&id)) {
            return Ok(result);
        }

        let mut children = HashMap::<Uuid, Vec<Uuid>>::new();
        let mut parent_count = HashMap::<Uuid, u32>::new();
        let mut seen = HashSet::new();
        let mut observe_parent = |child, parent| {
            if let Some((_, child_language, _)) = pending.get(&child)
                && seen.insert((child, parent))
            {
                *parent_count.entry(child).or_default() += 1;
                if pending
                    .get(&parent)
                    .is_some_and(|(_, language, _)| child_language == language)
                {
                    children.entry(parent).or_default().push(child);
                }
            }
        };
        if let Some((col, csr)) = store
            .columnar()
            .and_then(|col| col.csr().map(|csr| (col, csr)))
        {
            for &child in pending.keys() {
                if let Some(row) = col.find_node_index(child) {
                    for &parent in csr.out_neighbors_of_type(row as u32, EdgeType::Extends) {
                        observe_parent(child, col.node_id_at(parent as usize)?);
                    }
                }
            }
        } else {
            store.for_each_edge(|child, parent, kind| {
                if kind == EdgeType::Extends {
                    observe_parent(child, parent);
                }
                Ok(())
            })?;
        }
        pending.retain(|child, (expected, _, _)| {
            parent_count.get(child).copied().unwrap_or(0) == *expected
        });
        let mut ready: Vec<_> = pending
            .iter()
            .filter_map(|(&id, (count, _, _))| (*count == 0).then_some(id))
            .collect();
        while let Some(id) = ready.pop() {
            let Some((_, language, builtin)) = pending.remove(&id) else {
                continue;
            };
            if !builtin && contract.is_none_or(|contract| contract == id) {
                result.contracts.insert(id, language);
            }
            for child in children.get(&id).into_iter().flatten() {
                if let Some((remaining, _, _)) = pending.get_mut(child)
                    && let Some(next) = remaining.checked_sub(1)
                {
                    *remaining = next;
                    if next == 0 {
                        ready.push(*child);
                    }
                }
            }
        }

        let languages: HashSet<_> = result.contracts.values().map(String::as_str).collect();
        if languages.is_empty() {
            return Ok(result);
        }
        if let Some(owner) = owner {
            if let Some(node) = store.get_node(owner)?
                && is_owner(node.node_type)
                && let Some(language) = node.get_property("language")
                && languages.contains(language)
            {
                result.owners.insert(owner, language.to_owned());
            }
        } else if let Some(col) = store.columnar() {
            for row in 0..col.node_count() {
                if is_owner(col.node_type_at(row)?)
                    && let Some(language) = col.node_property_str(row, "language")?
                    && languages.contains(language.as_ref())
                {
                    result
                        .owners
                        .insert(col.node_id_at(row)?, language.into_owned());
                }
            }
        } else {
            store.for_each_node_seq(|node| {
                if is_owner(node.node_type)
                    && let Some(language) = node.get_property("language")
                    && languages.contains(language)
                {
                    result.owners.insert(node.id, language.to_owned());
                }
            })?;
        }
        Ok(result)
    }

    /// Whether this pair follows from a universal structural contract.
    pub fn contains(&self, owner: Uuid, contract: Uuid) -> bool {
        self.owners
            .get(&owner)
            .zip(self.contracts.get(&contract))
            .is_some_and(|(a, b)| a == b)
    }
}
