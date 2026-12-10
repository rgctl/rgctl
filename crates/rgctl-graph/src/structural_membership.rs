//! Query-time projection of explicitly declared methodless structural contracts.

use crate::SnapshotNodeStore;
use crate::schema::{EdgeType, Node, NodeType};
use rgctl_error::Result;
use std::collections::{HashMap, HashSet};
use uuid::Uuid;

/// A compact membership index. The snapshot stores contract facts and parent
/// relationships, so ingestion and storage never enumerate the matching pairs.
#[derive(Default)]
pub struct SymbolicMembership {
    owners: HashMap<Uuid, String>,
    contracts: HashMap<Uuid, String>,
}

impl SymbolicMembership {
    /// Index symbolic contracts and their matching language domains.
    pub fn build(store: &SnapshotNodeStore) -> Result<Self> {
        let mut result = Self::default();
        let mut pending = HashMap::new();
        let mut observe = |node: &Node| {
            let Some(language) = node.get_property("language") else {
                return;
            };
            match node.node_type {
                NodeType::Interface => {
                    if let Some(parents) = node
                        .get_property("structural_contract_parents")
                        .and_then(|count| count.parse::<usize>().ok())
                    {
                        pending.insert(node.id, (parents, language.to_owned()));
                    }
                }
                NodeType::Struct | NodeType::Class | NodeType::TypeAlias => {
                    result.owners.insert(node.id, language.to_owned());
                }
                _ => {}
            }
        };
        if let Some(col) = store.columnar() {
            let mut markers = Vec::new();
            for row in 0..col.node_count() {
                if col.node_has_symbolic_contract_at(row)? {
                    markers.push(row);
                }
            }
            if markers.is_empty() {
                return Ok(result);
            }
            for row in markers {
                observe(&col.materialize_node_at(row)?);
            }
            for row in 0..col.node_count() {
                if matches!(
                    col.node_type_at(row)?,
                    NodeType::Struct | NodeType::Class | NodeType::TypeAlias
                ) {
                    observe(&col.materialize_node_at(row)?);
                }
            }
        } else {
            store.for_each_node_seq(observe)?;
        }

        if pending.is_empty() {
            return Ok(Self::default());
        }
        let mut children = HashMap::<Uuid, Vec<Uuid>>::new();
        let mut parent_count = HashMap::<Uuid, usize>::new();
        let mut seen = HashSet::new();
        store.for_each_edge(|child, parent, kind| {
            if kind == EdgeType::Extends
                && let Some((_, child_language)) = pending.get(&child)
                && seen.insert((child, parent))
            {
                *parent_count.entry(child).or_default() += 1;
                if pending
                    .get(&parent)
                    .is_some_and(|(_, parent_language)| child_language == parent_language)
                {
                    children.entry(parent).or_default().push(child);
                }
            }
            Ok(())
        })?;
        pending.retain(|child, (expected, _)| {
            parent_count.get(child).copied().unwrap_or(0) == *expected
        });
        let mut ready: Vec<_> = pending
            .iter()
            .filter_map(|(&id, (count, _))| (*count == 0).then_some(id))
            .collect();
        while let Some(id) = ready.pop() {
            let Some((_, language)) = pending.remove(&id) else {
                continue;
            };
            result.contracts.insert(id, language);
            for child in children.get(&id).into_iter().flatten() {
                if let Some((remaining, _)) = pending.get_mut(child)
                    && let Some(next) = remaining.checked_sub(1)
                {
                    *remaining = next;
                    if next == 0 {
                        ready.push(*child);
                    }
                }
            }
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

    /// Stream matches for a constrained relation query.
    pub(crate) fn visit(
        &self,
        owner: Option<Uuid>,
        contract: Option<Uuid>,
        mut emit: impl FnMut(Uuid, Uuid) -> Result<()>,
    ) -> Result<()> {
        match (owner, contract) {
            (Some(from), None) => {
                for &to in self.contracts.keys() {
                    if self.contains(from, to) {
                        emit(from, to)?;
                    }
                }
            }
            (None, Some(to)) => {
                for &from in self.owners.keys() {
                    if self.contains(from, to) {
                        emit(from, to)?;
                    }
                }
            }
            (None, None) => {
                for &to in self.contracts.keys() {
                    for &from in self.owners.keys() {
                        if self.contains(from, to) {
                            emit(from, to)?;
                        }
                    }
                }
            }
            (Some(from), Some(to)) if self.contains(from, to) => emit(from, to)?,
            (Some(_), Some(_)) => {}
        }
        Ok(())
    }
}
